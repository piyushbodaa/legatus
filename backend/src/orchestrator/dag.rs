use crate::blackboard::Blackboard;
use crate::error::{LegatusError, Result};
use crate::events::EventBus;
use crate::models::{
    AgentMessage, AgentRun, CriticVerdict, Mission, SwarmEvent, SwarmEventKind, TaskNode,
    TaskNodeSpec, TaskStatus, Topology, UsageStats,
};
use crate::orchestrator::prompts;
use crate::orchestrator::worktree::{self, Tree};
use crate::providers::tool::ToolKind;
use crate::providers::{BackendRequest, StreamSignal, StreamSink};
use crate::router::ModelRouter;
use crate::store::{Store, TaskFinishBatchItem};
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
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
    pub timeout_secs: u64,
    pub allow_dynamic_spawning: bool,
    pub max_dynamic_tasks: usize,
    pub default_phase: String,
    pub default_use_worktree: Option<bool>,
    /// Where worktrees are made.
    pub trees: PathBuf,
    pub cancel: CancellationToken,
}

struct PendingPersist {
    run: Option<AgentRun>,
    usage: Option<UsageStats>,
    bb_directives: Vec<(String, Value, String)>,
    messages: Vec<AgentMessage>,
    events: Vec<SwarmEvent>,
}

struct TaskOutcome {
    task: TaskNode,
    spawned: Vec<TaskNodeSpec>,
    /// Deferred persistence payload so concurrently finishing tasks commit in ONE transaction.
    pending_persist: Option<PendingPersist>,
}

/// A task as part of a mission. If it does not say who takes it, whoever works on the
/// mission does.
pub fn node(mission: &Mission, mut spec: TaskNodeSpec) -> TaskNode {
    if spec.route.trim().is_empty() {
        spec.route = mission.worker_route.clone();
    }
    TaskNode::from_spec(&mission.id, spec)
}

/// Write down what tasks have finished with, in one transaction, and tell whoever is watching.
fn record_finished(mission: &Mission, finished: &[TaskOutcome], ctx: &DagRunContext) -> Result<()> {
    let with_record = || finished.iter().filter_map(|o| Some((&o.task, o.pending_persist.as_ref()?)));
    let items: Vec<TaskFinishBatchItem<'_>> = with_record()
        .map(|(task, p)| TaskFinishBatchItem {
            task,
            run: p.run.as_ref(),
            usage: p.usage.as_ref(),
            bb_directives: &p.bb_directives,
            messages: &p.messages,
            events: &p.events,
        })
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    let written = ctx.store.record_tasks_finish_batch(&mission.id, &items)?;
    if ctx.events.has_subscribers() {
        for ((_, p), entries) in with_record().zip(&written) {
            for entry in entries {
                ctx.events.emit_live_only(Blackboard::build_blackboard_event(&mission.id, entry));
            }
            for event in &p.events {
                ctx.events.emit_live_only(event.clone());
            }
        }
    }
    Ok(())
}

