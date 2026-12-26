use crate::config::LegatusConfig;
use crate::error::{LegatusError, Result};
use crate::events::EventBus;
use crate::models::{
    BoardAgent, BoardAgentState, BoardDetail, BoardMessage, BoardStatus, CreateBoardRequest,
    EnlistAgentRequest, PostBoardMessageRequest, SwarmBoard, SwarmEvent, SwarmEventKind,
    SwarmGraph, UsageStats,
};
use crate::orchestrator::dag::make_stream_sink;
use crate::providers::{BackendRequest, StreamSignal, StreamSink};
use crate::router::ModelRouter;
use crate::store::Store;
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

struct AgentSlot {
    running: bool,
    pending_hop: Option<u32>,
    cancel: CancellationToken,
}

struct BoardRuntime {
    semaphore: Arc<Semaphore>,
    board_cancel: CancellationToken,
}

/// Reactive **Agent Swarm x Message Board** Actor Engine.
///
/// Persistent agents backed by `codex-cli`, `claude-cli`, `agy-cli`, `muse-cli`, `hermes-cli`,
/// `grok-cli`, `opencode-cli`, or mock providers sit asleep (`waiting`) on shared message boards
/// until `@mentioned` by a human or another agent. Each agent keeps its own CLI session/thread ID,
/// reads only unread delta messages, posts replies back to the board, and wakes downstream
/// `@mentioned` peers with loop-depth safety guards.
#[derive(Clone)]
pub struct BoardEngine {
    config: Arc<LegatusConfig>,
    store: Store,
    events: EventBus,
    router: ModelRouter,
    runtimes: Arc<Mutex<HashMap<String, BoardRuntime>>>,
    slots: Arc<Mutex<HashMap<(String, String), AgentSlot>>>,
    idle_notify: Arc<Notify>,
}

impl BoardEngine {
    pub fn new(
        config: Arc<LegatusConfig>,
        store: Store,
        events: EventBus,
        router: ModelRouter,
    ) -> Self {
        Self {
            config,
            store,
            events,
            router,
            runtimes: Arc::new(Mutex::new(HashMap::new())),
            slots: Arc::new(Mutex::new(HashMap::new())),
            idle_notify: Arc::new(Notify::new()),
        }
    }

    fn ensure_board_runtime(&self, board: &SwarmBoard) -> (Arc<Semaphore>, CancellationToken) {
        let mut map = self.runtimes.lock();
        let entry = map.entry(board.id.clone()).or_insert_with(|| BoardRuntime {
            semaphore: Arc::new(Semaphore::new(board.max_concurrency.max(1))),
            board_cancel: CancellationToken::new(),
        });
        (entry.semaphore.clone(), entry.board_cancel.clone())
    }

    pub fn create_board(&self, req: CreateBoardRequest) -> Result<BoardDetail> {
        if req.name.trim().is_empty() {
            return Err(LegatusError::Validation("board `name` cannot be empty".into()));
        }

        let now = Utc::now();
        let board = SwarmBoard {
            id: Uuid::new_v4().to_string(),
            name: req.name.trim().to_string(),
            department: if req.department.trim().is_empty() {
                "EPD".to_string()
            } else {
                req.department.trim().to_string()
            },
            goal: req.goal.trim().to_string(),
            working_dir: req.working_dir.clone(),
            status: BoardStatus::Active,
            max_concurrency: req
                .max_concurrency
                .unwrap_or(self.config.orchestrator.default_mission_concurrency)
                .clamp(1, self.config.orchestrator.max_global_concurrency.max(1)),
            max_messages: req.max_messages.unwrap_or(500).max(1),
            max_hops: req.max_hops.unwrap_or(8).clamp(1, 64),
            message_count: 0,
            usage: UsageStats::default(),
            created_at: now,
            updated_at: now,
        };

        // Validate and prepare all initial agents in memory so board + agents + events commit
        // in ONE SQLite transaction instead of 1 + 2N separate commits.
        let mut seen_handles = HashSet::with_capacity(req.agents.len());
        let mut enlisted = Vec::with_capacity(req.agents.len());
        let mut initial_briefs: Vec<(String, String)> = Vec::new();
        let mut batch_events = Vec::with_capacity(1 + req.agents.len());

        batch_events.push(
            SwarmEvent::new(
                &board.id,
                SwarmEventKind::BoardCreated,
                format!(
                    "Created swarm message board '{}' [{}] (max_hops={}, max_messages={})",
                    board.name, board.department, board.max_hops, board.max_messages
                ),
            )
            .with_data(json!({
                "board_id": board.id,
                "name": board.name,
                "department": board.department,
                "goal": board.goal,
            })),
        );

        for mut agent_req in req.agents {
            let brief = agent_req.initial_brief.take();
            let handle = normalize_handle(&agent_req.handle)?;
            if !seen_handles.insert(handle.clone()) {
                return Err(LegatusError::Validation(format!(
                    "agent '@{handle}' is already enlisted on board '{}'",
                    board.name
                )));
            }
            let agent = BoardAgent {
                id: Uuid::new_v4().to_string(),
                board_id: board.id.clone(),
                handle: handle.clone(),
                role: if agent_req.role.trim().is_empty() {
                    "legionnaire".to_string()
                } else {
                    agent_req.role.trim().to_string()
                },
                department: agent_req
                    .department
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or_else(|| board.department.clone()),
                route: if agent_req.route.trim().is_empty() {
                    "cli-legion".to_string()
                } else {
                    agent_req.route.trim().to_string()
                },
                model_override: agent_req.model_override,
                system_prompt: agent_req.system_prompt,
                working_dir: agent_req.working_dir.or_else(|| board.working_dir.clone()),
                use_worktree: agent_req.use_worktree,
                state: BoardAgentState::Waiting,
                session_id: None,
                last_provider: None,
                last_model: None,
                last_seen_seq: 0,
                messages_sent: 0,
                messages_received: 0,
                usage: UsageStats::default(),
                created_at: now,
                last_active_at: None,
            };
            batch_events.push(
                SwarmEvent::new(
                    &board.id,
                    SwarmEventKind::BoardAgentEnlisted,
                    format!(
                        "Enlisted @{} ({}) on board '{}' via route '{}'",
                        agent.handle, agent.role, board.name, agent.route
                    ),
                )
                .with_agent(&agent.handle)
                .with_data(json!({
                    "board_id": board.id,
                    "handle": agent.handle,
                    "role": agent.role,
                    "route": agent.route,
                    "department": agent.department,
                })),
            );
            if let Some(b) = brief
                && !b.trim().is_empty()
            {
                initial_briefs.push((handle, b));
            }
            enlisted.push(agent);
        }

        self.store.create_board_batch(&board, &enlisted, &batch_events)?;
        self.ensure_board_runtime(&board);
        for ev in batch_events {
            self.events.emit_live_only(ev);
        }

        let has_initial_posts = !initial_briefs.is_empty()
            || req
                .initial_message
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty());

