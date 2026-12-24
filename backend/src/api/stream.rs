use crate::error::Result;
use crate::models::SwarmEvent;
use crate::orchestrator::OrchestratorEngine;
use axum::{
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::stream::{self, Stream, StreamExt};
use serde::Deserialize;
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    /// Replay persisted mission events before streaming live updates (default: true).
    #[serde(default = "default_true")]
    pub replay: bool,
}

fn default_true() -> bool {
    true
}

/// SSE real-time stream for a single mission (`/api/v1/missions/{id}/stream`).
pub async fn mission_sse(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = std::result::Result<Event, Infallible>>>> {
    let _ = engine.store.get_mission(&id)?;
    // Subscribe BEFORE fetching history so no events are missed across the boundary.
    let rx = engine.events.subscribe();
    let history = if q.replay {
        engine.store.list_events(&id, 500).unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut seen: HashSet<String> = history.iter().map(|e| e.id.clone()).collect();

    let history_stream = stream::iter(history.into_iter().map(event_to_sse));

    let mission_id = id.clone();
    let live_stream = BroadcastStream::new(rx).filter_map(move |item| {
        let out = match item {
            Ok(ev) if ev.mission_id == mission_id => {
                if seen.insert(ev.id.clone()) {
                    Some(event_to_sse(ev))
                } else {
                    None
                }
            }
            _ => None,
        };
        futures::future::ready(out)
    });

    let combined = history_stream.chain(live_stream);

    Ok(Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("heartbeat"),
    ))
}

fn event_to_sse(ev: SwarmEvent) -> std::result::Result<Event, Infallible> {
    let kind = serde_json::to_string(&ev.kind)
        .unwrap_or_else(|_| "\"event\"".to_string())
        .trim_matches('"')
        .to_string();
    let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
    Ok(Event::default().id(ev.id).event(kind).data(payload))
}

/// WebSocket firehose across ALL missions (`/api/v1/ws`).
pub async fn global_ws(
    ws: WebSocketUpgrade,
    State(engine): State<OrchestratorEngine>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, engine, None, false))
}

/// Mission-scoped WebSocket (`/api/v1/missions/{id}/ws`).
pub async fn mission_ws(
    ws: WebSocketUpgrade,
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<StreamQuery>,
) -> Result<impl IntoResponse> {
    let _ = engine.store.get_mission(&id)?;
    Ok(ws.on_upgrade(move |socket| handle_ws(socket, engine, Some(id), q.replay)))
}

/// Board-scoped SSE stream (`/api/v1/boards/{id}/stream`).
pub async fn board_sse(
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = std::result::Result<Event, Infallible>>>> {
    let _ = engine.store.get_board(&id)?;
    let rx = engine.events.subscribe();
    let history = if q.replay {
        engine.store.list_events(&id, 500).unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut seen: HashSet<String> = history.iter().map(|e| e.id.clone()).collect();
    let history_stream = stream::iter(history.into_iter().map(event_to_sse));

    let board_id = id.clone();
    let live_stream = BroadcastStream::new(rx).filter_map(move |item| {
        let out = match item {
            Ok(ev) if ev.mission_id == board_id => {
                if seen.insert(ev.id.clone()) {
                    Some(event_to_sse(ev))
                } else {
                    None
                }
            }
            _ => None,
        };
        futures::future::ready(out)
    });

    Ok(Sse::new(history_stream.chain(live_stream)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("heartbeat"),
    ))
}

/// Board-scoped WebSocket (`/api/v1/boards/{id}/ws`).
pub async fn board_ws(
    ws: WebSocketUpgrade,
    State(engine): State<OrchestratorEngine>,
    Path(id): Path<String>,
    Query(q): Query<StreamQuery>,
) -> Result<impl IntoResponse> {
    let _ = engine.store.get_board(&id)?;
    Ok(ws.on_upgrade(move |socket| handle_ws(socket, engine, Some(id), q.replay)))
}

async fn handle_ws(
    mut socket: WebSocket,
    engine: OrchestratorEngine,
    mission_filter: Option<String>,
    replay: bool,
) {
    let mut rx = engine.events.subscribe();
    let mut seen = HashSet::new();

    if replay
        && let Some(mid) = &mission_filter
            && let Ok(history) = engine.store.list_events(mid, 500) {
                for ev in history {
                    seen.insert(ev.id.clone());
                    if let Ok(text) = serde_json::to_string(&ev)
                        && socket.send(Message::Text(text.into())).await.is_err() {
                            return;
                        }
                }
            }

    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if let Some(mid) = &mission_filter
                            && &ev.mission_id != mid {
                                continue;
                            }
                        if !seen.insert(ev.id.clone()) {
                            continue;
                        }
                        if let Ok(text) = serde_json::to_string(&ev)
                            && socket.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(p))) => {
                        let _ = socket.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}