/// Executes a mission's DAG concurrently with bounded parallelism, dependency context injection,
/// live CLI/model streaming telemetry, critic verification loops, and dynamic sub-task spawning.
pub async fn execute_dag(
    mission: &Mission,
    initial_tasks: Vec<TaskNode>,
    ctx: DagRunContext,
) -> Result<Vec<TaskNode>> {
    // Persist all initial task states and queued events in a single SQLite transaction.
    let initial_events: Vec<SwarmEvent> = initial_tasks
        .iter()
        .map(|task| {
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
            }))
        })
        .collect();
    ctx.store.upsert_tasks_and_events(&initial_tasks, &initial_events)?;
    for ev in initial_events {
        ctx.events.emit_live_only(ev);
    }

    let mut tasks: HashMap<String, TaskNode> = HashMap::with_capacity(initial_tasks.len());
    let mut dependents: HashMap<String, Vec<String>> = HashMap::with_capacity(initial_tasks.len());
    let mut remaining_deps: HashMap<String, usize> = HashMap::with_capacity(initial_tasks.len());
    let mut ready_heap: BinaryHeap<(i32, Reverse<String>)> = BinaryHeap::new();
    let mut skip_queue: VecDeque<String> = VecDeque::new();

    for task in initial_tasks {
        let key = task.key.clone();
        let dep_count = task.depends_on.len();
        for dep in &task.depends_on {
            dependents.entry(dep.clone()).or_default().push(key.clone());
        }
        remaining_deps.insert(key.clone(), dep_count);
        if dep_count == 0 {
            ready_heap.push((task.priority, Reverse(key.clone())));
        }
        tasks.insert(key, task);
    }

    let max_conc = mission.max_concurrency.max(1);
    let mut in_flight: HashSet<String> = HashSet::new();
    let mut join_set: JoinSet<TaskOutcome> = JoinSet::new();
    let mut dynamic_spawned_count = 0usize;

    loop {
        if ctx.cancel.is_cancelled() {
            // Give sibling tasks sharing `ctx.cancel` a brief window to stop their CLIs gracefully.
            let mut finished: Vec<TaskOutcome> = Vec::new();
            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                while let Some(res) = join_set.join_next().await {
                    finished.extend(res.ok());
                }
            })
            .await;
            let _ = record_finished(mission, &finished, &ctx);
            tasks.extend(finished.into_iter().map(|o| (o.task.key.clone(), o.task)));
            join_set.abort_all();
            let mut cancelled_batch = Vec::new();
            for task in tasks.values_mut() {
                if !task.status.is_terminal() {
                    task.status = TaskStatus::Cancelled;
                    task.completed_at = Some(Utc::now());
                    cancelled_batch.push(task.clone());
                }
            }
            if !cancelled_batch.is_empty() {
                let _ = ctx.store.upsert_tasks_and_events(&cancelled_batch, &[]);
            }
            return Err(LegatusError::Cancelled(format!(
                "mission '{}' cancelled during DAG execution",
                mission.id
            )));
        }

        // 1. Propagate skips in O(V + E) through the reverse-dependency adjacency list.
        if !skip_queue.is_empty() {
            let mut skipped_tasks = Vec::new();
            let mut skipped_events = Vec::new();
            while let Some(failed_key) = skip_queue.pop_front() {
                if let Some(children) = dependents.get(&failed_key) {
                    for child_key in children {
                        if let Some(t) = tasks.get_mut(child_key)
                            && t.status == TaskStatus::Pending
                        {
                            t.status = TaskStatus::Skipped;
                            t.error = Some(format!("skipped, because {failed_key} did not finish"));
                            t.completed_at = Some(Utc::now());
                            skipped_events.push(
                                SwarmEvent::new(
                                    &mission.id,
                                    SwarmEventKind::TaskFailed,
                                    format!(
                                        "Skipped task '{}' because an upstream dependency failed",
                                        t.key
                                    ),
                                )
                                .with_task(&t.id)
                                .with_agent(&t.key)
                                .with_data(json!({ "error": t.error })),
                            );
                            skipped_tasks.push(t.clone());
                            skip_queue.push_back(child_key.clone());
                        }
                    }
                }
            }
            if !skipped_tasks.is_empty() {
                let _ = ctx
                    .store
                    .upsert_tasks_and_events(&skipped_tasks, &skipped_events);
                for ev in skipped_events {
                    ctx.events.emit_live_only(ev);
                }
            }
        }

        // 2. Pop ready tasks up to mission max_concurrency and persist the wave in ONE transaction.
        type LaunchItem = (TaskNode, Vec<(String, String, String)>);
        let mut to_launch: Vec<LaunchItem> = Vec::new();
        while in_flight.len() + to_launch.len() < max_conc {
            let Some((_, Reverse(key))) = ready_heap.pop() else {
                break;
            };
            let Some(task) = tasks.get(&key) else {
                continue;
            };
            if task.status != TaskStatus::Pending || in_flight.contains(&key) {
                continue;
            }
            let upstream_outputs: Vec<(String, String, String)> = task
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

            let mut task_clone = task.clone();
            task_clone.status = TaskStatus::Running;
            task_clone.started_at = Some(Utc::now());
            tasks.insert(key.clone(), task_clone.clone());
            to_launch.push((task_clone, upstream_outputs));
        }

        if !to_launch.is_empty() {
            let started_at = Utc::now();
            let ids: Vec<&str> = to_launch.iter().map(|(t, _)| t.id.as_str()).collect();
            ctx.store.update_tasks_running_batch(&ids, started_at)?;
            for (mut task_clone, upstream_outputs) in to_launch {
                task_clone.started_at = Some(started_at);
                if let Some(entry) = tasks.get_mut(&task_clone.key) {
                    entry.started_at = Some(started_at);
                }
                in_flight.insert(task_clone.key.clone());
                let mission_clone = mission.clone();
                let ctx_clone = ctx.clone();
                join_set.spawn(async move {
                    run_single_task(mission_clone, task_clone, upstream_outputs, ctx_clone).await
                });
            }
        }

        // 3. Exit when nothing is in flight and nothing more can run.
        if in_flight.is_empty() {
            break;
        }

        // 4. Await the next completed task and drain any siblings that already finished so
        // the entire ready wave commits to SQLite in ONE single transaction.
        if let Some(first_joined) = join_set.join_next().await {
            let mut completed_batch: Vec<TaskOutcome> = Vec::new();
            let mut panicked = None;
            let mut next = Some(first_joined);
            while let Some(joined) = next {
                match joined {
                    Ok(outcome) => completed_batch.push(outcome),
                    Err(join_err) => panicked = Some(join_err),
                }
                next = join_set.try_join_next();
            }

            record_finished(mission, &completed_batch, &ctx)?;
            // Said only now, so that the work of the others is kept.
            if let Some(join_err) = panicked {
                return Err(LegatusError::Internal(format!("worker task panicked: {join_err}")));
            }

            let mut spawned_nodes = Vec::new();
            let mut spawned_events = Vec::new();
            for outcome in completed_batch {
                let completed_key = outcome.task.key.clone();
                let status = outcome.task.status;
                in_flight.remove(&completed_key);
                tasks.insert(completed_key.clone(), outcome.task);

                if status == TaskStatus::Completed {
                    if let Some(children) = dependents.get(&completed_key) {
                        for child_key in children {
                            if let Some(rem) = remaining_deps.get_mut(child_key) {
                                *rem = rem.saturating_sub(1);
                                if *rem == 0
                                    && let Some(child) = tasks.get(child_key)
                                    && child.status == TaskStatus::Pending
                                {
                                    ready_heap.push((child.priority, Reverse(child_key.clone())));
                                }
                            }
                        }
                    }
                } else if matches!(
                    status,
                    TaskStatus::Failed | TaskStatus::Skipped | TaskStatus::Cancelled
                ) {
                    skip_queue.push_back(completed_key.clone());
                }

                // Handle dynamically spawned follow-up tasks (with cycle & cap safety).
                if ctx.allow_dynamic_spawning && !outcome.spawned.is_empty() {
                    for mut spec in outcome.spawned {
                        if dynamic_spawned_count >= ctx.max_dynamic_tasks {
                            break;
                        }
                        if tasks.contains_key(&spec.key) || spec.key.trim().is_empty() {
                            continue;
                        }
                        if spec.depends_on.is_empty() {
                            spec.depends_on.push(completed_key.clone());
                        }
                        if !spec.depends_on.iter().all(|d| tasks.contains_key(d)) {
                            continue;
                        }
                        let new_node = node(mission, spec);
                        let mut rem = 0usize;
                        let mut any_failed = false;
                        for dep in &new_node.depends_on {
                            dependents
                                .entry(dep.clone())
                                .or_default()
                                .push(new_node.key.clone());
                            if let Some(d) = tasks.get(dep) {
                                if d.status == TaskStatus::Completed {
                                    // already satisfied
                                } else if matches!(
                                    d.status,
                                    TaskStatus::Failed
                                        | TaskStatus::Skipped
                                        | TaskStatus::Cancelled
                                ) {
                                    any_failed = true;
                                    rem += 1;
                                } else {
                                    rem += 1;
                                }
                            }
                        }
                        remaining_deps.insert(new_node.key.clone(), rem);
                        if rem == 0 {
                            ready_heap.push((new_node.priority, Reverse(new_node.key.clone())));
                        } else if any_failed {
                            for dep in &new_node.depends_on {
                                if tasks.get(dep).is_some_and(|d| {
                                    matches!(
                                        d.status,
                                        TaskStatus::Failed
                                            | TaskStatus::Skipped
                                            | TaskStatus::Cancelled
                                    )
                                }) {
                                    skip_queue.push_back(dep.clone());
                                    break;
                                }
                            }
                        }
                        spawned_events.push(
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
                        tasks.insert(new_node.key.clone(), new_node.clone());
                        spawned_nodes.push(new_node);
                        dynamic_spawned_count += 1;
                    }
                }
            }
            if !spawned_nodes.is_empty() {
                ctx.store
                    .upsert_tasks_and_events(&spawned_nodes, &spawned_events)?;
                for ev in spawned_events {
                    ctx.events.emit_live_only(ev);
                }
            }
        }
    }

    let mut ordered: Vec<TaskNode> = tasks.into_values().collect();
    ordered.sort_by_key(|a| a.created_at);
    Ok(ordered)
}

