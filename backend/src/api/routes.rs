use crate::error::Result;
use crate::models::{
    AgentMessage, AgentRun, BlackboardEntry, BoardAgent, BoardDetail, BoardMessage,
    CreateBoardRequest, CreateMissionRequest, EnlistAgentRequest, Mission, MissionDetail,
    PostBoardMessageRequest, SwarmBoard, SwarmEvent, SwarmGraph, TaskNode,
};
use crate::orchestrator::OrchestratorEngine;
use crate::router::{ProviderRuntimeStatus, RouteSummary};
use crate::store::SystemStats;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CreateMissionQuery {
    /// If true, block until mission reaches a terminal state and return `MissionDetail`.
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Deserialize)]
pub struct SetBlackboardRequest {
    pub value: Value,
    #[serde(default = "default_operator")]
    pub author: String,
}

#[derive(Debug, Deserialize)]
pub struct PostMessageRequest {
    #[serde(default = "default_operator")]
    pub sender: String,
    #[serde(default = "default_broadcast")]
    pub recipient: String,
    #[serde(default = "default_topic")]
    pub topic: String,
    pub content: String,
}

fn default_operator() -> String {
    "operator".to_string()
}

fn default_broadcast() -> String {
    "*".to_string()
}

fn default_topic() -> String {
    "directive".to_string()
}

pub async fn health(State(engine): State<OrchestratorEngine>) -> Result<Json<Value>> {
    let providers = engine.router.provider_statuses();
    let ready_count = providers
        .iter()
        .filter(|p| p.status.enabled && p.status.ready)
        .count();
    let cli_ready: Vec<String> = providers
        .iter()
        .filter(|p| p.status.is_cli_agent && p.status.enabled && p.status.ready)
        .map(|p| p.status.name.clone())
        .collect();
    let stats = engine.store.get_system_stats()?;
    Ok(Json(json!({
        "status": "ok",
        "service": "legatus",
        "version": env!("CARGO_PKG_VERSION"),
        "ready_providers": ready_count,
        "ready_cli_agents": cli_ready,
        "running_missions": stats.running_missions,
    })))
}

pub async fn system_stats(State(engine): State<OrchestratorEngine>) -> Result<Json<SystemStats>> {
    Ok(Json(engine.store.get_system_stats()?))
}

pub async fn list_providers(
    State(engine): State<OrchestratorEngine>,
) -> Json<Vec<ProviderRuntimeStatus>> {
    Json(engine.router.provider_statuses())
}

pub async fn list_routes(State(engine): State<OrchestratorEngine>) -> Json<Vec<RouteSummary>> {
    Json(engine.router.route_summaries())
}

pub async fn create_mission(
    State(engine): State<OrchestratorEngine>,
    Query(query): Query<CreateMissionQuery>,
    Json(req): Json<CreateMissionRequest>,
) -> Result<axum::response::Response> {
    if query.wait {
        let detail = engine.run_mission_blocking(req).await?;
        Ok((StatusCode::OK, Json(detail)).into_response())
    } else {
        let (mission, _handle) = engine.submit_mission(req)?;
        Ok((StatusCode::ACCEPTED, Json(mission)).into_response())
    }
}

pub async fn list_missions(
    State(engine): State<OrchestratorEngine>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<Mission>>> {
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);
    Ok(Json(engine.store.list_missions(limit, offset)?))
}

