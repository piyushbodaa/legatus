use crate::error::{LegatusError, Result};
use crate::models::{
    AgentRun, Mission, MissionPlan, MissionStatus, SwarmEvent, SwarmEventKind, TaskNode,
    TaskNodeSpec, TaskStatus,
};
use crate::orchestrator::dag::{self, DagRunContext};
use crate::orchestrator::prompts;
use crate::orchestrator::worktree;
use crate::providers::BackendRequest;
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

/// Hierarchical Roman Legion topology:
/// 1. Legatus Commander plans a multi-cohort execution DAG.
/// 2. Parallel Cohorts execute the DAG via bounded concurrency with Blackboard sharing & optional Critic verification.
/// 3. Legatus Commander synthesizes all deliverables into the final Mission Report.
pub async fn run_legion(
    mission: &Mission,
    explicit_worker_route: bool,
    ctx: DagRunContext,
) -> Result<String> {
    // Phase 1: Strategic Planning
    ctx.store
        .update_mission_status(&mission.id, MissionStatus::Planning, None, None)?;
    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::MissionStatusChanged,
            format!(
                "Commander planning DAG via route '{}'",
                mission.commander_route
            ),
        )
        .with_agent("commander"),
    );

    let bb_ctx = ctx
        .blackboard
        .render_context(&mission.id, "commander", 4000)
        .unwrap_or_default();

    let plan_req = BackendRequest {
        agent_name: "commander:planner".to_string(),
        phase: "plan".to_string(),
        system_prompt: Some(prompts::planner_system_prompt()),
        prompt: prompts::planner_user_prompt(
            &mission.objective,
            &mission.worker_route,
            mission.working_dir.as_deref(),
            &bb_ctx,
        ),
        model_override: None,
        working_dir: mission.working_dir.clone(),
        use_worktree: Some(false),
        in_worktree: false,
        resume_session_id: None,
        resume_provider: None,
        fresh_prompt: None,
        json_schema: Some(prompts::planner_json_schema()),
        max_tokens: Some(4096),
        temperature: Some(0.2),
        stream_sink: Some(dag::make_stream_sink(
            ctx.events.clone(),
            mission.id.clone(),
            None,
            "commander:planner".to_string(),
        )),
        cancel: ctx.cancel.clone(),
    };

    let plan_resp = ctx
        .router
        .execute(
            &mission.id,
            None,
            &mission.commander_route,
            plan_req,
            ctx.timeout_secs,
        )
        .await?;

    let _ = ctx.store.add_mission_usage(&mission.id, &plan_resp.usage);
    let _ = ctx.store.insert_agent_run(&AgentRun {
        id: Uuid::new_v4().to_string(),
        mission_id: mission.id.clone(),
        task_id: None,
        agent_name: "commander:planner".to_string(),
        phase: "plan".to_string(),
        route: mission.commander_route.clone(),
        provider: plan_resp.provider.clone(),
        model: plan_resp.model.clone(),
        session_id: plan_resp.session_id.clone(),
        status: "completed".to_string(),
        duration_ms: plan_resp.duration_ms,
        usage: plan_resp.usage.clone(),
        output_preview: Some(plan_resp.content.chars().take(400).collect()),
        error: None,
        created_at: Utc::now(),
    });

    // Extract and validate DAG; gracefully fall back if model output had malformed JSON.
    let mut plan: MissionPlan = prompts::extract_json_value(&plan_resp.content)
        .and_then(|v| serde_json::from_value(v).ok())
        .filter(|p: &MissionPlan| !p.tasks.is_empty())
        .unwrap_or_else(|| MissionPlan {
            strategy: "Direct single-cohort execution fallback".to_string(),
            tasks: vec![TaskNodeSpec {
                key: "cohort_primary".to_string(),
                title: "Primary Mission Execution".to_string(),
                description: mission.objective.clone(),
                role: "centurion".to_string(),
                route: mission.worker_route.clone(),
                model_override: None,
                depends_on: Vec::new(),
                verification_criteria: None,
                system_prompt: None,
                working_dir: mission.working_dir.clone(),
                use_worktree: None,
                priority: 10,
            }],
        });

    // Normalize worker routes when user explicitly pinned a worker route (e.g. `claude-cli,codex-cli` or `mock`).
    for t in &mut plan.tasks {
        if explicit_worker_route || t.route.trim().is_empty() {
            t.route = mission.worker_route.clone();
        }
    }

    // Normalize empty or duplicate task keys so SQLite UNIQUE(mission_id, task_key) never fails.
    let mut seen_keys = std::collections::HashSet::new();
    for (idx, t) in plan.tasks.iter_mut().enumerate() {
        let base = if t.key.trim().is_empty() {
            format!("task_{}", idx + 1)
        } else {
            t.key.trim().to_string()
        };
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while !seen_keys.insert(candidate.clone()) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        t.key = candidate;
    }

    // Validate DAG; if planner accidentally introduced a cycle or invalid dependency, strip broken edges cleanly.
    if dag::validate_dag(&plan.tasks).is_err() {
        let valid_keys: std::collections::HashSet<String> =
            plan.tasks.iter().map(|t| t.key.clone()).collect();
        for t in &mut plan.tasks {
            t.depends_on
                .retain(|d| d != &t.key && valid_keys.contains(d));
        }
        if dag::validate_dag(&plan.tasks).is_err() {
            for t in &mut plan.tasks {
                t.depends_on.clear();
            }
        }
    }

    if !plan.strategy.trim().is_empty() {
        let _ = ctx.blackboard.set(
            &mission.id,
            "mission_strategy",
            json!(plan.strategy),
            "commander",
        );
    }

    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::PlanCreated,
            format!(
                "Commander planned {} tasks across the legion (via {})",
                plan.tasks.len(),
                plan_resp.provider
            ),
        )
        .with_agent("commander")
        .with_data(json!({
            "strategy": plan.strategy,
            "task_count": plan.tasks.len(),
            "tasks": plan.tasks.iter().map(|t| json!({
                "key": t.key,
                "title": t.title,
                "description": t.description,
                "route": t.route,
                "depends_on": t.depends_on,
            })).collect::<Vec<_>>(),
        })),
    );

    // Phase 2: Parallel Cohort Execution
    ctx.store
        .update_mission_status(&mission.id, MissionStatus::Running, None, None)?;
    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::MissionStatusChanged,
            format!(
                "Executing {} planned tasks (concurrency cap: {})",
                plan.tasks.len(),
                mission.max_concurrency
            ),
        )
        .with_agent("commander"),
    );

    let nodes: Vec<TaskNode> = plan
        .tasks
        .into_iter()
        .map(|spec| dag::node(mission, spec))
        .collect();
    let completed_tasks = dag::execute_dag(mission, nodes, ctx.clone()).await?;

    // Phase 3: Final Synthesis
    synthesize_mission(mission, &completed_tasks, &ctx).await
}