        for (handle, brief) in initial_briefs {
            let _ = self.post_message(
                &board.id,
                PostBoardMessageRequest {
                    sender: "coordinator".to_string(),
                    sender_kind: "system".to_string(),
                    content: format!("@{handle} {brief}"),
                },
            );
        }

        if let Some(msg) = req.initial_message
            && !msg.trim().is_empty()
        {
            let _ = self.post_message(
                &board.id,
                PostBoardMessageRequest {
                    sender: "human".to_string(),
                    sender_kind: "human".to_string(),
                    content: msg,
                },
            );
        }

        if has_initial_posts {
            self.store.get_board_detail(&board.id)
        } else {
            Ok(BoardDetail {
                board,
                agents: enlisted,
                messages: Vec::new(),
            })
        }
    }

    pub fn enlist_agent(&self, board_id: &str, req: EnlistAgentRequest) -> Result<BoardAgent> {
        self.enlist_agent_internal(board_id, req, 0, false)
    }

    fn enlist_agent_internal(
        &self,
        board_id: &str,
        req: EnlistAgentRequest,
        brief_hop_depth: u32,
        dynamic: bool,
    ) -> Result<BoardAgent> {
        const MAX_DYNAMIC_BOARD_AGENTS: usize = 32;
        let (board, legacy_budget) = self.store.get_board_with_legacy_budget(board_id)?;
        if req.initial_brief.as_deref().is_some_and(|b| !b.trim().is_empty())
            && let Some(limit) = legacy_budget
        {
            return Err(LegatusError::Validation(format!(
                "board '{}' has a saved ${limit:.2} spending limit, which is no longer supported; start a new campaign to continue without a spending limit",
                board.name
            )));
        }
        let handle = normalize_handle(&req.handle)?;
        let existing = self.store.list_board_agents(board_id)?;
        if existing.iter().any(|a| a.handle == handle) {
            return Err(LegatusError::Validation(format!(
                "agent '@{handle}' is already enlisted on board '{}'",
                board.name
            )));
        }
        if dynamic {
            if existing.len() >= MAX_DYNAMIC_BOARD_AGENTS {
                return Err(LegatusError::Validation(format!(
                    "board '{}' reached maximum agent limit ({MAX_DYNAMIC_BOARD_AGENTS})",
                    board.name
                )));
            }
            if brief_hop_depth > board.max_hops {
                return Err(LegatusError::Validation(format!(
                    "dynamic enlist exceeded max_hops ({})",
                    board.max_hops
                )));
            }
        }
        let inherit_worktree = existing.iter().any(|a| a.use_worktree == Some(true));
        let use_worktree = if dynamic && inherit_worktree {
            Some(true)
        } else {
            req.use_worktree
        };
        let now = Utc::now();

        let agent = BoardAgent {
            id: Uuid::new_v4().to_string(),
            board_id: board.id.clone(),
            handle: handle.clone(),
            role: if req.role.trim().is_empty() {
                "legionnaire".to_string()
            } else {
                req.role.trim().to_string()
            },
            department: req
                .department
                .filter(|d| !d.trim().is_empty())
                .unwrap_or_else(|| board.department.clone()),
            route: if req.route.trim().is_empty() {
                "cli-legion".to_string()
            } else {
                req.route.trim().to_string()
            },
            model_override: req.model_override,
            system_prompt: req.system_prompt,
            working_dir: req.working_dir.or_else(|| board.working_dir.clone()),
            use_worktree,
            state: BoardAgentState::Waiting,
            session_id: None,
            last_provider: None,
            last_model: None,
            last_seen_seq: 0,
            messages_sent: 0,
            messages_received: 0,
            usage: UsageStats::default(),
            created_at: now,
            last_active_at: None,
        };

        self.store.upsert_board_agent(&agent)?;

        self.events.emit(
            SwarmEvent::new(
                &board.id,
                SwarmEventKind::BoardAgentEnlisted,
                format!(
                    "Enlisted @{} ({}) on board '{}' via route '{}'",
                    agent.handle, agent.role, board.name, agent.route
                ),
            )
            .with_agent(&agent.handle)
            .with_data(json!({
                "board_id": board.id,
                "handle": agent.handle,
                "role": agent.role,
                "route": agent.route,
                "department": agent.department,
            })),
        );

        if let Some(brief) = req.initial_brief
            && !brief.trim().is_empty()
        {
            let _ = self.post_message_internal(
                &board.id,
                "coordinator".to_string(),
                "system".to_string(),
                format!("@{handle} {brief}"),
                brief_hop_depth,
                None,
                None,
                0,
                UsageStats::default(),
            );
        }

        Ok(agent)
    }

    pub fn post_message(
        &self,
        board_id: &str,
        req: PostBoardMessageRequest,
    ) -> Result<BoardMessage> {
        self.post_message_internal(
            board_id,
            req.sender,
            req.sender_kind,
            req.content,
            0,
            None,
            None,
            0,
            UsageStats::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn post_message_internal(
        &self,
        board_id: &str,
        sender: String,
        sender_kind: String,
        content: String,
        hop_depth: u32,
        provider: Option<String>,
        model: Option<String>,
        duration_ms: u64,
        usage: UsageStats,
    ) -> Result<BoardMessage> {
        if content.trim().is_empty() {
            return Err(LegatusError::Validation("message `content` cannot be empty".into()));
        }

        let sender_norm = sender.trim().trim_start_matches('@').to_lowercase();
        let mentions = extract_mentions(&content, &sender_norm);
        let check_legacy = sender_kind != "agent";

        let msg = BoardMessage {
            id: Uuid::new_v4().to_string(),
            board_id: board_id.to_string(),
            seq: 0,
            sender: sender_norm,
            sender_kind,
            mentions,
            content,
            hop_depth,
            provider,
            model,
            duration_ms,
            usage,
            created_at: Utc::now(),
        };

        let (saved, board, wake_handles, ev) =
            self.store.post_board_message_tx(msg, check_legacy)?;
        self.events.emit_live_only(ev);
        for handle in &wake_handles {
            self.schedule_wakeup(&board, handle, hop_depth + 1);
        }

        Ok(saved)
    }

    fn schedule_wakeup(&self, board: &SwarmBoard, handle: &str, next_hop: u32) {
        let key = (board.id.clone(), handle.to_string());
        let (should_spawn, agent_cancel) = {
            let mut slots = self.slots.lock();
            if let Some(slot) = slots.get_mut(&key) {
                if slot.running {
                    // Already working: queue wakeup so it processes newly arrived unread messages right after.
                    slot.pending_hop = Some(match slot.pending_hop {
                        Some(existing) => existing.min(next_hop),
                        None => next_hop,
                    });
                    return;
                }
                slot.running = true;
                slot.pending_hop = None;
                slot.cancel = CancellationToken::new();
                (true, slot.cancel.clone())
            } else {
                let cancel = CancellationToken::new();
                slots.insert(
                    key.clone(),
                    AgentSlot {
                        running: true,
                        pending_hop: None,
                        cancel: cancel.clone(),
                    },
                );
                (true, cancel)
            }
        };

        if !should_spawn {
            return;
        }

        let engine = self.clone();
        let board_id = board.id.clone();
        let handle = handle.to_string();
        let (sem, board_cancel) = self.ensure_board_runtime(board);

        tokio::spawn(async move {
            // Ensures a panic inside the worker never leaves `slot.running = true` forever.
            struct SlotGuard {
                engine: BoardEngine,
                board_id: String,
                handle: String,
                armed: bool,
            }
            impl Drop for SlotGuard {
                fn drop(&mut self) {
                    if self.armed {
                        self.engine.finish_slot(&self.board_id, &self.handle, true);
                    }
                }
            }

            let mut guard = SlotGuard {
                engine: engine.clone(),
                board_id: board_id.clone(),
                handle: handle.clone(),
                armed: true,
            };

            let mut current_hop = next_hop;
            let mut agent_cancel = agent_cancel;
            loop {
                if board_cancel.is_cancelled() {
                    break;
                }
                if agent_cancel.is_cancelled() {
                    if let Ok(a) = engine.store.get_board_agent(&board_id, &handle)
                        && !matches!(a.state, BoardAgentState::Paused | BoardAgentState::Stopped)
                        && let Some(next) = engine.rest(&board_id, &handle)
                    {
                        (current_hop, agent_cancel) = next;
                        continue;
                    }
                    break;
                }

                // Load board, agent, and unread messages under ONE lock.
                let Ok((b, agent, unread, max_seq)) =
                    engine.store.load_board_turn_unread(&board_id, &handle)
                else {
                    break;
                };
                if b.status != BoardStatus::Active
                    || b.message_count >= b.max_messages
                    || matches!(agent.state, BoardAgentState::Paused | BoardAgentState::Stopped)
                {
                    break;
                }
                if unread.is_empty() {
                    if max_seq > agent.last_seen_seq {
                        let _ = engine.store.advance_board_agent_seq(&board_id, &handle, max_seq);
                    }
                    match engine.rest(&board_id, &handle) {
                        Some(next) => (current_hop, agent_cancel) = next,
                        None => {
                            guard.armed = false;
                            return;
                        }
                    }
                    continue;
                }

                // Acquire board concurrency slot.
                let turn_cancel = CancellationToken::new();
                let bc = board_cancel.clone();
                let ac = agent_cancel.clone();
                let tc = turn_cancel.clone();
                let elsewhere = engine.clone().dismissed_elsewhere(board_id.clone(), handle.clone());
                let cancel_bridge = tokio::spawn(async move {
                    tokio::select! {
                        _ = bc.cancelled() => tc.cancel(),
                        _ = ac.cancelled() => tc.cancel(),
                        _ = elsewhere => tc.cancel(),
                        _ = tc.cancelled() => {}
                    }
                });

                let permit = tokio::select! {
                    _ = turn_cancel.cancelled() => {
                        cancel_bridge.abort();
                        if !board_cancel.is_cancelled()
                            && let Ok(a) = engine.store.get_board_agent(&board_id, &handle)
                            && !matches!(a.state, BoardAgentState::Paused | BoardAgentState::Stopped)
                            && let Some(next) = engine.rest(&board_id, &handle)
                        {
                            (current_hop, agent_cancel) = next;
                            continue;
                        }
                        break;
                    }
                    p = sem.clone().acquire_owned() => match p {
                        Ok(p) => p,
                        Err(_) => {
                            cancel_bridge.abort();
                            break;
                        }
                    }
                };

                // Transition agent Waiting -> Working and load roster under ONE lock.
                let roster = engine
                    .store
                    .begin_board_agent_turn(&board_id, &handle)
                    .unwrap_or_default();
                engine.events.emit(
                    SwarmEvent::new(
                        &board_id,
                        SwarmEventKind::BoardAgentStateChanged,
                        format!("@{} woke up (hop #{}, {} unread messages)", handle, current_hop, unread.len()),
                    )
                    .with_agent(&handle)
                    .with_data(json!({
                        "board_id": board_id,
                        "handle": handle,
                        "state": "working",
                        "hop_depth": current_hop,
                        "unread_count": unread.len(),
                    })),
                );
                let (sys_prompt, user_prompt) = build_board_turn_prompts(&b, &agent, &roster, &unread);
                let fresh_prompt = agent
                    .session_id
                    .is_some()
                    .then(|| engine.prompt_with_history(&board_id, &agent, &user_prompt));

                // Remember the session as soon as it exists, so a turn that is broken off
                // can still be carried on later.
                let session: Arc<Mutex<Option<(String, String)>>> = Arc::default();
                let seen = session.clone();
                let events = make_stream_sink(
                    engine.events.clone(),
                    board_id.clone(),
                    Some(agent.id.clone()),
                    handle.clone(),
                );
                let sink: StreamSink = Arc::new(move |signal| {
                    if let StreamSignal::SessionStarted { id, provider } = &signal {
                        *seen.lock() = Some((provider.clone(), id.clone()));
                    }
                    events(signal);
                });

                let req = BackendRequest {
                    agent_name: handle.clone(),
                    phase: "board_turn".to_string(),
                    system_prompt: Some(sys_prompt),
                    prompt: user_prompt,
                    model_override: agent.model_override.clone(),
                    working_dir: agent.working_dir.clone().or_else(|| b.working_dir.clone()),
                    use_worktree: agent.use_worktree,
                    in_worktree: false,
                    resume_session_id: agent.session_id.clone(),
                    resume_provider: agent.last_provider.clone(),
                    fresh_prompt,
                    json_schema: None,
                    max_tokens: None,
                    temperature: None,
                    stream_sink: Some(sink),
                    cancel: turn_cancel.clone(),
                };

                let timeout_secs = engine.config.orchestrator.default_task_timeout_secs;
                let res = engine
                    .router
                    .execute(
                        &board_id,
                        Some(&agent.id),
                        &agent.route,
                        req,
                        timeout_secs,
                    )
                    .await;

                drop(permit);
                turn_cancel.cancel();
                cancel_bridge.abort();

                match res {
                    Ok(resp) => {
                        let enlist_reqs = if current_hop < b.max_hops
                            && resp.content.contains("[[ENLIST ")
                        {
                            extract_enlist_directives(&resp.content)
                        } else {
                            Vec::new()
                        };

                        if !enlist_reqs.is_empty() {
                            let _ = engine.store.record_board_agent_turn(
                                &board_id,
                                &handle,
                                resp.session_id.as_deref(),
                                &resp.provider,
                                &resp.model,
                                max_seq,
                                &resp.usage,
                            );
                            for enlist_req in enlist_reqs {
                                if let Err(e) = engine.enlist_agent_internal(
                                    &board_id,
                                    enlist_req,
                                    current_hop + 1,
                                    true,
                                ) {
                                    warn!("dynamic board enlist ignored: {e}");
                                }
                            }
                            if !resp.content.trim().is_empty()
                                && let Err(e) = engine.post_message_internal(
                                    &board_id,
                                    handle.clone(),
                                    "agent".to_string(),
                                    resp.content,
                                    current_hop,
                                    Some(resp.provider),
                                    Some(resp.model),
                                    resp.duration_ms,
                                    resp.usage,
                                )
                            {
                                warn!("failed posting board reply from @{handle}: {e}");
                            }
                        } else {
                            // Fast common path: record turn stats AND post reply + wakeups +
                            // events in ONE SQLite transaction.
                            let reply = if !resp.content.trim().is_empty() {
                                let mentions = extract_mentions(&resp.content, &handle);
                                Some(BoardMessage {
                                    id: Uuid::new_v4().to_string(),
                                    board_id: board_id.clone(),
                                    seq: 0,
                                    sender: handle.clone(),
                                    sender_kind: "agent".to_string(),
                                    mentions,
                                    content: resp.content,
                                    hop_depth: current_hop,
                                    provider: Some(resp.provider.clone()),
                                    model: Some(resp.model.clone()),
                                    duration_ms: resp.duration_ms,
                                    usage: resp.usage.clone(),
                                    created_at: Utc::now(),
                                })
                            } else {
                                None
                            };
                            match engine.store.record_board_turn_and_post_tx(
                                &board_id,
                                &handle,
                                resp.session_id.as_deref(),
                                &resp.provider,
                                &resp.model,
                                max_seq,
                                &resp.usage,
                                reply,
                            ) {
                                Ok(Some((_saved, board, wake_handles, ev))) => {
                                    engine.events.emit_live_only(ev);
                                    for wake in &wake_handles {
                                        engine.schedule_wakeup(&board, wake, current_hop + 1);
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => warn!("failed posting board reply from @{handle}: {e}"),
                            }
                        }
                    }
                    Err(LegatusError::Cancelled(_)) => {
                        // It was told to stop, so these messages are not work left to do.
                        let session = session.lock().take();
                        let _ = engine.store.end_board_agent_turn_early(
                            &board_id,
                            &handle,
                            max_seq,
                            session.as_ref().map(|(provider, id)| (provider.as_str(), id.as_str())),
                        );
                    }
                    Err(err) => {
                        warn!("board agent @{handle} failed: {err}");
                        let _ = engine.post_message_internal(
                            &board_id,
                            "system".to_string(),
                            "system".to_string(),
                            format!("{handle} could not finish: {err}"),
                            b.max_hops, // do not cascade error notices
                            None,
                            None,
                            0,
                            UsageStats::default(),
                        );
                    }
                }

                // Check if new mentions arrived while we were working.
                match engine.rest(&board_id, &handle) {
                    Some(next) => (current_hop, agent_cancel) = next,
                    None => {
                        guard.armed = false;
                        return;
                    }
                }
            }

            // Whoever cannot go on has nothing left to wait for either.
            guard.armed = false;
            engine.finish_slot(&board_id, &handle, true);
        });
    }

    /// Let an agent sleep again, unless it was mentioned in the meantime: then this returns
    /// how it goes on. All of it happens under one lock, so a new wake-up either finds the
    /// agent asleep or is seen here. It never falls in between.
    fn rest(&self, board_id: &str, handle: &str) -> Option<(u32, CancellationToken)> {
        self.finish_slot(board_id, handle, false)
    }

    /// Atomically transition the agent slot: either hand off a queued `pending_hop` (unless
    /// `drop_pending` is true) or mark `running = false`, then update SQLite state outside
    /// the `slots` lock.
    fn finish_slot(
        &self,
        board_id: &str,
        handle: &str,
        drop_pending: bool,
    ) -> Option<(u32, CancellationToken)> {
        {
            let mut slots = self.slots.lock();
            if let Some(slot) = slots.get_mut(&(board_id.to_string(), handle.to_string())) {
                if drop_pending {
                    slot.pending_hop = None;
                } else if let Some(hop) = slot.pending_hop.take() {
                    if slot.cancel.is_cancelled() {
                        slot.cancel = CancellationToken::new();
                    }
                    return Some((hop, slot.cancel.clone()));
                }
                slot.running = false;
            }
        }
        match self.store.finish_board_agent_work(board_id, handle) {
            Ok(Some(state)) => {
                self.events.emit(
                    SwarmEvent::new(
                        board_id,
                        SwarmEventKind::BoardAgentStateChanged,
                        format!("@{handle} is {}", state.as_str()),
                    )
                    .with_agent(handle)
                    .with_data(json!({ "board_id": board_id, "handle": handle, "state": state.as_str() })),
                );
            }
            Ok(None) => {}
            Err(e) => warn!("could not record that @{handle} is done: {e}"),
        }
        self.idle_notify.notify_waiters();
        None
    }

    /// Resolves when an agent is sent away by another process, such as `legatus board stop`
    /// in a second terminal.
    async fn dismissed_elsewhere(self, board_id: String, handle: String) {
        loop {
            tokio::time::sleep(crate::orchestrator::LOOK_AROUND).await;
            if self.store.is_dismissed(&board_id, &handle).unwrap_or(false) {
                self.events.emit(SwarmEvent::new(
                    &board_id,
                    SwarmEventKind::BoardStatusChanged,
                    format!("@{handle} was sent away from another terminal"),
                ));
                return;
            }
        }
    }

    /// An agent that has to start a new session has forgotten the board, so remind it.
    fn prompt_with_history(&self, board_id: &str, agent: &BoardAgent, prompt: &str) -> String {
        const KEEP: u64 = 24;
        let from = agent.last_seen_seq.saturating_sub(KEEP);
        let earlier = self
            .store
            .list_board_messages(board_id, from, KEEP as usize)
            .unwrap_or_default();
        let mut text = String::from("## Earlier On This Board\n\n");
        for m in earlier.iter().filter(|m| m.seq <= agent.last_seen_seq) {
            text.push_str(&format!(
                "[#{} | @{}]\n{}\n\n",
                m.seq,
                m.sender,
                truncate_str(&m.content, 1_500)
            ));
        }
        text.push_str(prompt);
        text
    }

    pub fn pause_board(&self, board_id: &str) -> Result<SwarmBoard> {
        let _ = self.store.get_board(board_id)?;
        self.store.update_board_status(board_id, BoardStatus::Paused)?;
        self.events.emit(SwarmEvent::new(
            board_id,
            SwarmEventKind::BoardStatusChanged,
            "Board paused — agents will not wake on new @mentions until resumed",
        ));
        self.store.get_board(board_id)
    }

    /// Open a paused or stopped board again. Agents that were sent away with the whole
    /// board come back; one that was stopped on its own stays stopped.
    pub fn resume_board(&self, board_id: &str) -> Result<SwarmBoard> {
        let was = self.store.get_board(board_id)?.status;
        self.store.update_board_status(board_id, BoardStatus::Active)?;
        if was == BoardStatus::Stopped {
            for agent in self.store.list_board_agents(board_id)? {
                if agent.state == BoardAgentState::Stopped {
                    self.set_agent_state(board_id, &agent.handle, BoardAgentState::Waiting)?;
                }
            }
        }
        let board = self.store.get_board(board_id)?;
        self.ensure_board_runtime(&board);
        self.events.emit(SwarmEvent::new(
            board_id,
            SwarmEventKind::BoardStatusChanged,
            "Board resumed — agents are listening for @mentions",
        ));
        Ok(board)
    }

    pub fn stop_board(&self, board_id: &str) -> Result<SwarmBoard> {
        if let Some(rt) = self.runtimes.lock().remove(board_id) {
            rt.board_cancel.cancel();
        }
        {
            let mut slots = self.slots.lock();
            for ((bid, _), slot) in slots.iter_mut() {
                if bid == board_id {
                    slot.pending_hop = None;
                    slot.cancel.cancel();
                }
            }
            slots.retain(|(bid, _), slot| bid != board_id || slot.running);
        }
        let ev = SwarmEvent::new(
            board_id,
            SwarmEventKind::BoardStatusChanged,
            "Board stopped and all running CLI agents terminated",
        );
        let board = self.store.stop_board_tx(board_id, Some(&ev))?;
        self.events.emit_live_only(ev);
        self.idle_notify.notify_waiters();
        Ok(board)
    }

    fn set_agent_state(&self, board_id: &str, handle: &str, state: BoardAgentState) -> Result<()> {
        self.store.update_board_agent_state(board_id, handle, state)?;
        self.events.emit(
            SwarmEvent::new(
                board_id,
                SwarmEventKind::BoardAgentStateChanged,
                format!("@{handle} is {}", state.as_str()),
            )
            .with_agent(handle)
            .with_data(json!({ "board_id": board_id, "handle": handle, "state": state.as_str() })),
        );
        Ok(())
    }

    /// Break off what is being worked on right now. The agents stay on the board and wake
    /// again when they are next mentioned. `handle` limits it to one agent.
    pub fn interrupt(&self, board_id: &str, handle: Option<&str>) -> usize {
        let mut slots = self.slots.lock();
        let mut stopped = 0;
        for ((board, agent), slot) in slots.iter_mut() {
            if board == board_id && slot.running && handle.is_none_or(|h| h == agent) {
                slot.pending_hop = None;
                slot.cancel.cancel();
                stopped += 1;
            }
        }
        stopped
    }

    /// Break off the work on every board.
    pub fn interrupt_all(&self) {
        for slot in self.slots.lock().values_mut().filter(|slot| slot.running) {
            slot.pending_hop = None;
            slot.cancel.cancel();
        }
    }

    /// Agents working at this moment, on any board.
    pub fn working_agents(&self) -> usize {
        self.slots.lock().values().filter(|slot| slot.running).count()
    }

    pub fn stop_agent(&self, board_id: &str, handle: &str) -> Result<BoardAgent> {
        let norm = normalize_handle(handle)?;
        let _ = self.store.get_board_agent(board_id, &norm)?;
        if let Some(slot) = self.slots.lock().get(&(board_id.to_string(), norm.clone())) {
            slot.cancel.cancel();
        }
        self.store
            .update_board_agent_state(board_id, &norm, BoardAgentState::Stopped)?;
        self.events.emit(
            SwarmEvent::new(
                board_id,
                SwarmEventKind::BoardAgentStateChanged,
                format!("@{norm} stopped by operator"),
            )
            .with_agent(&norm)
            .with_data(json!({ "handle": norm, "state": "stopped" })),
        );
        self.store.get_board_agent(board_id, &norm)
    }

    pub fn is_board_idle(&self, board_id: &str) -> bool {
        let slots = self.slots.lock();
        !slots
            .iter()
            .any(|((bid, _), slot)| bid == board_id && (slot.running || slot.pending_hop.is_some()))
    }

    /// Wait until every agent on `board_id` returns to `waiting` (or `timeout` elapses).
    pub async fn wait_until_idle(&self, board_id: &str, timeout: Duration) -> Result<BoardDetail> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.idle_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_board_idle(board_id) {
                return self.store.get_board_detail(board_id);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.store.get_board_detail(board_id);
            }
        }
    }

    /// Wait without an artificial polling delay until every agent on `board_id` becomes idle.
    pub async fn wait_idle(&self, board_id: &str) {
        loop {
            let notified = self.idle_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_board_idle(board_id) {
                return;
            }
            notified.await;
        }
    }

    pub fn graph(&self, board_id: Option<&str>) -> Result<SwarmGraph> {
        self.store.build_swarm_graph(board_id)
    }
}

fn build_board_turn_prompts(
    board: &SwarmBoard,
    agent: &BoardAgent,
    roster: &[BoardAgent],
    unread: &[BoardMessage],
) -> (String, String) {
    let roster_lines: Vec<String> = roster
        .iter()
        .map(|a| {
            let marker = if a.handle == agent.handle {
                " (YOU)"
            } else {
                ""
            };
            format!(
                "- @{} [role: {}, route: {}, state: {}]{}",
                a.handle,
                a.role,
                a.route,
                a.state.as_str(),
                marker
            )
        })
        .collect();

    let custom_sys = agent
        .system_prompt
        .as_deref()
        .map(|s| format!("\n\nCustom instructions:\n{s}"))
        .unwrap_or_default();

    let sys = format!(
        "You are `@{}` (role: {}, department: {}) on the LEGATUS Swarm Message Board `{}`.\n\
Board Goal: {}\n\n\
Team Roster on this Board:\n{}\n\n\
Message Board Protocol:\n\
1. Read the unread board messages below and perform your assigned work.\n\
2. Your entire response will be posted publicly onto the shared Message Board.\n\
3. To wake another agent and hand off work or request review, mention them explicitly using `@handle` (or `@all`).\n\
4. Only `@mention` agents who genuinely need to take action next; when your work is done and needs no further action, post your clear conclusion without unnecessary `@mentions` so the swarm settles cleanly.\n\
5. Optional: to enlist a brand-new specialist onto this board, include:\n\
   [[ENLIST handle=\"qa-bot\" route=\"codex-cli\" role=\"QA Engineer\"]]Opening task brief[[/ENLIST]]{custom_sys}",
        agent.handle,
        agent.role,
        agent.department,
        board.name,
        if board.goal.is_empty() {
            "(collaborate to fulfill requests on the board)"
        } else {
            &board.goal
        },
        roster_lines.join("\n"),
    );

    let mut prompt = String::from("## Unread Board Messages\n\n");
    for m in unread {
        prompt.push_str(&format!(
            "[#{} | @{} ({}) | {}]\n{}\n\n",
            m.seq,
            m.sender,
            m.sender_kind,
            m.created_at.format("%H:%M:%S"),
            m.content
        ));
    }
    prompt.push_str(&format!(
        "Respond as `@{}` to the unread messages above.",
        agent.handle
    ));

    (sys, prompt)
}

/// Normalize and validate a board agent handle (`a-z`, `0-9`, `-`, `_`, max 32 chars).
pub fn normalize_handle(raw: &str) -> Result<String> {
    let cleaned = raw.trim().trim_start_matches('@').to_lowercase();
    if cleaned.is_empty() || cleaned.len() > 32 {
        return Err(LegatusError::Validation(format!(
            "invalid handle '{raw}': must be 1..=32 chars"
        )));
    }
    if matches!(cleaned.as_str(), "all" | "human" | "system" | "coordinator") {
        return Err(LegatusError::Validation(format!(
            "handle '{cleaned}' is reserved"
        )));
    }
    if !cleaned
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(LegatusError::Validation(format!(
            "invalid handle '{raw}': only a-z, 0-9, '-', '_' allowed"
        )));
    }
    Ok(cleaned)
}