pub async fn get_mission(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<MissionDetail>> {
    Ok(Json(engine.store.get_mission_detail(&id)?))
}

pub async fn cancel_mission(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<Mission>> {
    Ok(Json(engine.cancel_mission(&id)?))
}

pub async fn replay_mission(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Mission>)> {
    let (mission, _handle) = engine.replay_mission(&id)?;
    Ok((StatusCode::ACCEPTED, Json(mission)))
}

pub async fn list_mission_tasks(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TaskNode>>> {
    let _ = engine.store.get_mission(&id)?;
    Ok(Json(engine.store.list_tasks(&id)?))
}

pub async fn list_mission_runs(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<Vec<AgentRun>>> {
    let _ = engine.store.get_mission(&id)?;
    Ok(Json(engine.store.list_agent_runs(&id)?))
}

pub async fn list_mission_events(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<SwarmEvent>>> {
    let _ = engine.store.get_mission(&id)?;
    let limit = q.limit.unwrap_or(500).clamp(1, 5000);
    Ok(Json(engine.store.list_events(&id, limit)?))
}

pub async fn list_blackboard(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<Vec<BlackboardEntry>>> {
    let _ = engine.store.get_mission(&id)?;
    Ok(Json(engine.blackboard.list(&id)?))
}

pub async fn set_blackboard(
    State(engine): State<OrchestratorEngine>,
    Path((id, key)): Path<(String, String)>,
    Json(body): Json<SetBlackboardRequest>,
) -> Result<Json<BlackboardEntry>> {
    let _ = engine.store.get_mission(&id)?;
    let entry = engine
        .blackboard
        .set(&id, key, body.value, body.author)?;
    Ok(Json(entry))
}

pub async fn list_messages(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<Vec<AgentMessage>>> {
    let _ = engine.store.get_mission(&id)?;
    Ok(Json(engine.store.list_messages(&id)?))
}

pub async fn post_message(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Json(body): Json<PostMessageRequest>,
) -> Result<(StatusCode, Json<AgentMessage>)> {
    let _ = engine.store.get_mission(&id)?;
    let msg = engine.blackboard.post_message(
        &id,
        body.sender,
        body.recipient,
        body.topic,
        body.content,
    )?;
    Ok((StatusCode::CREATED, Json(msg)))
}

// ---------------------------------------------------------------------------
// Swarm Message Board & Communication Graph Endpoints
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct BoardWaitQuery {
    #[serde(default)]
    pub wait: bool,
    pub wait_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct BoardMessagesQuery {
    pub since_seq: Option<u64>,
    pub limit: Option<usize>,
}

pub async fn create_board(
    State(engine): State<OrchestratorEngine>,
    Query(q): Query<BoardWaitQuery>,
    Json(req): Json<CreateBoardRequest>,
) -> Result<(StatusCode, Json<BoardDetail>)> {
    let detail = engine.boards.create_board(req)?;
    if q.wait {
        let secs = q.wait_secs.unwrap_or(120).clamp(1, 3600);
        let settled = engine
            .boards
            .wait_until_idle(&detail.board.id, Duration::from_secs(secs))
            .await?;
        Ok((StatusCode::CREATED, Json(settled)))
    } else {
        Ok((StatusCode::CREATED, Json(detail)))
    }
}

pub async fn list_boards(
    State(engine): State<OrchestratorEngine>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<SwarmBoard>>> {
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);
    Ok(Json(engine.store.list_boards(limit, offset)?))
}

pub async fn get_board(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<BoardDetail>> {
    Ok(Json(engine.store.get_board_detail(&id)?))
}

pub async fn enlist_board_agent(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Json(req): Json<EnlistAgentRequest>,
) -> Result<(StatusCode, Json<BoardAgent>)> {
    let agent = engine.boards.enlist_agent(&id, req)?;
    Ok((StatusCode::CREATED, Json(agent)))
}

pub async fn stop_board_agent(
    State(engine): State<OrchestratorEngine>,
    Path((id, handle)): Path<(String, String)>,
) -> Result<Json<BoardAgent>> {
    Ok(Json(engine.boards.stop_agent(&id, &handle)?))
}

pub async fn post_board_message(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<BoardWaitQuery>,
    Json(req): Json<PostBoardMessageRequest>,
) -> Result<axum::response::Response> {
    let msg = engine.boards.post_message(&id, req)?;
    if q.wait {
        let secs = q.wait_secs.unwrap_or(120).clamp(1, 3600);
        let settled = engine
            .boards
            .wait_until_idle(&id, Duration::from_secs(secs))
            .await?;
        Ok((StatusCode::OK, Json(settled)).into_response())
    } else {
        Ok((StatusCode::CREATED, Json(msg)).into_response())
    }
}

pub async fn list_board_messages(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<BoardMessagesQuery>,
) -> Result<Json<Vec<BoardMessage>>> {
    let _ = engine.store.get_board(&id)?;
    let since = q.since_seq.unwrap_or(0);
    let limit = q.limit.unwrap_or(200).clamp(1, 2000);
    Ok(Json(engine.store.list_board_messages(&id, since, limit)?))
}

pub async fn pause_board(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<SwarmBoard>> {
    Ok(Json(engine.boards.pause_board(&id)?))
}

pub async fn resume_board(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<SwarmBoard>> {
    Ok(Json(engine.boards.resume_board(&id)?))
}

pub async fn stop_board(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<SwarmBoard>> {
    Ok(Json(engine.boards.stop_board(&id)?))
}

pub async fn board_graph(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
) -> Result<Json<SwarmGraph>> {
    Ok(Json(engine.boards.graph(Some(&id))?))
}

pub async fn global_graph(State(engine): State<OrchestratorEngine>) -> Result<Json<SwarmGraph>> {
    Ok(Json(engine.boards.graph(None)?))
}