fn failed_review(ctx: &DagRunContext, mut task: TaskNode, status: TaskStatus, reason: String) -> TaskOutcome {
    task.status = status;
    task.error = Some(reason.clone());
    task.completed_at = Some(Utc::now());
    let _ = ctx.store.upsert_task(&task);
    ctx.events.emit(
        SwarmEvent::new(
            &task.mission_id,
            SwarmEventKind::TaskFailed,
            format!("Task '{}' {} during review: {reason}", task.key, status.as_str()),
        )
        .with_task(&task.id)
        .with_agent(&task.key)
        .with_data(json!({ "error": reason })),
    );
    TaskOutcome { task, spawned: Vec::new(), pending_persist: None }
}

/// Give a task a worktree of its own, if it is meant to have one.
async fn own_tree(mission: &Mission, task: &TaskNode, ctx: &DagRunContext) -> Result<Option<Tree>> {
    let route = if task.route.trim().is_empty() { &mission.worker_route } else { &task.route };
    let wanted = task.use_worktree.or(ctx.default_use_worktree);
    if !wanted.unwrap_or_else(|| ctx.router.wants_worktree(route)) || !ctx.router.needs_folder(route) {
        return Ok(None);
    }
    // In a circle everybody reads what the others say, but goes on with their own work.
    let seat = |key: &str| key.split_once('_').map(|(_, seat)| seat.to_string());
    let own = |key: &&String| mission.topology != Topology::Council || seat(key) == seat(&task.key);
    let builds_on: Vec<String> =
        task.depends_on.iter().filter(own).map(|key| worktree::task_branch(&mission.id, key)).collect();
    // An order goes on from what the ones before it in the campaign have changed.
    let mut earlier = Vec::new();
    if task.depends_on.is_empty() {
        let campaign = ctx.store.campaign_missions(crate::store::campaign_of(mission))?;
        for before in campaign.into_iter().take_while(|m| m.id != mission.id) {
            let tasks = ctx.store.list_tasks(&before.id)?;
            earlier.push((before, tasks));
        }
    }
    let folder = worktree::folder_of(mission, Some(task))?;
    let (home, branch) = (ctx.trees.clone(), worktree::task_branch(&mission.id, &task.key));
    in_the_background(move || {
        let mut builds_on = builds_on;
        builds_on.extend(worktree::earlier_work(&folder, &earlier));
        worktree::open(&home, branch, &folder, &builds_on)
    })
    .await
    .map(Some)
}

