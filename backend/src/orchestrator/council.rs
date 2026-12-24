use crate::error::Result;
use crate::models::{
    AgentSpec, Mission, MissionStatus, SwarmEvent, SwarmEventKind, TaskNode, TaskNodeSpec,
};
use crate::orchestrator::dag::{self, DagRunContext};
use crate::orchestrator::legion::synthesize_mission;
use serde_json::json;

/// Multi-round Adversarial Council / Debate topology:
/// Heterogeneous models/CLIs propose independent answers in Round 1, then critique and refine
/// against every peer's prior position across Rounds 2..K before Commander consensus synthesis.
pub async fn run_council(
    mission: &Mission,
    agents: &[AgentSpec],
    rounds: usize,
    mut ctx: DagRunContext,
) -> Result<String> {
    ctx.store
        .update_mission_status(&mission.id, MissionStatus::Running, None, None)?;
    ctx.default_phase = "council_round".to_string();

    let seats: Vec<AgentSpec> = if !agents.is_empty() {
        agents.to_vec()
    } else {
        vec![
            AgentSpec {
                name: "architect".into(),
                role: "chief_architect".into(),
                system_prompt: Some(
                    "You are the Chief Architect on the Legatus Council. Advocate for clean design, strong abstractions, and scalability."
                        .into(),
                ),
                route: Some(mission.worker_route.clone()),
                model_override: None,
                task_prompt: None,
                working_dir: mission.working_dir.clone(),
                use_worktree: Some(false),
            },
            AgentSpec {
                name: "skeptic".into(),
                role: "adversarial_skeptic".into(),
                system_prompt: Some(
                    "You are the Adversarial Skeptic on the Legatus Council. Challenge assumptions, surface hidden failure modes, security holes, and operational traps."
                        .into(),
                ),
                route: Some(mission.worker_route.clone()),
                model_override: None,
                task_prompt: None,
                working_dir: mission.working_dir.clone(),
                use_worktree: Some(false),
            },
            AgentSpec {
                name: "pragmatist".into(),
                role: "pragmatic_builder".into(),
                system_prompt: Some(
                    "You are the Pragmatic Builder on the Legatus Council. Focus on execution speed, simplicity, concrete trade-offs, and shipping value."
                        .into(),
                ),
                route: Some(mission.worker_route.clone()),
                model_override: None,
                task_prompt: None,
                working_dir: mission.working_dir.clone(),
                use_worktree: Some(false),
            },
        ]
    };

    let num_rounds = rounds.clamp(1, 6);
    let mut specs = Vec::new();
    let mut prev_round_keys: Vec<String> = Vec::new();

    for round in 1..=num_rounds {
        let mut this_round_keys = Vec::new();
        for (i, seat) in seats.iter().enumerate() {
            let key = format!("r{round}_{}_{}", i + 1, sanitize(&seat.name));
            let description = if round == 1 {
                format!(
                    "Council Round 1/{num_rounds} (Independent Opening Position).\n\nObjective:\n{}\n\nPresent your strongest independent proposal and concrete reasoning.",
                    seat.task_prompt.as_deref().unwrap_or(&mission.objective)
                )
            } else {
                format!(
                    "Council Round {round}/{num_rounds} (Cross-Critique & Refinement).\n\nReview the upstream Round {} positions from all council members above.\n1. Identify strongest points of agreement.\n2. Challenge weaknesses or blind spots in peers' arguments.\n3. Deliver your refined, battle-tested position.",
                    round - 1
                )
            };

            specs.push(TaskNodeSpec {
                key: key.clone(),
                title: format!("Round {round} — {}", seat.name),
                description,
                role: if seat.role.trim().is_empty() {
                    seat.name.clone()
                } else {
                    seat.role.clone()
                },
                route: seat
                    .route
                    .clone()
                    .unwrap_or_else(|| mission.worker_route.clone()),
                model_override: seat.model_override.clone(),
                depends_on: prev_round_keys.clone(),
                verification_criteria: None,
                system_prompt: seat.system_prompt.clone(),
                working_dir: seat
                    .working_dir
                    .clone()
                    .or_else(|| mission.working_dir.clone()),
                use_worktree: seat.use_worktree,
                priority: ((num_rounds - round + 1) * 10) as i32,
            });
            this_round_keys.push(key);
        }
        prev_round_keys = this_round_keys;
    }

    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::PlanCreated,
            format!(
                "Convened Council of {} members across {} debate rounds ({} total turns)",
                seats.len(),
                num_rounds,
                specs.len()
            ),
        )
        .with_agent("commander")
        .with_data(json!({
            "seats": seats.iter().map(|s| &s.name).collect::<Vec<_>>(),
            "rounds": num_rounds,
        })),
    );

    let nodes: Vec<TaskNode> = specs
        .into_iter()
        .map(|s| TaskNode::from_spec(&mission.id, s))
        .collect();
    let completed = dag::execute_dag(mission, nodes, ctx.clone()).await?;
    synthesize_mission(mission, &completed, &ctx).await
}

fn sanitize(s: &str) -> String {
    let cleaned: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "councilor".to_string()
    } else {
        trimmed.to_string()
    }
}
