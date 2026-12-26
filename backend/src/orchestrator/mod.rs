pub mod council;
pub mod dag;
pub mod legion;
pub mod prompts;
pub mod swarm;
pub mod worktree;

use crate::blackboard::Blackboard;
use crate::board::BoardEngine;
use crate::config::LegatusConfig;
use crate::error::{LegatusError, Result};
use crate::events::EventBus;
use crate::models::{
    CreateMissionRequest, Mission, MissionDetail, MissionStatus, SwarmEvent, SwarmEventKind,
    TaskNode, TaskStatus, Topology, UsageStats,
};
use crate::providers::ProviderRegistry;
use crate::router::ModelRouter;
use crate::store::Store;
use chrono::Utc;
use dag::DagRunContext;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};
use uuid::Uuid;

/// Core Legatus Orchestrator Engine coordinating missions, agent routing,
/// CLI agent pools, shared blackboard state, persistence, and live cancellation.
#[derive(Clone)]
pub struct OrchestratorEngine {
    pub config: Arc<LegatusConfig>,
    pub store: Store,
    pub events: EventBus,
    pub blackboard: Blackboard,
    pub router: ModelRouter,
    pub boards: BoardEngine,
    active_tokens: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl OrchestratorEngine {
    pub fn new(config: LegatusConfig) -> Result<Self> {
        let config_arc = Arc::new(config);
        let store = Store::open(&config_arc.storage.database_path)?;
        let events = EventBus::new(store.clone());
        let blackboard = Blackboard::new(store.clone(), events.clone());
        let registry = ProviderRegistry::from_config(&config_arc);
        let router = ModelRouter::new(&config_arc, registry, events.clone());
        let boards = BoardEngine::new(
            config_arc.clone(),
            store.clone(),
            events.clone(),
            router.clone(),
        );

        Ok(Self {
            config: config_arc,
            store,
            events,
            blackboard,
            router,
            boards,
            active_tokens: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Validate, persist, and asynchronously launch a new mission. Returns immediately.
    pub fn submit_mission(&self, req: CreateMissionRequest) -> Result<(Mission, JoinHandle<()>)> {
        if req.objective.trim().is_empty() {
            return Err(LegatusError::Validation(
                "the order is empty. Say what has to be done".to_string(),
            ));
        }

        if req.topology == Topology::Dag {
            dag::validate_dag(&req.tasks)?;
        }

        let mission_id = Uuid::new_v4().to_string();
        let title = req
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| derive_title(&req.objective));

        let commander_route = req
            .commander_route
            .clone()
            .unwrap_or_else(|| "commander".to_string());
        let explicit_worker_route = req.worker_route.is_some();
        let worker_route = req
            .worker_route
            .clone()
            .unwrap_or_else(|| "legionnaire".to_string());
        let critic_route = req
            .critic_route
            .clone()
            .or_else(|| req.enable_critic.then(|| "critic".to_string()));

        let max_concurrency = req
            .max_concurrency
            .unwrap_or(self.config.orchestrator.default_mission_concurrency)
            .clamp(1, self.config.orchestrator.max_global_concurrency.max(1));
        let max_revisions = req
            .max_revisions
            .unwrap_or(self.config.orchestrator.default_max_revisions);
        let timeout_secs = req
            .task_timeout_secs
            .unwrap_or(self.config.orchestrator.default_task_timeout_secs);

        let mission = Mission {
            id: mission_id.clone(),
            title,
            objective: req.objective.clone(),
            topology: req.topology,
            status: MissionStatus::Pending,
            working_dir: req.working_dir.clone(),
            commander_route,
            worker_route,
            critic_route,
            max_concurrency,
            enable_critic: req.enable_critic,
            max_revisions,
            final_output: None,
            error: None,
            usage: UsageStats::default(),
            config_json: serde_json::to_value(&req)?,
            created_at: Utc::now(),
            started_at: None,
            completed_at: None,
        };

        self.store.insert_mission(&mission)?;

        for (k, v) in &req.initial_blackboard {
            let _ = self.blackboard.set(&mission.id, k, v.clone(), "user");
        }

        self.events.emit(
            SwarmEvent::new(
                &mission.id,
                SwarmEventKind::MissionCreated,
                format!(
                    "Mission '{}' created (topology: {:?}, concurrency: {})",
                    mission.title, mission.topology, mission.max_concurrency
                ),
            )
            .with_data(json!({
                "campaign": crate::store::campaign_of(&mission),
                "topology": mission.topology,
                "commander_route": mission.commander_route,
                "worker_route": mission.worker_route,
                "max_concurrency": mission.max_concurrency,
            })),
        );

        let cancel = CancellationToken::new();
        self.active_tokens
            .lock()
            .insert(mission_id.clone(), cancel.clone());

        let engine = self.clone();
        let mission_clone = mission.clone();
        let req_clone = req;

        let handle = tokio::spawn(async move {
            struct MissionGuard {
                engine: OrchestratorEngine,
                mission_id: String,
                settled: bool,
            }
            impl Drop for MissionGuard {
                fn drop(&mut self) {
                    if !self.settled {
                        self.engine.active_tokens.lock().remove(&self.mission_id);
                        if std::thread::panicking() {
                            let err_msg = "mission panicked unexpectedly";
                            let _ = self.engine.store.update_mission_status(
                                &self.mission_id,
                                MissionStatus::Failed,
                                None,
                                Some(err_msg),
                            );
                            self.engine.events.emit(
                                SwarmEvent::new(
                                    &self.mission_id,
                                    SwarmEventKind::MissionFailed,
                                    format!("Mission failed: {err_msg}"),
                                )
                                .with_data(json!({ "error": err_msg })),
                            );
                        }
                    }
                }
            }
            let mut guard = MissionGuard {
                engine: engine.clone(),
                mission_id: mission_clone.id.clone(),
                settled: false,
            };

            let ctx = DagRunContext {
                store: engine.store.clone(),
                events: engine.events.clone(),
                blackboard: engine.blackboard.clone(),
                router: engine.router.clone(),
                timeout_secs,
                allow_dynamic_spawning: req_clone.allow_dynamic_spawning,
                max_dynamic_tasks: req_clone.max_dynamic_tasks.unwrap_or(8),
                default_phase: "worker".to_string(),
                default_use_worktree: req_clone.use_worktree,
                trees: worktree::home(&engine.config.storage.database_path),
                cancel: cancel.clone(),
            };

            let work = async {
                match mission_clone.topology {
                    Topology::Legion => {
                        legion::run_legion(&mission_clone, explicit_worker_route, ctx).await
                    }
                    Topology::Swarm => {
                        let size = req_clone.swarm_size.unwrap_or(4);
                        swarm::run_swarm(&mission_clone, &req_clone.agents, size, ctx).await
                    }
                    Topology::Council => {
                        let rounds = req_clone.council_rounds.unwrap_or(2);
                        council::run_council(&mission_clone, &req_clone.agents, rounds, ctx).await
                    }
                    Topology::Dag => run_explicit_dag(&mission_clone, req_clone.tasks, ctx).await,
                }
            };
            let outcome = tokio::select! {
                outcome = work => outcome,
                never = watch_for_recall(&engine.store, &mission_clone.id, &cancel) => match never {},
            };

            engine.active_tokens.lock().remove(&mission_clone.id);
            guard.settled = true;
            // Recalled at the last moment is recalled all the same.
            let outcome = match outcome {
                Ok(_) if cancel.is_cancelled() => Err(LegatusError::Cancelled("recalled".into())),
                other => other,
            };

            match outcome {
                Ok(final_output) => {
                    let undone = engine.store.list_tasks(&mission_clone.id).map_or(None, |tasks| not_done(&tasks));
                    let status = if undone.is_some() { MissionStatus::Partial } else { MissionStatus::Completed };
                    let _ = engine.store.update_mission_status(
                        &mission_clone.id,
                        status,
                        Some(&final_output),
                        undone.as_deref(),
                    );
                    let final_mission = engine.store.get_mission(&mission_clone.id).ok();
                    engine.events.emit(
                        SwarmEvent::new(
                            &mission_clone.id,
                            SwarmEventKind::MissionCompleted,
                            match &undone {
                                None => format!("Mission '{}' completed successfully", mission_clone.title),
                                Some(what) => format!("Mission '{}' was partly done. {what}", mission_clone.title),
                            },
                        )
                        .with_data(json!({
                            "usage": final_mission.map(|m| m.usage),
                        })),
                    );
                    info!("mission {} completed", mission_clone.id);
                }
                Err(LegatusError::Cancelled(reason)) => {
                    let _ = engine.store.update_mission_status(
                        &mission_clone.id,
                        MissionStatus::Cancelled,
                        None,
                        Some(&reason),
                    );
                    engine.events.emit(
                        SwarmEvent::new(
                            &mission_clone.id,
                            SwarmEventKind::MissionCancelled,
                            format!("Mission cancelled: {reason}"),
                        )
                        .with_data(json!({ "reason": reason })),
                    );
                    info!("mission {} cancelled: {reason}", mission_clone.id);
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    let _ = engine.store.update_mission_status(
                        &mission_clone.id,
                        MissionStatus::Failed,
                        None,
                        Some(&err_msg),
                    );
                    engine.events.emit(
                        SwarmEvent::new(
                            &mission_clone.id,
                            SwarmEventKind::MissionFailed,
                            format!("Mission failed: {err_msg}"),
                        )
                        .with_data(json!({ "error": err_msg })),
                    );
                    error!("mission {} failed: {err_msg}", mission_clone.id);
                }
            }
        });

        Ok((mission, handle))
    }

    /// Submit a mission and block asynchronously until completion, returning the full detail snapshot.
    pub async fn run_mission_blocking(&self, req: CreateMissionRequest) -> Result<MissionDetail> {
        let (mission, handle) = self.submit_mission(req)?;
        let _ = handle.await;
        self.store.get_mission_detail(&mission.id)
    }

    /// Cancel an active mission, immediately terminating running CLI child processes and pending tasks.
    pub fn cancel_mission(&self, mission_id: &str) -> Result<Mission> {
        let mission = self.store.get_mission(mission_id)?;
        if mission.status.is_terminal() {
            return Ok(mission);
        }
        if let Some(tok) = self.active_tokens.lock().get(mission_id) {
            tok.cancel();
        }
        self.store.update_mission_status(
            mission_id,
            MissionStatus::Cancelled,
            None,
            Some("cancelled by operator"),
        )?;
        self.store.get_mission(mission_id)
    }

    /// Stop everything that is running, and wait until it has stopped. Agents run in
    /// sessions of their own, so closing the terminal would not reach them.
    pub async fn shutdown(&self) {
        for (id, token) in self.active_tokens.lock().iter() {
            // Said first, because what has ended keeps its reason.
            let _ = self.store.update_mission_status(id, MissionStatus::Cancelled, None, Some(crate::store::CLOSED));
            token.cancel();
        }
        self.boards.interrupt_all();
        let start = Instant::now();
        let limit = Duration::from_secs(4);
        while self.running_missions() + self.boards.working_agents() > 0 && start.elapsed() < limit {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        crate::providers::cli::all_stopped(limit.saturating_sub(start.elapsed())).await;
        let _ = self.store.flush_events();
    }

    /// Whether this process carries out a mission, and hears about it at once.
    pub fn runs_here(&self, mission_id: &str) -> bool {
        self.active_tokens.lock().contains_key(mission_id)
    }

    /// Missions running at this moment.
    pub fn running_missions(&self) -> usize {
        self.active_tokens.lock().len()
    }

    /// Prepare a new order that carries on from an earlier one: it belongs to the same
    /// campaign, and every agent can read what was asked and reported before.
    pub fn follow_up(&self, earlier_id: &str, mut req: CreateMissionRequest) -> Result<CreateMissionRequest> {
        let earlier = self.store.get_mission(earlier_id)?;
        let campaign = earlier
            .config_json
            .pointer("/metadata/campaign")
            .and_then(|v| v.as_str())
            .unwrap_or(&earlier.id)
            .to_string();
        req.metadata.insert("campaign".into(), json!(campaign));
        req.initial_blackboard.insert("earlier_order".into(), json!(earlier.objective));
        let both = [earlier.error, earlier.final_output].into_iter().flatten().collect::<Vec<_>>().join("\n\n");
        if let Some(report) = Some(both).filter(|b| !b.is_empty()) {
            req.initial_blackboard
                .insert("earlier_report".into(), json!(crate::providers::tool::clip(&report, 6_000)));
        }
        if req.working_dir.is_none() {
            req.working_dir = earlier.working_dir;
        }
        Ok(req)
    }

    /// Clone a historical mission's original request configuration and launch a fresh replay.
    pub fn replay_mission(&self, mission_id: &str) -> Result<(Mission, JoinHandle<()>)> {
        let past = self.store.get_mission(mission_id)?;
        let req: CreateMissionRequest = serde_json::from_value(past.config_json).map_err(|e| {
            LegatusError::Validation(format!("cannot deserialize past mission config: {e}"))
        })?;
        self.submit_mission(req)
    }
}

/// Ends the work on a mission that was recalled from another process, such as `legatus
/// recall` in a second terminal. This only gives the sign. The work itself then winds up.
async fn watch_for_recall(store: &Store, mission_id: &str, cancel: &CancellationToken) -> Infallible {
    while !cancel.is_cancelled() {
        tokio::time::sleep(LOOK_AROUND).await;
        if store.is_recalled(mission_id).unwrap_or(false) {
            cancel.cancel();
        }
    }
    std::future::pending().await
}

/// How often running work looks whether it was stopped by another process.
pub const LOOK_AROUND: Duration = Duration::from_millis(700);

async fn run_explicit_dag(
    mission: &Mission,
    specs: Vec<crate::models::TaskNodeSpec>,
    ctx: DagRunContext,
) -> Result<String> {
    ctx.store
        .update_mission_status(&mission.id, MissionStatus::Running, None, None)?;
    ctx.events.emit(
        SwarmEvent::new(
            &mission.id,
            SwarmEventKind::PlanCreated,
            format!("Carrying out a plan of {} tasks", specs.len()),
        )
        .with_data(json!({
            "task_count": specs.len(),
            "tasks": specs.iter().map(|t| json!({
                "key": t.key,
                "title": t.title,
                "description": t.description,
                "depends_on": t.depends_on,
            })).collect::<Vec<_>>(),
        })),
    );
    let nodes: Vec<TaskNode> = specs.into_iter().map(|s| dag::node(mission, s)).collect();
    let completed = dag::execute_dag(mission, nodes, ctx.clone()).await?;
    legion::synthesize_mission(mission, &completed, &ctx).await
}

/// What of the work was not done, if anything: `1 of 3 parts was not done. b failed.`
fn not_done(tasks: &[TaskNode]) -> Option<String> {
    let names = |status: TaskStatus| {
        let keys: Vec<&str> = tasks.iter().filter(|t| t.status == status).map(|t| t.key.as_str()).collect();
        (keys.len(), keys.join(", "))
    };
    let ((failed, who_failed), (skipped, who_skipped)) = (names(TaskStatus::Failed), names(TaskStatus::Skipped));
    let count = failed + skipped;
    if count == 0 {
        return None;
    }
    let mut said = format!("{count} of {} parts {} not done.", tasks.len(), if count == 1 { "was" } else { "were" });
    if failed > 0 {
        said.push_str(&format!(" Failed: {who_failed}."));
    }
    if skipped > 0 {
        said.push_str(&format!(" Skipped: {who_skipped}."));
    }
    Some(said)
}

/// The first line of an order, short enough for a list.
pub fn derive_title(objective: &str) -> String {
    let first_line = objective.lines().next().unwrap_or(objective).trim();
    if first_line.chars().count() <= 72 {
        first_line.to_string()
    } else {
        let mut s: String = first_line.chars().take(69).collect();
        s.push('…');
        s
    }
}