/// Extract deduplicated `@mentions` from board message text, ignoring email addresses and self-mentions.
pub fn extract_mentions(text: &str, sender: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'@' {
            // Skip email addresses like user@domain.com
            let prev_is_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'.'
                    || bytes[i - 1] == b'_');
            if !prev_is_ident {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'-'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > start {
                    let handle = text[start..end].to_lowercase();
                    if handle != sender && seen.insert(handle.clone()) {
                        out.push(handle);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out
}

/// Extract optional `[[ENLIST handle="..." route="..." role="..."]]brief[[/ENLIST]]` directives.
pub fn extract_enlist_directives(text: &str) -> Vec<EnlistAgentRequest> {
    let mut out = Vec::new();
    let mut cursor = text;
    while let Some(start) = cursor.find("[[ENLIST ") {
        let after = &cursor[start + "[[ENLIST ".len()..];
        let Some(header_end) = after.find("]]") else {
            break;
        };
        let header = &after[..header_end];
        let body_start = &after[header_end + 2..];
        let Some(close_idx) = body_start.find("[[/ENLIST]]") else {
            break;
        };
        let brief = body_start[..close_idx].trim();
        if let Some(handle) = parse_attr(header, "handle") {
            let route = parse_attr(header, "route").unwrap_or_else(|| "cli-legion".to_string());
            let role = parse_attr(header, "role").unwrap_or_else(|| "specialist".to_string());
            let department = parse_attr(header, "department");
            out.push(EnlistAgentRequest {
                handle,
                role,
                department,
                route,
                model_override: parse_attr(header, "model"),
                system_prompt: None,
                working_dir: None,
                use_worktree: None,
                initial_brief: if brief.is_empty() {
                    None
                } else {
                    Some(brief.to_string())
                },
            });
        }
        cursor = &body_start[close_idx + "[[/ENLIST]]".len()..];
    }
    out
}

fn parse_attr(header: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let mut offset = 0;
    while let Some(rel) = header[offset..].find(&needle) {
        let pos = offset + rel;
        let boundary = pos == 0 || header[..pos].ends_with(|c: char| c.is_ascii_whitespace());
        let value_start = pos + needle.len();
        if boundary {
            let rest = &header[value_start..];
            let end = rest.find('"')?;
            return Some(rest[..end].to_string());
        }
        offset = value_start;
    }
    None
}

pub(crate) fn build_board_message_event(saved: &BoardMessage) -> SwarmEvent {
    SwarmEvent::new(
        &saved.board_id,
        SwarmEventKind::BoardMessagePosted,
        format!(
            "#{} [@{}] {}",
            saved.seq,
            saved.sender,
            truncate_str(&saved.content, 180)
        ),
    )
    .with_agent(&saved.sender)
    .with_data(json!({
        "board_id": saved.board_id,
        "seq": saved.seq,
        "sender": saved.sender,
        "sender_kind": saved.sender_kind,
        "mentions": saved.mentions,
        "hop_depth": saved.hop_depth,
        "provider": saved.provider,
        "model": saved.model,
    }))
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