/// Shared final synthesis step used by Legion, Swarm, Council, and DAG topologies.
pub async fn synthesize_mission(
    mission: &Mission,
    completed_tasks: &[TaskNode],
    ctx: &DagRunContext,
) -> Result<String> {
    if ctx.cancel.is_cancelled() {
        return Err(LegatusError::Cancelled("recalled".into()));
    }
    let (home, order, parts) = (ctx.trees.clone(), mission.clone(), completed_tasks.to_vec());
    let note = dag::in_the_background(move || Ok(worktree::gather(&home, &order, &parts))).await?;
    // Nobody should be paid to report that nothing was done, and it has not been done well.
    let done = |t: &TaskNode| t.status == TaskStatus::Completed;
    if !completed_tasks.iter().any(done) {
        let why = completed_tasks.iter().find(|t| t.status == TaskStatus::Failed);
        let why = why.and_then(|t| Some(format!(". {}: {}", t.key, t.error.as_deref()?))).unwrap_or_default();
        let left = if note.is_empty() { note } else { format!("\n\n{note}") };
        return Err(LegatusError::Unfinished(format!("nobody could do their part{why}{left}")));
    }
    ctx.store
        .update_mission_status(&mission.id, MissionStatus::Synthesizing, None, None)?;
    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::MissionStatusChanged,
            format!(
                "Synthesizing {} cohort deliverables via route '{}'",
                completed_tasks.len(),
                mission.commander_route
            ),
        )
        .with_agent("commander"),
    );

    let bb_ctx = ctx
        .blackboard
        .render_context(&mission.id, "commander", 8000)
        .unwrap_or_default();
    let mut prompt = prompts::synthesizer_user_prompt(&mission.objective, completed_tasks, &bb_ctx);
    if !note.is_empty() {
        prompt.push_str(&format!(
            "\n{note}\n\nThe files in your folder do not have these changes. Look at them with `git diff HEAD...<branch>` if you need to. This section is added to your report, so do not repeat it.\n"
        ));
    }

    let synth_req = BackendRequest {
        agent_name: "commander:synthesizer".to_string(),
        phase: "synthesize".to_string(),
        system_prompt: Some(prompts::synthesizer_system_prompt()),
        prompt,
        model_override: None,
        working_dir: mission.working_dir.clone(),
        use_worktree: Some(false),
        in_worktree: false,
        resume_session_id: None,
        resume_provider: None,
        fresh_prompt: None,
        json_schema: None,
        max_tokens: Some(4096),
        temperature: Some(0.3),
        stream_sink: Some(dag::make_stream_sink(
            ctx.events.clone(),
            mission.id.clone(),
            None,
            "commander:synthesizer".to_string(),
        )),
        cancel: ctx.cancel.clone(),
    };

    let synth_resp = ctx
        .router
        .execute(
            &mission.id,
            None,
            &mission.commander_route,
            synth_req,
            ctx.timeout_secs,
        )
        .await;
    let synth_resp = match synth_resp {
        Ok(answer) => answer,
        // The report is missing, but the work is not.
        Err(LegatusError::Cancelled(why)) => return Err(LegatusError::Cancelled(why)),
        Err(error) if !note.is_empty() => {
            return Err(LegatusError::Unfinished(format!("the report could not be written: {error}\n\n{note}")));
        }
        Err(error) => return Err(error),
    };

    let _ = ctx.store.add_mission_usage(&mission.id, &synth_resp.usage);
    let _ = ctx.store.insert_agent_run(&AgentRun {
        id: Uuid::new_v4().to_string(),
        mission_id: mission.id.clone(),
        task_id: None,
        agent_name: "commander:synthesizer".to_string(),
        phase: "synthesize".to_string(),
        route: mission.commander_route.clone(),
        provider: synth_resp.provider.clone(),
        model: synth_resp.model.clone(),
        session_id: synth_resp.session_id.clone(),
        status: "completed".to_string(),
        duration_ms: synth_resp.duration_ms,
        usage: synth_resp.usage.clone(),
        output_preview: Some(synth_resp.content.chars().take(400).collect()),
        error: None,
        created_at: Utc::now(),
    });

    if note.is_empty() {
        return Ok(synth_resp.content);
    }
    Ok(format!("{}\n\n{note}", synth_resp.content.trim_end()))
}
