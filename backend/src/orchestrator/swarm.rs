use crate::error::Result;
use crate::models::{
    AgentSpec, Mission, MissionStatus, SwarmEvent, SwarmEventKind, TaskNode, TaskNodeSpec,
};
use crate::orchestrator::dag::{self, DagRunContext};
use crate::orchestrator::legion::synthesize_mission;
use serde_json::json;

const DEFAULT_SWARM_LENSES: &[(&str, &str)] = &[
    (
        "architect",
        "Focus on system architecture, modularity, clean abstractions, and long-term maintainability.",
    ),
    (
        "implementer",
        "Focus on concrete, production-ready implementation details, algorithms, and developer ergonomics.",
    ),
    (
        "adversary",
        "Focus on failure modes, edge cases, race conditions, security risks, and adversarial stress testing.",
    ),
    (
        "optimizer",
        "Focus on performance, throughput, latency, cost efficiency, and scalability bottlenecks.",
    ),
    (
        "operator",
        "Focus on observability, deployment, debugging workflows, recovery, and operational resilience.",
    ),
    (
        "verifier",
        "Focus on test strategy, invariants, formal contracts, and regression prevention.",
    ),
];

/// Parallel Swarm (Fan-Out / Map-Reduce) topology:
/// Dispatches N agents concurrently across the configured provider/CLI pool (e.g. Claude Code CLI + Codex CLI),
/// shares findings via the Blackboard, then aggregates all outputs via the Commander Synthesizer.
pub async fn run_swarm(
    mission: &Mission,
    agents: &[AgentSpec],
    swarm_size: usize,
    ctx: DagRunContext,
) -> Result<String> {
    ctx.store
        .update_mission_status(&mission.id, MissionStatus::Running, None, None)?;

    let specs: Vec<TaskNodeSpec> = if !agents.is_empty() {
        agents
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let key = sanitize_key(&a.name, i + 1);
                let role = if a.role.trim().is_empty() {
                    "legionnaire".to_string()
                } else {
                    a.role.clone()
                };
                TaskNodeSpec {
                    key,
                    title: format!("Swarm Agent: {}", a.name),
                    description: a
                        .task_prompt
                        .clone()
                        .unwrap_or_else(|| mission.objective.clone()),
                    role,
                    route: a
                        .route
                        .clone()
                        .unwrap_or_else(|| mission.worker_route.clone()),
                    model_override: a.model_override.clone(),
                    depends_on: Vec::new(),
                    verification_criteria: None,
                    system_prompt: a.system_prompt.clone(),
                    working_dir: a
                        .working_dir
                        .clone()
                        .or_else(|| mission.working_dir.clone()),
                    use_worktree: a.use_worktree,
                    priority: (agents.len() - i) as i32,
                }
            })
            .collect()
    } else {
        let count = swarm_size.max(1);
        (0..count)
            .map(|i| {
                let (lens_name, lens_guidance) =
                    DEFAULT_SWARM_LENSES[i % DEFAULT_SWARM_LENSES.len()];
                let unit_num = i + 1;
                TaskNodeSpec {
                    key: format!("legionnaire_{unit_num:02}_{lens_name}"),
                    title: format!("Legionnaire #{unit_num} ({lens_name})"),
                    description: format!(
                        "{}\n\nAssigned specialist lens (#{unit_num}/{count}): {lens_guidance}",
                        mission.objective
                    ),
                    role: lens_name.to_string(),
                    route: mission.worker_route.clone(),
                    model_override: None,
                    depends_on: Vec::new(),
                    verification_criteria: None,
                    system_prompt: None,
                    working_dir: mission.working_dir.clone(),
                    use_worktree: None,
                    priority: (count - i) as i32,
                }
            })
            .collect()
    };

    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::PlanCreated,
            format!(
                "Launching parallel swarm of {} legionnaires (concurrency cap: {})",
                specs.len(),
                mission.max_concurrency
            ),
        )
        .with_agent("commander")
        .with_data(json!({
            "swarm_size": specs.len(),
            "worker_route": mission.worker_route,
        })),
    );

    let nodes: Vec<TaskNode> = specs
        .into_iter()
        .map(|s| TaskNode::from_spec(&mission.id, s))
        .collect();

    let completed = dag::execute_dag(mission, nodes, ctx.clone()).await?;
    synthesize_mission(mission, &completed, &ctx).await
}

fn sanitize_key(name: &str, idx: usize) -> String {
    let cleaned: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        format!("agent_{idx:02}")
    } else {
        format!("{trimmed}_{idx:02}")
    }
}
