use crate::blackboard::Blackboard;
use crate::error::{LegatusError, Result};
use crate::events::EventBus;
use crate::models::{
    AgentRun, CriticVerdict, Mission, SwarmEvent, SwarmEventKind, TaskNode, TaskNodeSpec,
    TaskStatus,
};
use crate::orchestrator::prompts;
use crate::providers::tool::ToolKind;
use crate::providers::{BackendRequest, StreamSignal, StreamSink};
use crate::router::{BudgetGuard, ModelRouter};
use crate::store::Store;
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Validate a task DAG for duplicate keys, unknown dependencies, and cycles (Kahn's algorithm).
pub fn validate_dag(specs: &[TaskNodeSpec]) -> Result<()> {
    if specs.is_empty() {
        return Err(LegatusError::InvalidDag(
            "DAG must contain at least one task".to_string(),
        ));
    }

    let mut keys = HashSet::new();
    for s in specs {
        if s.key.trim().is_empty() {
            return Err(LegatusError::InvalidDag("task key cannot be empty".into()));
        }
        if !keys.insert(s.key.clone()) {
            return Err(LegatusError::InvalidDag(format!(
                "duplicate task key '{}'",
                s.key
            )));
        }
    }

    let mut in_degree: HashMap<String, usize> = specs.iter().map(|s| (s.key.clone(), 0)).collect();
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();

    for s in specs {
        for dep in &s.depends_on {
            if !keys.contains(dep) {
                return Err(LegatusError::InvalidDag(format!(
                    "task '{}' depends on unknown task '{}'",
                    s.key, dep
                )));
            }
            if dep == &s.key {
                return Err(LegatusError::InvalidDag(format!(
                    "task '{}' cannot depend on itself",
                    s.key
                )));
            }
            *in_degree.entry(s.key.clone()).or_insert(0) += 1;
            adj.entry(dep.clone()).or_default().push(s.key.clone());
        }
    }

    let mut queue: VecDeque<String> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(k, _)| k.clone())
        .collect();

    let mut visited = 0usize;
    while let Some(u) = queue.pop_front() {
        visited += 1;
        if let Some(neighbors) = adj.get(&u) {
            for v in neighbors {
                if let Some(deg) = in_degree.get_mut(v) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(v.clone());
                    }
                }
            }
        }
    }

    if visited != specs.len() {
        return Err(LegatusError::InvalidDag(
            "cycle detected in task dependencies".to_string(),
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct DagRunContext {
    pub store: Store,
    pub events: EventBus,
    pub blackboard: Blackboard,
    pub router: ModelRouter,
    pub budget: BudgetGuard,
    pub timeout_secs: u64,
    pub allow_dynamic_spawning: bool,
    pub max_dynamic_tasks: usize,
    pub default_phase: String,
    pub default_use_worktree: Option<bool>,
    pub cancel: CancellationToken,
}

struct TaskOutcome {
    task: TaskNode,
    spawned: Vec<TaskNodeSpec>,
}

/// A task as part of a mission. If it does not say who takes it, whoever works on the
/// mission does.
pub fn node(mission: &Mission, mut spec: TaskNodeSpec) -> TaskNode {
    if spec.route.trim().is_empty() {
        spec.route = mission.worker_route.clone();
    }
    TaskNode::from_spec(&mission.id, spec)
}

/// Executes a mission's DAG concurrently with bounded parallelism, dependency context injection,
/// live CLI/model streaming telemetry, critic verification loops, and dynamic sub-task spawning.
pub async fn execute_dag(
    mission: &Mission,
    initial_tasks: Vec<TaskNode>,
    ctx: DagRunContext,
) -> Result<Vec<TaskNode>> {
    // Persist initial task states and notify subscribers, in the order of the plan.
    for task in &initial_tasks {
        ctx.store.upsert_task(task)?;
        ctx.events.emit(
            SwarmEvent::new(
                &mission.id,
                SwarmEventKind::TaskQueued,
                format!("Queued task '{}' ({})", task.title, task.key),
            )
            .with_task(&task.id)
            .with_agent(&task.key)
            .with_data(json!({
                "key": task.key,
                "title": task.title,
                "role": task.role,
                "route": task.route,
                "depends_on": task.depends_on,
            })),
        );
    }

    let mut tasks: HashMap<String, TaskNode> =
        initial_tasks.into_iter().map(|t| (t.key.clone(), t)).collect();

    let max_conc = mission.max_concurrency.max(1);
    let mut in_flight: HashSet<String> = HashSet::new();
    let mut join_set: JoinSet<TaskOutcome> = JoinSet::new();
    let mut dynamic_spawned_count = 0usize;

    loop {
        if ctx.cancel.is_cancelled() {
            // Give sibling tasks sharing `ctx.cancel` a brief window to stop their CLIs gracefully.
            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                while let Some(res) = join_set.join_next().await {
                    if let Ok(outcome) = res {
                        tasks.insert(outcome.task.key.clone(), outcome.task);
                    }
                }
            })
            .await;
            join_set.abort_all();
            for task in tasks.values_mut() {
                if !task.status.is_terminal() {
                    task.status = TaskStatus::Cancelled;
                    task.completed_at = Some(Utc::now());
                    let _ = ctx.store.upsert_task(task);
                }
            }
            return Err(LegatusError::Cancelled(format!(
                "mission '{}' cancelled during DAG execution",
                mission.id
            )));
        }

        // 1. Mark tasks whose dependencies failed/skipped as Skipped, then those that waited
        // for these, until nobody is left waiting for something that will never come.
        loop {
            let gone = |dep: &String| {
                tasks.get(dep).is_some_and(|d| {
                    matches!(d.status, TaskStatus::Failed | TaskStatus::Skipped | TaskStatus::Cancelled)
                })
            };
            let skipped = tasks
                .values()
                .find(|t| t.status == TaskStatus::Pending && t.depends_on.iter().any(gone))
                .map(|t| t.key.clone());
            let Some(key) = skipped else { break };
            if let Some(t) = tasks.get_mut(&key) {
                t.status = TaskStatus::Skipped;
                t.error = Some("skipped due to failed upstream dependency".to_string());
                t.completed_at = Some(Utc::now());
                let _ = ctx.store.upsert_task(t);
                ctx.events.emit(
                    SwarmEvent::new(
                        &mission.id,
                        SwarmEventKind::TaskFailed,
                        format!("Skipped task '{}' because an upstream dependency failed", t.key),
                    )
                    .with_task(&t.id)
                    .with_agent(&t.key),
                );
            }
        }

        // 2. Identify ready tasks (Pending + all dependencies Completed), ordered by priority desc.
        let mut ready_keys: Vec<(i32, String)> = tasks
            .iter()
            .filter(|(k, t)| {
                t.status == TaskStatus::Pending
                    && !in_flight.contains(*k)
                    && t.depends_on.iter().all(|dep| {
                        tasks
                            .get(dep)
                            .is_some_and(|d| d.status == TaskStatus::Completed)
                    })
            })
            .map(|(k, t)| (t.priority, k.clone()))
            .collect();
        ready_keys.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        // 3. Dispatch ready tasks up to mission max_concurrency.
        for (_, key) in ready_keys {
            if in_flight.len() >= max_conc {
                break;
            }
            let upstream_outputs: Vec<(String, String, String)> = tasks[&key]
                .depends_on
                .iter()
                .filter_map(|dep_key| {
                    tasks.get(dep_key).map(|d| {
                        (
                            d.key.clone(),
                            d.title.clone(),
                            d.output.clone().unwrap_or_default(),
                        )
                    })
                })
                .collect();

            let mut task_clone = tasks.get(&key).cloned().unwrap();
            task_clone.status = TaskStatus::Running;
            task_clone.started_at = Some(Utc::now());
            ctx.store.upsert_task(&task_clone)?;
            tasks.insert(key.clone(), task_clone.clone());
            in_flight.insert(key.clone());

            let mission_clone = mission.clone();
            let ctx_clone = ctx.clone();

            join_set.spawn(async move {
                run_single_task(mission_clone, task_clone, upstream_outputs, ctx_clone).await
            });
        }

        // 4. Exit when nothing is in flight and nothing more can run.
        if in_flight.is_empty() {
            break;
        }

        // 5. Await the next completed task.
        if let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(outcome) => {
                    let completed_key = outcome.task.key.clone();
                    in_flight.remove(&completed_key);
                    ctx.store.upsert_task(&outcome.task)?;
                    tasks.insert(completed_key.clone(), outcome.task);

                    // Handle dynamically spawned follow-up tasks (with cycle & cap safety).
                    if ctx.allow_dynamic_spawning && !outcome.spawned.is_empty() {
                        for mut spec in outcome.spawned {
                            if dynamic_spawned_count >= ctx.max_dynamic_tasks {
                                break;
                            }
                            if tasks.contains_key(&spec.key) || spec.key.trim().is_empty() {
                                continue;
                            }
                            // Ensure spawned task depends on its parent if no deps were declared.
                            if spec.depends_on.is_empty() {
                                spec.depends_on.push(completed_key.clone());
                            }
                            // Verify all declared dependencies exist.
                            if !spec.depends_on.iter().all(|d| tasks.contains_key(d)) {
                                continue;
                            }
                            let new_node = node(mission, spec);
                            ctx.store.upsert_task(&new_node)?;
                            ctx.events.emit(
                                SwarmEvent::new(
                                    &mission.id,
                                    SwarmEventKind::TaskSpawned,
                                    format!(
                                        "Worker '{}' dynamically spawned follow-up task '{}' ({})",
                                        completed_key, new_node.title, new_node.key
                                    ),
                                )
                                .with_task(&new_node.id)
                                .with_agent(&completed_key)
                                .with_data(json!({
                                    "parent": completed_key,
                                    "child_key": new_node.key,
                                    "route": new_node.route,
                                })),
                            );
                            tasks.insert(new_node.key.clone(), new_node);
                            dynamic_spawned_count += 1;
                        }
                    }
                }
                Err(join_err) => {
                    return Err(LegatusError::Internal(format!(
                        "worker task panicked: {join_err}"
                    )));
                }
            }
        }
    }

    let mut ordered: Vec<TaskNode> = tasks.into_values().collect();
    ordered.sort_by_key(|a| a.created_at);
    Ok(ordered)
}