/// Git takes its time, and must not hold up everybody else.
pub(super) async fn in_the_background<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(job).await.map_err(|e| LegatusError::Internal(e.to_string()))?
}

fn failed(ctx: &DagRunContext, mut task: TaskNode, error: &LegatusError) -> TaskOutcome {
    let why = error.to_string();
    task.status = TaskStatus::Failed;
    task.error = Some(why.clone());
    task.completed_at = Some(Utc::now());
    let _ = ctx.store.upsert_task(&task);
    ctx.events.emit(
        SwarmEvent::new(&task.mission_id, SwarmEventKind::TaskFailed, format!("Task '{}' failed: {why}", task.key))
            .with_task(&task.id)
            .with_agent(&task.key)
            .with_data(json!({ "error": why })),
    );
    TaskOutcome { task, spawned: Vec::new(), pending_persist: None }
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

    let tree = match own_tree(&mission, &task, &ctx).await {
        Ok(tree) => tree,
        Err(error) => return failed(&ctx, task, &error),
    };
    if let Some(tree) = &tree {
        task.working_dir = Some(tree.folder.display().to_string());
        let _ = ctx.store.upsert_task(&task);
    }

    let mut revision_feedback: Option<String> = None;
    let max_revisions = if mission.enable_critic { mission.max_revisions } else { 0 };

    'cycles: for cycle in 0..=max_revisions {
        task.attempts = task.attempts.saturating_add(1);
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
            tree.as_ref(),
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
            in_worktree: tree.is_some(),
            resume_session_id: task.session_id.clone(),
            resume_provider: task.assigned_provider.clone(),
            fresh_prompt: None,
            json_schema: None,
            max_tokens: None,
            temperature: None,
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

                task.output = Some(resp.content.clone());
                let mut changes = None;
                if let Some(tree) = tree.clone() {
                    let title = task.title.clone();
                    let kept = in_the_background(move || {
                        tree.commit(&title)?;
                        tree.diff()
                    });
                    match kept.await {
                        Ok(diff) => changes = Some(diff),
                        Err(error) => {
                            let _ = ctx.store.add_mission_usage(&mission.id, &resp.usage);
                            let _ = ctx.store.insert_agent_run(&run_record);
                            return failed(&ctx, task, &error);
                        }
                    }
                }
                let worker_persisted = if mission.enable_critic {
                    let _ = ctx.store.add_mission_usage(&mission.id, &resp.usage);
                    let _ = ctx.store.insert_agent_run(&run_record);
                    ctx.events.emit(
                        SwarmEvent::new(&mission.id, SwarmEventKind::AgentSaid, resp.content.clone())
                            .with_task(&task.id)
                            .with_agent(&task.key)
                            .with_data(json!({ "for_review": true })),
                    );
                    task.status = TaskStatus::Verifying;
                    let _ = ctx.store.upsert_task(&task);
                    true
                } else {
                    false
                };
                if mission.enable_critic {

                    let critic_route = mission
                        .critic_route
                        .as_deref()
                        .unwrap_or("critic");

                    let critic_req = BackendRequest {
                        agent_name: format!("tribune:{}", task.key),
                        phase: "critic".to_string(),
                        system_prompt: Some(prompts::critic_system_prompt()),
                        prompt: prompts::critic_user_prompt(&mission.objective, &task, &resp.content, changes.as_deref()),
                        model_override: None,
                        // Where the work is, so the tribune can look at it and run it.
                        working_dir: task.working_dir.clone().or_else(|| mission.working_dir.clone()),
                        use_worktree: Some(false),
                        in_worktree: false,
                        resume_session_id: None,
                        resume_provider: None,
                        fresh_prompt: None,
                        json_schema: Some(prompts::critic_json_schema()),
                        max_tokens: Some(1024),
                        temperature: Some(0.1),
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
                                if cycle < max_revisions {
                                    revision_feedback = Some(format!(
                                        "The reviewer did not return a clear approval; address their notes:\n{}",
                                        preview(&c_resp.content, 600)
                                    ));
                                    task.status = TaskStatus::Running;
                                    let _ = ctx.store.upsert_task(&task);
                                    continue 'cycles;
                                }
                                return failed_review(
                                    &ctx, task, TaskStatus::Failed, "the review gave no clear verdict".into(),
                                );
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

                            if !verdict.approved {
                                if cycle == max_revisions {
                                    let why = format!("the tribune rejected the work: {}", verdict.feedback);
                                    return failed_review(&ctx, task, TaskStatus::Failed, why);
                                }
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
                        Err(e) => {
                            let status = if matches!(e, LegatusError::Cancelled(_)) {
                                TaskStatus::Cancelled
                            } else {
                                TaskStatus::Failed
                            };
                            return failed_review(&ctx, task, status, format!("review failed: {e}"));
                        }
                    }
                }

                // Only accepted work can publish notes, send messages or spawn more work.
                let (bb_directives, peer_messages) =
                    Blackboard::parse_directives(&mission.id, &task.key, &resp.content);
                let spawned = if ctx.allow_dynamic_spawning {
                    prompts::extract_spawned_tasks(&resp.content)
                } else {
                    Vec::new()
                };

                task.status = TaskStatus::Completed;
                task.completed_at = Some(Utc::now());
                let completed_ev = SwarmEvent::new(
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
                }));

                // Return persistence payload so `execute_dag` commits concurrently completed
                // tasks together in ONE SQLite transaction.
                let mut msg_events: Vec<SwarmEvent> = peer_messages
                    .iter()
                    .map(|m| Blackboard::build_message_event(&mission.id, m))
                    .collect();
                msg_events.push(completed_ev);
                return TaskOutcome {
                    task,
                    spawned,
                    pending_persist: Some(PendingPersist {
                        run: (!worker_persisted).then_some(run_record),
                        usage: (!worker_persisted).then_some(resp.usage),
                        bb_directives,
                        messages: peer_messages,
                        events: msg_events,
                    }),
                };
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

                let failed_run = AgentRun {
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
                };
                let failed_ev = SwarmEvent::new(
                    &mission.id,
                    SwarmEventKind::TaskFailed,
                    format!("Task '{}' failed: {err_msg}", task.key),
                )
                .with_task(&task.id)
                .with_agent(&task.key)
                .with_data(json!({ "error": err_msg }));

                return TaskOutcome {
                    task,
                    spawned: Vec::new(),
                    pending_persist: Some(PendingPersist {
                        run: Some(failed_run),
                        usage: None,
                        bb_directives: Vec::new(),
                        messages: Vec::new(),
                        events: vec![failed_ev],
                    }),
                };
            }
        }
    }

    unreachable!("the final attempt always returns a result")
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
        match signal {
            StreamSignal::BrokenOff => {}
            StreamSignal::TextDelta(text) => {
                if events.has_subscribers() {
                    events.emit(event(SwarmEventKind::AgentChunk, text));
                }
            }
            StreamSignal::Thinking(text) => {
                if events.has_subscribers() {
                    events.emit(event(SwarmEventKind::AgentThinking, text));
                }
            }
            StreamSignal::SessionStarted { id, provider } => events.emit(
                event(SwarmEventKind::AgentLog, format!("Session {id} started"))
                    .with_data(json!({ "session_id": id, "provider": provider })),
            ),
            StreamSignal::Model(model) => events.emit(
                event(SwarmEventKind::AgentAssigned, format!("Answering with {model}"))
                    .with_data(json!({ "model": model })),
            ),
            StreamSignal::ToolStarted { id, name, summary } => events.emit(
                event(
                    SwarmEventKind::AgentToolUse,
                    format!("{} {summary}", ToolKind::of(&name).verb(false)),
                )
                .with_data(json!({ "call_id": id, "tool": name, "summary": summary })),
            ),
            StreamSignal::ToolFinished { id, summary, ok, output } => events.emit(
                event(
                    SwarmEventKind::AgentToolResult,
                    if ok { "Done".to_string() } else { "Failed".to_string() },
                )
                .with_data(json!({ "call_id": id, "summary": summary, "ok": ok, "output": output })),
            ),
            StreamSignal::Log(text) => events.emit(event(SwarmEventKind::AgentLog, text)),
        }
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
