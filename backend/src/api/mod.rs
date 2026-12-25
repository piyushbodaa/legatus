pub mod routes;
pub mod stream;

use crate::orchestrator::OrchestratorEngine;
use axum::{
    Router,
    routing::{get, post, put},
};
use axum::http::HeaderValue;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::trace::TraceLayer;

pub fn build_router(engine: OrchestratorEngine) -> Router {
    let origins = &engine.config.server.cors_origins;
    let allow_origin = if origins.iter().any(|o| o.trim() == "*") {
        AllowOrigin::any()
    } else {
        let parsed: Vec<HeaderValue> = origins
            .iter()
            .filter_map(|o| HeaderValue::from_str(o.trim()).ok())
            .collect();
        AllowOrigin::list(parsed)
    };
    let cors = CorsLayer::new()
        .allow_origin(allow_origin)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .route("/health", get(routes::health))
        .route("/api/v1/stats", get(routes::system_stats))
        .route("/api/v1/providers", get(routes::list_providers))
        .route("/api/v1/routes", get(routes::list_routes))
        .route(
            "/api/v1/missions",
            get(routes::list_missions).post(routes::create_mission),
        )
        .route("/api/v1/missions/{id}", get(routes::get_mission))
        .route("/api/v1/missions/{id}/cancel", post(routes::cancel_mission))
        .route("/api/v1/missions/{id}/replay", post(routes::replay_mission))
        .route(
            "/api/v1/missions/{id}/tasks",
            get(routes::list_mission_tasks),
        )
        .route("/api/v1/missions/{id}/runs", get(routes::list_mission_runs))
        .route(
            "/api/v1/missions/{id}/events",
            get(routes::list_mission_events),
        )
        .route(
            "/api/v1/missions/{id}/stream",
            get(stream::mission_sse),
        )
        .route("/api/v1/missions/{id}/ws", get(stream::mission_ws))
        .route("/api/v1/ws", get(stream::global_ws))
        .route(
            "/api/v1/missions/{id}/blackboard",
            get(routes::list_blackboard),
        )
        .route(
            "/api/v1/missions/{id}/blackboard/{key}",
            put(routes::set_blackboard),
        )
        .route(
            "/api/v1/missions/{id}/messages",
            get(routes::list_messages).post(routes::post_message),
        )
        // Swarm Message Boards & Replit-style Communication Graph
        .route("/api/v1/graph", get(routes::global_graph))
        .route(
            "/api/v1/boards",
            get(routes::list_boards).post(routes::create_board),
        )
        .route("/api/v1/boards/{id}", get(routes::get_board))
        .route(
            "/api/v1/boards/{id}/agents",
            post(routes::enlist_board_agent),
        )
        .route(
            "/api/v1/boards/{id}/agents/{handle}/stop",
            post(routes::stop_board_agent),
        )
        .route(
            "/api/v1/boards/{id}/messages",
            get(routes::list_board_messages).post(routes::post_board_message),
        )
        .route("/api/v1/boards/{id}/pause", post(routes::pause_board))
        .route("/api/v1/boards/{id}/resume", post(routes::resume_board))
        .route("/api/v1/boards/{id}/stop", post(routes::stop_board))
        .route("/api/v1/boards/{id}/graph", get(routes::board_graph))
        .route("/api/v1/boards/{id}/stream", get(stream::board_sse))
        .route("/api/v1/boards/{id}/ws", get(stream::board_ws))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(engine)
}