async fn run_single_task(
    mission: Mission,
    mut task: TaskNode,
    upstream_outputs: Vec<(String, String, String)>,
    ctx: DagRunContext,
) -> TaskOutcome {
    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::TaskStarted,
            format!(
                "Dispatched legionnaire '{}' ({}) on route '{}'",
                task.title, task.key, task.route
            ),
        )
        .with_task(&task.id)
        .with_agent(&task.key)
        .with_data(json!({
            "key": task.key,
            "role": task.role,
            "route": task.route,
        })),
    );

    let mut revision_feedback: Option<String> = None;
    let mut spawned: Vec<TaskNodeSpec> = Vec::new();
    let max_cycles = if mission.enable_critic {
        mission.max_revisions + 1
    } else {
        1
    };

    'cycles: for cycle in 0..max_cycles {
        spawned.clear();
        task.attempts += 1;
        if cycle > 0 {
            task.revisions += 1;
        }

        let bb_ctx = ctx
            .blackboard
            .render_context(&mission.id, &task.key, 8000)
            .unwrap_or_default();

        let sys_prompt = prompts::worker_system_prompt(&task, ctx.allow_dynamic_spawning);
        let user_prompt = prompts::worker_user_prompt(
            &mission.objective,
            &task,
            &upstream_outputs,
            &bb_ctx,
            revision_feedback.as_deref(),
        );

        let stream_sink = make_stream_sink(ctx.events.clone(), mission.id.clone(), Some(task.id.clone()), task.key.clone());

        let req = BackendRequest {
            agent_name: task.key.clone(),
            phase: ctx.default_phase.clone(),
            system_prompt: Some(sys_prompt),
            prompt: user_prompt,
            model_override: task.model_override.clone(),
            working_dir: task.working_dir.clone().or_else(|| mission.working_dir.clone()),
            use_worktree: task.use_worktree.or(ctx.default_use_worktree),
            resume_session_id: task.session_id.clone(),
            resume_provider: task.assigned_provider.clone(),
            fresh_prompt: None,
            json_schema: None,
            max_tokens: None,
            temperature: None,
            max_budget_usd: None,
            stream_sink: Some(stream_sink),
            cancel: ctx.cancel.clone(),
        };

        let route = if task.route.trim().is_empty() {
            mission.worker_route.clone()
        } else {
            task.route.clone()
        };

        let exec_res = ctx
            .router
            .execute(
                &mission.id,
                Some(&task.id),
                &route,
                req,
                ctx.timeout_secs,
                Some(&ctx.budget),
            )
            .await;

        match exec_res {
            Ok(resp) => {
                task.assigned_provider = Some(resp.provider.clone());
                task.assigned_model = Some(resp.model.clone());
                if resp.session_id.is_some() {
                    task.session_id = resp.session_id.clone();
                }
                task.usage.add_assign(&resp.usage);
                let _ = ctx.store.add_mission_usage(&mission.id, &resp.usage);

                let run_record = AgentRun {
                    id: Uuid::new_v4().to_string(),
                    mission_id: mission.id.clone(),
                    task_id: Some(task.id.clone()),
                    agent_name: task.key.clone(),
                    phase: ctx.default_phase.clone(),
                    route: route.clone(),
                    provider: resp.provider.clone(),
                    model: resp.model.clone(),
                    session_id: resp.session_id.clone(),
                    status: "completed".to_string(),
                    duration_ms: resp.duration_ms,
                    usage: resp.usage.clone(),
                    output_preview: Some(preview(&resp.content, 400)),
                    error: None,
                    created_at: Utc::now(),
                };
                let _ = ctx.store.insert_agent_run(&run_record);

                // Apply any inline Blackboard / Peer Message directives emitted by the worker.
                ctx.blackboard
                    .extract_and_apply_directives(&mission.id, &task.key, &resp.content);

                if ctx.allow_dynamic_spawning {
                    spawned.extend(prompts::extract_spawned_tasks(&resp.content));
                }

                task.output = Some(resp.content.clone());
                if mission.enable_critic {
                    ctx.events.emit(
                        SwarmEvent::new(&mission.id, SwarmEventKind::AgentSaid, resp.content.clone())
                            .with_task(&task.id)
                            .with_agent(&task.key)
                            .with_data(json!({ "for_review": true })),
                    );
                }

                // Optional Tribune/Critic verification gate
                'review: {
                    if !mission.enable_critic {
                        break 'review;
                    }
                    task.status = TaskStatus::Verifying;
                    let _ = ctx.store.upsert_task(&task);

                    let critic_route = mission
                        .critic_route
                        .as_deref()
                        .unwrap_or("critic");

                    let critic_req = BackendRequest {
                        agent_name: format!("tribune:{}", task.key),
                        phase: "critic".to_string(),
                        system_prompt: Some(prompts::critic_system_prompt()),
                        prompt: prompts::critic_user_prompt(&mission.objective, &task, &resp.content),
                        model_override: None,
                        working_dir: mission.working_dir.clone(),
                        use_worktree: Some(false),
                        resume_session_id: None,
                        resume_provider: None,
                        fresh_prompt: None,
                        json_schema: Some(prompts::critic_json_schema()),
                        max_tokens: Some(1024),
                        temperature: Some(0.1),
                        max_budget_usd: None,
                        stream_sink: Some(make_stream_sink(
                            ctx.events.clone(),
                            mission.id.clone(),
                            Some(task.id.clone()),
                            format!("tribune:{}", task.key),
                        )),
                        cancel: ctx.cancel.clone(),
                    };

                    match ctx
                        .router
                        .execute(
                            &mission.id,
                            Some(&task.id),
                            critic_route,
                            critic_req,
                            ctx.timeout_secs,
                            Some(&ctx.budget),
                        )
                        .await
                    {
                        Ok(c_resp) => {
                            task.usage.add_assign(&c_resp.usage);
                            let _ = ctx.store.add_mission_usage(&mission.id, &c_resp.usage);
                            let _ = ctx.store.insert_agent_run(&AgentRun {
                                id: Uuid::new_v4().to_string(),
                                mission_id: mission.id.clone(),
                                task_id: Some(task.id.clone()),
                                agent_name: format!("tribune:{}", task.key),
                                phase: "critic".to_string(),
                                route: critic_route.to_string(),
                                provider: c_resp.provider.clone(),
                                model: c_resp.model.clone(),
                                session_id: c_resp.session_id.clone(),
                                status: "completed".to_string(),
                                duration_ms: c_resp.duration_ms,
                                usage: c_resp.usage.clone(),
                                output_preview: Some(preview(&c_resp.content, 400)),
                                error: None,
                                created_at: Utc::now(),
                            });

                            let verdict: Option<CriticVerdict> =
                                prompts::extract_json_value(&c_resp.content)
                                    .and_then(|v| serde_json::from_value(v).ok());
                            // An answer nobody can read is not an approval.
                            let Some(verdict) = verdict else {
                                task.critic_feedback = Some(c_resp.content.clone());
                                ctx.events.emit(
                                    SwarmEvent::new(
                                        &mission.id,
                                        SwarmEventKind::AgentLog,
                                        format!("The review of '{}' gave no clear verdict", task.key),
                                    )
                                    .with_task(&task.id)
                                    .with_agent(&task.key),
                                );
                                if cycle + 1 < max_cycles {
                                    revision_feedback = Some(format!(
                                        "The reviewer did not return a clear approval; address their notes:\n{}",
                                        preview(&c_resp.content, 600)
                                    ));
                                    task.status = TaskStatus::Running;
                                    let _ = ctx.store.upsert_task(&task);
                                    continue 'cycles;
                                }
                                task.status = TaskStatus::Failed;
                                task.error = Some("the review gave no clear verdict".to_string());
                                task.completed_at = Some(Utc::now());
                                let _ = ctx.store.upsert_task(&task);
                                ctx.events.emit(
                                    SwarmEvent::new(
                                        &mission.id,
                                        SwarmEventKind::TaskFailed,
                                        format!("Task '{}' failed: the review gave no clear verdict", task.key),
                                    )
                                    .with_task(&task.id)
                                    .with_agent(&task.key),
                                );
                                return TaskOutcome { task, spawned: Vec::new() };
                            };

                            task.critic_feedback = Some(verdict.feedback.clone());
                            ctx.events.emit(
                                SwarmEvent::new(
                                    &mission.id,
                                    SwarmEventKind::CriticVerdict,
                                    format!(
                                        "Tribune {} '{}' (score {:.2}): {}",
                                        if verdict.approved { "approved" } else { "requested revision on" },
                                        task.key,
                                        verdict.score,
                                        preview(&verdict.feedback, 180)
                                    ),
                                )
                                .with_task(&task.id)
                                .with_agent(format!("tribune:{}", task.key))
                                .with_data(json!({
                                    "approved": verdict.approved,
                                    "score": verdict.score,
                                    "required_changes": verdict.required_changes,
                                    "critic_provider": c_resp.provider,
                                })),
                            );

                            if !verdict.approved && cycle + 1 < max_cycles {
                                let changes = if verdict.required_changes.is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        "\nRequired changes:\n- {}",
                                        verdict.required_changes.join("\n- ")
                                    )
                                };
                                revision_feedback = Some(format!("{}{changes}", verdict.feedback));
                                task.status = TaskStatus::Running;
                                let _ = ctx.store.upsert_task(&task);
                                ctx.events.emit(
                                    SwarmEvent::new(
                                        &mission.id,
                                        SwarmEventKind::TaskRevisionRequested,
                                        format!(
                                            "Sending '{}' back for revision cycle #{}",
                                            task.key,
                                            cycle + 1
                                        ),
                                    )
                                    .with_task(&task.id)
                                    .with_agent(&task.key),
                                );
                                continue 'cycles;
                            }
                        }
                        Err(e @ (LegatusError::Cancelled(_) | LegatusError::BudgetExceeded { .. })) => {
                            let is_cancelled = matches!(e, LegatusError::Cancelled(_));
                            let err_msg = e.to_string();
                            task.status = if is_cancelled {
                                TaskStatus::Cancelled
                            } else {
                                TaskStatus::Failed
                            };
                            task.error = Some(err_msg.clone());
                            task.completed_at = Some(Utc::now());
                            let _ = ctx.store.upsert_task(&task);
                            ctx.events.emit(
                                SwarmEvent::new(
                                    &mission.id,
                                    SwarmEventKind::TaskFailed,
                                    format!("Task '{}' stopped during review: {err_msg}", task.key),
                                )
                                .with_task(&task.id)
                                .with_agent(&task.key),
                            );
                            return TaskOutcome { task, spawned: Vec::new() };
                        }
                        Err(e) => {
                            ctx.events.emit(
                                SwarmEvent::new(
                                    &mission.id,
                                    SwarmEventKind::AgentLog,
                                    format!("Critic check skipped for '{}' due to error: {e}", task.key),
                                )
                                .with_task(&task.id)
                                .with_agent(&task.key),
                            );
                        }
                    }
                }

                task.status = TaskStatus::Completed;
                task.completed_at = Some(Utc::now());
                // Stored first, so whoever hears about it can read the result.
                let _ = ctx.store.upsert_task(&task);
                ctx.events.emit(
                    SwarmEvent::new(
                        &mission.id,
                        SwarmEventKind::TaskCompleted,
                        format!(
                            "Task '{}' completed via {} ({}) in {}ms",
                            task.key, resp.provider, resp.model, resp.duration_ms
                        ),
                    )
                    .with_task(&task.id)
                    .with_agent(&task.key)
                    .with_data(json!({
                        "provider": resp.provider,
                        "model": resp.model,
                        "duration_ms": resp.duration_ms,
                        "revisions": task.revisions,
                        "usage": task.usage,
                    })),
                );
                return TaskOutcome { task, spawned };
            }
            Err(err) => {
                let err_msg = err.to_string();
                let is_cancelled = matches!(err, LegatusError::Cancelled(_));
                task.status = if is_cancelled {
                    TaskStatus::Cancelled
                } else {
                    TaskStatus::Failed
                };
                task.error = Some(err_msg.clone());
                task.completed_at = Some(Utc::now());
                let _ = ctx.store.upsert_task(&task);

                let _ = ctx.store.insert_agent_run(&AgentRun {
                    id: Uuid::new_v4().to_string(),
                    mission_id: mission.id.clone(),
                    task_id: Some(task.id.clone()),
                    agent_name: task.key.clone(),
                    phase: ctx.default_phase.clone(),
                    route,
                    provider: "router".to_string(),
                    model: task.model_override.clone().unwrap_or_default(),
                    session_id: task.session_id.clone(),
                    status: task.status.as_str().to_string(),
                    duration_ms: 0,
                    usage: Default::default(),
                    output_preview: None,
                    error: Some(err_msg.clone()),
                    created_at: Utc::now(),
                });

                ctx.events.emit(
                    SwarmEvent::new(
                        &mission.id,
                        SwarmEventKind::TaskFailed,
                        format!("Task '{}' failed: {err_msg}", task.key),
                    )
                    .with_task(&task.id)
                    .with_agent(&task.key)
                    .with_data(json!({ "error": err_msg })),
                );
                return TaskOutcome {
                    task,
                    spawned: Vec::new(),
                };
            }
        }
    }

    task.status = TaskStatus::Completed;
    task.completed_at = Some(Utc::now());
    TaskOutcome { task, spawned }
}

/// Turns what an agent does into events, for the live view and the record.
pub fn make_stream_sink(
    events: EventBus,
    mission_id: String,
    task_id: Option<String>,
    agent: String,
) -> StreamSink {
    let event = move |kind: SwarmEventKind, message: String| {
        let event = SwarmEvent::new(&mission_id, kind, message).with_agent(&agent);
        match &task_id {
            Some(id) => event.with_task(id),
            None => event,
        }
    };
    // What it has said since it last did something. The words go out one by one and are not
    // stored, so the message is stored as a whole when something else follows it.
    let said = Mutex::new(String::new());
    Arc::new(move |signal: StreamSignal| {
        let over = match &signal {
            StreamSignal::TextDelta(text) => {
                said.lock().push_str(text);
                false
            }
            StreamSignal::ToolStarted { .. } | StreamSignal::BrokenOff => true,
            _ => false,
        };
        if over {
            let text = std::mem::take(&mut *said.lock());
            if !text.trim().is_empty() {
                events.emit(event(SwarmEventKind::AgentSaid, text));
            }
        }
        events.emit(match signal {
            StreamSignal::BrokenOff => return,
            StreamSignal::SessionStarted { id, provider } => event(
                SwarmEventKind::AgentLog,
                format!("Session {id} started"),
            )
            .with_data(json!({ "session_id": id, "provider": provider })),
            StreamSignal::Model(model) => event(
                SwarmEventKind::AgentAssigned,
                format!("Answering with {model}"),
            )
            .with_data(json!({ "model": model })),
            StreamSignal::TextDelta(text) => event(SwarmEventKind::AgentChunk, text),
            StreamSignal::Thinking(text) => event(SwarmEventKind::AgentThinking, text),
            StreamSignal::ToolStarted { id, name, summary } => event(
                SwarmEventKind::AgentToolUse,
                format!("{} {summary}", ToolKind::of(&name).verb(false)),
            )
            .with_data(json!({ "call_id": id, "tool": name, "summary": summary })),
            StreamSignal::ToolFinished { id, summary, ok, output } => event(
                SwarmEventKind::AgentToolResult,
                if ok { "Done".to_string() } else { "Failed".to_string() },
            )
            .with_data(json!({ "call_id": id, "summary": summary, "ok": ok, "output": output })),
            StreamSignal::Log(text) => event(SwarmEventKind::AgentLog, text),
        });
    })
}

fn preview(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
