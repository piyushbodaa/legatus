use crate::error::{LegatusError, Result};
use crate::models::{
    AgentMessage, AgentRun, BlackboardEntry, BoardAgent, BoardAgentState, BoardDetail,
    BoardMessage, BoardStatus, DepartmentSummary, GraphAgentNode, GraphBoardNode, GraphEdge,
    GraphTotals, Mission, MissionDetail, MissionStatus, SwarmBoard, SwarmEvent, SwarmEventKind,
    SwarmGraph, TaskNode, TaskStatus, Topology, UsageStats,
};
use chrono::{DateTime, NaiveDate, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Increment whenever tables, indexes, or triggers change so existing databases migrate once on open.
const SCHEMA_VERSION: i32 = 5;

/// Flush buffered non-milestone telemetry events once this many accumulate or this much time passes.
const EVENT_BATCH_LIMIT: usize = 64;
const EVENT_FLUSH_INTERVAL: Duration = Duration::from_millis(25);
/// How long to wait after a write that failed.
const EVENT_RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// One completed or failed task's persistence payload for [`Store::record_tasks_finish_batch`].
pub struct TaskFinishBatchItem<'a> {
    pub task: &'a TaskNode,
    pub run: Option<&'a AgentRun>,
    pub usage: Option<&'a UsageStats>,
    pub bb_directives: &'a [(String, Value, String)],
    pub messages: &'a [AgentMessage],
    pub events: &'a [SwarmEvent],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStats {
    pub total_missions: u64,
    pub running_missions: u64,
    pub completed_missions: u64,
    pub failed_missions: u64,
    pub total_tasks: u64,
    pub completed_tasks: u64,
    pub total_agent_runs: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
}

/// One line in the list of everything you have started: a board, or a mission together
/// with the orders that followed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CampaignSummary {
    /// Board id, or the id of the first mission.
    pub id: String,
    /// The most recent mission. Same as `id` for a board.
    pub latest: String,
    pub is_board: bool,
    pub title: String,
    pub topology: Option<Topology>,
    /// Status of the board, or of the most recent mission.
    pub status: String,
    pub working_dir: Option<String>,
    pub agents: usize,
    pub working: usize,
    pub orders: usize,
    pub messages: u64,
    pub tokens: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Snapshot of a mission together with its tasks and events loaded atomically under one lock.
pub type MissionSnapshot = (Mission, Vec<TaskNode>, Vec<SwarmEvent>);

/// Result of posting a board message transactionally: saved message, board snapshot,
/// handles to wake, and the already-persisted `BoardMessagePosted` event.
pub type PostedBoardMessage = (BoardMessage, SwarmBoard, Vec<String>, SwarmEvent);

// Keep this expression identical in the indexes and their queries. Like campaign_of,
// an absent or non-string campaign key means the mission starts its own campaign.
const CAMPAIGN_ID: &str = "CASE
    WHEN json_valid(config_json) AND json_type(config_json, '$.metadata.campaign') = 'text'
    THEN json_extract(config_json, '$.metadata.campaign') ELSE id END";

const MISSION_COLS: &str = "id, title, objective, topology, status, working_dir,
    commander_route, worker_route, critic_route,
    max_concurrency, enable_critic, max_revisions,
    final_output, error,
    input_tokens, output_tokens, cached_tokens, num_turns,
    config_json, created_at, started_at, completed_at";

const TASK_COLS: &str = "id, mission_id, task_key, title, description, role, route,
    model_override, depends_on_json, verification_criteria, system_prompt,
    working_dir, use_worktree, priority, status, attempts, revisions,
    assigned_provider, assigned_model, session_id, output, critic_feedback,
    error, input_tokens, output_tokens, cached_tokens, num_turns,
    created_at, started_at, completed_at";

const AGENT_RUN_COLS: &str = "id, mission_id, task_id, agent_name, phase, route, provider, model,
    session_id, status, duration_ms,
    input_tokens, output_tokens, cached_tokens, num_turns,
    output_preview, error, created_at";

const BOARD_COLS: &str = "id, name, department, goal, working_dir, status,
    max_concurrency, max_messages, max_hops, message_count,
    input_tokens, output_tokens, cached_tokens, num_turns,
    created_at, updated_at";

const BOARD_COLS_B: &str = "b.id, b.name, b.department, b.goal, b.working_dir, b.status,
    b.max_concurrency, b.max_messages, b.max_hops, b.message_count,
    b.input_tokens, b.output_tokens, b.cached_tokens, b.num_turns,
    b.created_at, b.updated_at";

const BOARD_AGENT_COLS: &str = "id, board_id, handle, role, department, route, model_override,
    system_prompt, working_dir, use_worktree, state, session_id,
    last_provider, last_model, last_seen_seq, messages_sent, messages_received,
    input_tokens, output_tokens, cached_tokens, num_turns,
    created_at, last_active_at";

const BOARD_MESSAGE_COLS: &str = "id, board_id, seq, sender, sender_kind, mentions_json, content,
    hop_depth, provider, model, duration_ms,
    input_tokens, output_tokens, cached_tokens, num_turns, created_at";

#[derive(Clone, Copy)]
enum CampaignList {
    Recent(usize),
    Running,
}

impl CampaignList {
    fn sql_limit(self) -> i64 {
        match self {
            Self::Recent(n) => i64::try_from(n).unwrap_or(i64::MAX),
            Self::Running => -1, // SQLite's unlimited LIMIT
        }
    }
}

struct PendingEvents {
    events: Vec<SwarmEvent>,
    oldest: Option<Instant>,
}

/// Events taken off the queue to be written. Unless [`Drained::written`] says that they were,
/// they go back to the front of the queue, so a write that fails loses nothing.
struct Drained<'a> {
    inner: &'a Arc<StoreInner>,
    events: Vec<SwarmEvent>,
}

impl Drained<'_> {
    fn written(mut self) {
        self.events.clear();
    }
}

impl std::ops::Deref for Drained<'_> {
    type Target = [SwarmEvent];

    fn deref(&self) -> &[SwarmEvent] {
        &self.events
    }
}

impl Drop for Drained<'_> {
    fn drop(&mut self) {
        if self.events.is_empty() {
            return;
        }
        let mut queue = self.inner.pending.lock();
        self.events.append(&mut queue.events);
        queue.events = std::mem::take(&mut self.events);
        queue.oldest.get_or_insert_with(Instant::now);
        drop(queue);
        flush_after(self.inner, EVENT_RETRY_INTERVAL);
    }
}

/// Write what is in the queue a little later, also when no other event follows. Without a
/// runtime the process is a short one, and writes them when it closes the store.
fn flush_after(inner: &Arc<StoreInner>, wait: Duration) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let inner = Arc::downgrade(inner);
    runtime.spawn(async move {
        tokio::time::sleep(wait).await;
        if let Some(inner) = inner.upgrade()
            && let Err(error) = (Store { inner }).flush_events()
        {
            tracing::warn!("events are still waiting to be written: {error}");
        }
    });
}

struct StoreInner {
    conn: Mutex<Connection>,
    pending: Mutex<PendingEvents>,
    bb_gen: AtomicU64,
    has_directed_msg: AtomicBool,
    /// Held for as long as this process uses the database. See [`Store::open`].
    _in_use: Option<File>,
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        let drained = std::mem::take(&mut self.pending.get_mut().events);
        if !drained.is_empty() {
            let conn = self.conn.get_mut();
            let _ = write_events_tx(conn, &drained);
        }
    }
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<StoreInner>,
}

impl Store {
    pub fn open(path: &str) -> Result<Self> {
        let is_memory = path == ":memory:";
        let conn = if is_memory {
            Connection::open_in_memory()?
        } else {
            let p = Path::new(path);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            Connection::open(p)?
        };

        // Always configure per-connection runtime PRAGMAs before any query or DDL.
        // Avoid setting a large `mmap_size` because short-lived CLI processes pay ~4ms per
        // invocation mapping and tearing down multi-megabyte page tables on exit.
        if is_memory {
            conn.execute_batch(
                "PRAGMA busy_timeout = 5000;
                 PRAGMA synchronous = OFF;
                 PRAGMA foreign_keys = ON;
                 PRAGMA temp_store = MEMORY;",
            )?;
        } else {
            conn.execute_batch(
                "PRAGMA busy_timeout = 5000;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -16000;",
            )?;
        }

        // Skip parsing 25+ DDL statements on already-initialized databases.
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < SCHEMA_VERSION {
            if !is_memory {
                conn.execute_batch("PRAGMA journal_mode = WAL;")?;
            }
            conn.execute_batch(&format!(
                r#"
                BEGIN IMMEDIATE;

                CREATE TABLE IF NOT EXISTS missions (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    objective TEXT NOT NULL,
                    topology TEXT NOT NULL,
                    status TEXT NOT NULL,
                    working_dir TEXT,
                    commander_route TEXT NOT NULL,
                    worker_route TEXT NOT NULL,
                    critic_route TEXT,
                    max_concurrency INTEGER NOT NULL,
                    enable_critic INTEGER NOT NULL,
                    max_revisions INTEGER NOT NULL,
                    max_budget_usd REAL NOT NULL DEFAULT 0.0,
                    final_output TEXT,
                    error TEXT,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cached_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    num_turns INTEGER NOT NULL DEFAULT 0,
                    config_json TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    started_at TEXT,
                    completed_at TEXT
                );

                CREATE TABLE IF NOT EXISTS tasks (
                    id TEXT PRIMARY KEY,
                    mission_id TEXT NOT NULL,
                    task_key TEXT NOT NULL,
                    title TEXT NOT NULL,
                    description TEXT NOT NULL,
                    role TEXT NOT NULL,
                    route TEXT NOT NULL,
                    model_override TEXT,
                    depends_on_json TEXT NOT NULL,
                    verification_criteria TEXT,
                    system_prompt TEXT,
                    working_dir TEXT,
                    use_worktree INTEGER,
                    priority INTEGER NOT NULL DEFAULT 0,
                    status TEXT NOT NULL,
                    attempts INTEGER NOT NULL DEFAULT 0,
                    revisions INTEGER NOT NULL DEFAULT 0,
                    assigned_provider TEXT,
                    assigned_model TEXT,
                    session_id TEXT,
                    output TEXT,
                    critic_feedback TEXT,
                    error TEXT,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cached_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    num_turns INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    started_at TEXT,
                    completed_at TEXT,
                    FOREIGN KEY(mission_id) REFERENCES missions(id) ON DELETE CASCADE,
                    UNIQUE(mission_id, task_key)
                );
                CREATE INDEX IF NOT EXISTS idx_tasks_mission_priority ON tasks(mission_id, priority DESC, created_at ASC);
                CREATE INDEX IF NOT EXISTS idx_tasks_mission_working ON tasks(mission_id)
                    WHERE status IN ('running', 'verifying');
                DROP INDEX IF EXISTS idx_tasks_mission;
                DROP INDEX IF EXISTS idx_tasks_status;

                CREATE TABLE IF NOT EXISTS agent_runs (
                    id TEXT PRIMARY KEY,
                    mission_id TEXT NOT NULL,
                    task_id TEXT,
                    agent_name TEXT NOT NULL,
                    phase TEXT NOT NULL,
                    route TEXT NOT NULL,
                    provider TEXT NOT NULL,
                    model TEXT NOT NULL,
                    session_id TEXT,
                    status TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cached_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    num_turns INTEGER NOT NULL DEFAULT 0,
                    output_preview TEXT,
                    error TEXT,
                    created_at TEXT NOT NULL,
                    FOREIGN KEY(mission_id) REFERENCES missions(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_runs_mission ON agent_runs(mission_id);

                CREATE TABLE IF NOT EXISTS blackboard (
                    mission_id TEXT NOT NULL,
                    key TEXT NOT NULL,
                    value_json TEXT NOT NULL,
                    author TEXT NOT NULL,
                    version INTEGER NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY(mission_id, key),
                    FOREIGN KEY(mission_id) REFERENCES missions(id) ON DELETE CASCADE
                );

                CREATE TABLE IF NOT EXISTS messages (
                    id TEXT PRIMARY KEY,
                    mission_id TEXT NOT NULL,
                    sender TEXT NOT NULL,
                    recipient TEXT NOT NULL,
                    topic TEXT NOT NULL,
                    content TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    FOREIGN KEY(mission_id) REFERENCES missions(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_messages_mission ON messages(mission_id);

                CREATE TABLE IF NOT EXISTS events (
                    seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    id TEXT NOT NULL,
                    mission_id TEXT NOT NULL,
                    task_id TEXT,
                    agent TEXT,
                    kind TEXT NOT NULL,
                    message TEXT NOT NULL,
                    data_json TEXT NOT NULL,
                    timestamp TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_events_mission ON events(mission_id, seq);

                CREATE TABLE IF NOT EXISTS boards (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    department TEXT NOT NULL,
                    goal TEXT NOT NULL,
                    working_dir TEXT,
                    status TEXT NOT NULL,
                    max_concurrency INTEGER NOT NULL,
                    max_messages INTEGER NOT NULL,
                    max_hops INTEGER NOT NULL,
                    max_budget_usd REAL NOT NULL DEFAULT 0.0,
                    message_count INTEGER NOT NULL DEFAULT 0,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cached_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    num_turns INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS board_agents (
                    id TEXT PRIMARY KEY,
                    board_id TEXT NOT NULL,
                    handle TEXT NOT NULL,
                    role TEXT NOT NULL,
                    department TEXT NOT NULL,
                    route TEXT NOT NULL,
                    model_override TEXT,
                    system_prompt TEXT,
                    working_dir TEXT,
                    use_worktree INTEGER,
                    state TEXT NOT NULL,
                    session_id TEXT,
                    last_provider TEXT,
                    last_model TEXT,
                    last_seen_seq INTEGER NOT NULL DEFAULT 0,
                    messages_sent INTEGER NOT NULL DEFAULT 0,
                    messages_received INTEGER NOT NULL DEFAULT 0,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cached_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    num_turns INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    last_active_at TEXT,
                    FOREIGN KEY(board_id) REFERENCES boards(id) ON DELETE CASCADE,
                    UNIQUE(board_id, handle)
                );
                CREATE INDEX IF NOT EXISTS idx_board_agents_board ON board_agents(board_id);

                CREATE TABLE IF NOT EXISTS board_messages (
                    id TEXT PRIMARY KEY,
                    board_id TEXT NOT NULL,
                    seq INTEGER NOT NULL,
                    sender TEXT NOT NULL,
                    sender_kind TEXT NOT NULL,
                    mentions_json TEXT NOT NULL,
                    content TEXT NOT NULL,
                    hop_depth INTEGER NOT NULL DEFAULT 0,
                    provider TEXT,
                    model TEXT,
                    duration_ms INTEGER NOT NULL DEFAULT 0,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    cached_tokens INTEGER NOT NULL DEFAULT 0,
                    cost_usd REAL NOT NULL DEFAULT 0.0,
                    num_turns INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    FOREIGN KEY(board_id) REFERENCES boards(id) ON DELETE CASCADE,
                    UNIQUE(board_id, seq)
                );
                CREATE INDEX IF NOT EXISTS idx_board_messages_board_seq ON board_messages(board_id, seq);
                CREATE INDEX IF NOT EXISTS idx_board_messages_human ON board_messages(board_id)
                    WHERE sender_kind = 'human';
                DROP INDEX IF EXISTS idx_board_messages_mentions;

                CREATE INDEX IF NOT EXISTS idx_boards_updated ON boards(updated_at);
                CREATE INDEX IF NOT EXISTS idx_missions_created ON missions(created_at);
                DROP INDEX IF EXISTS idx_missions_stats;
                CREATE INDEX IF NOT EXISTS idx_missions_campaign
                    ON missions(({CAMPAIGN_ID}), COALESCE(completed_at, started_at, created_at));
                CREATE INDEX IF NOT EXISTS idx_missions_updated_campaign
                    ON missions(COALESCE(completed_at, started_at, created_at) DESC, ({CAMPAIGN_ID}));

                -- Startup recovery and recall only need the small set of unfinished work.
                DROP INDEX IF EXISTS idx_missions_open;
                CREATE INDEX idx_missions_open ON missions(id)
                    WHERE status NOT IN ('completed', 'partial', 'failed', 'cancelled');
                CREATE INDEX IF NOT EXISTS idx_tasks_open ON tasks(mission_id)
                    WHERE status NOT IN ('completed', 'failed', 'skipped', 'cancelled');
                CREATE INDEX IF NOT EXISTS idx_board_agents_working ON board_agents(board_id)
                    WHERE state = 'working';

                CREATE TABLE IF NOT EXISTS preferences (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );

                -- Materialized O(1) system statistics maintained automatically by SQLite triggers
                -- (also stays accurate when external scripts or tests insert via raw SQL).
                CREATE TABLE IF NOT EXISTS system_stats_cache (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    total_missions INTEGER NOT NULL DEFAULT 0,
                    running_missions INTEGER NOT NULL DEFAULT 0,
                    completed_missions INTEGER NOT NULL DEFAULT 0,
                    failed_missions INTEGER NOT NULL DEFAULT 0,
                    total_tasks INTEGER NOT NULL DEFAULT 0,
                    completed_tasks INTEGER NOT NULL DEFAULT 0,
                    total_agent_runs INTEGER NOT NULL DEFAULT 0,
                    total_input_tokens INTEGER NOT NULL DEFAULT 0,
                    total_output_tokens INTEGER NOT NULL DEFAULT 0
                );

                INSERT OR REPLACE INTO system_stats_cache (
                    id, total_missions, running_missions, completed_missions, failed_missions,
                    total_tasks, completed_tasks, total_agent_runs,
                    total_input_tokens, total_output_tokens
                ) VALUES (
                    1,
                    (SELECT COUNT(*) FROM missions),
                    (SELECT COALESCE(SUM(CASE WHEN status IN ('pending','planning','running','synthesizing') THEN 1 ELSE 0 END), 0) FROM missions),
                    (SELECT COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0) FROM missions),
                    (SELECT COALESCE(SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0) FROM missions),
                    (SELECT COUNT(*) FROM tasks),
                    (SELECT COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0) FROM tasks),
                    (SELECT COUNT(*) FROM agent_runs),
                    (SELECT COALESCE(SUM(input_tokens), 0) FROM missions),
                    (SELECT COALESCE(SUM(output_tokens), 0) FROM missions)
                );

                CREATE TRIGGER IF NOT EXISTS trg_missions_stats_ins
                AFTER INSERT ON missions
                BEGIN
                    UPDATE system_stats_cache SET
                        total_missions = total_missions + 1,
                        running_missions = running_missions + (NEW.status IN ('pending','planning','running','synthesizing')),
                        completed_missions = completed_missions + (NEW.status = 'completed'),
                        failed_missions = failed_missions + (NEW.status = 'failed'),
                        total_input_tokens = total_input_tokens + NEW.input_tokens,
                        total_output_tokens = total_output_tokens + NEW.output_tokens
                    WHERE id = 1;
                END;

                DROP TRIGGER IF EXISTS trg_missions_stats_upd;
                CREATE TRIGGER trg_missions_stats_upd
                AFTER UPDATE OF status, input_tokens, output_tokens ON missions
                WHEN OLD.status != NEW.status
                    OR OLD.input_tokens != NEW.input_tokens
                    OR OLD.output_tokens != NEW.output_tokens
                BEGIN
                    UPDATE system_stats_cache SET
                        running_missions = running_missions
                            + (NEW.status IN ('pending','planning','running','synthesizing'))
                            - (OLD.status IN ('pending','planning','running','synthesizing')),
                        completed_missions = completed_missions
                            + (NEW.status = 'completed')
                            - (OLD.status = 'completed'),
                        failed_missions = failed_missions
                            + (NEW.status = 'failed')
                            - (OLD.status = 'failed'),
                        total_input_tokens = total_input_tokens + NEW.input_tokens - OLD.input_tokens,
                        total_output_tokens = total_output_tokens + NEW.output_tokens - OLD.output_tokens
                    WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_missions_stats_del
                AFTER DELETE ON missions
                BEGIN
                    UPDATE system_stats_cache SET
                        total_missions = total_missions - 1,
                        running_missions = running_missions - (OLD.status IN ('pending','planning','running','synthesizing')),
                        completed_missions = completed_missions - (OLD.status = 'completed'),
                        failed_missions = failed_missions - (OLD.status = 'failed'),
                        total_input_tokens = total_input_tokens - OLD.input_tokens,
                        total_output_tokens = total_output_tokens - OLD.output_tokens
                    WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_tasks_stats_ins
                AFTER INSERT ON tasks
                BEGIN
                    UPDATE system_stats_cache SET
                        total_tasks = total_tasks + 1,
                        completed_tasks = completed_tasks + (NEW.status = 'completed')
                    WHERE id = 1;
                END;

                DROP TRIGGER IF EXISTS trg_tasks_stats_upd;
                CREATE TRIGGER trg_tasks_stats_upd
                AFTER UPDATE OF status ON tasks
                WHEN OLD.status != NEW.status
                    AND (OLD.status = 'completed' OR NEW.status = 'completed')
                BEGIN
                    UPDATE system_stats_cache SET
                        completed_tasks = completed_tasks + (NEW.status = 'completed') - (OLD.status = 'completed')
                    WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_tasks_stats_del
                AFTER DELETE ON tasks
                BEGIN
                    UPDATE system_stats_cache SET
                        total_tasks = total_tasks - 1,
                        completed_tasks = completed_tasks - (OLD.status = 'completed')
                    WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_runs_stats_ins
                AFTER INSERT ON agent_runs
                BEGIN
                    UPDATE system_stats_cache SET total_agent_runs = total_agent_runs + 1 WHERE id = 1;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_runs_stats_del
                AFTER DELETE ON agent_runs
                BEGIN
                    UPDATE system_stats_cache SET total_agent_runs = total_agent_runs - 1 WHERE id = 1;
                END;

                -- Materialized communication graph edges maintained incrementally per board message.
                CREATE TABLE IF NOT EXISTS board_edges (
                    board_id TEXT NOT NULL,
                    source TEXT NOT NULL,
                    target TEXT NOT NULL,
                    weight INTEGER NOT NULL DEFAULT 0,
                    last_message_at TEXT NOT NULL,
                    PRIMARY KEY(board_id, source, target),
                    FOREIGN KEY(board_id) REFERENCES boards(id) ON DELETE CASCADE
                );

                DELETE FROM board_edges;
                INSERT INTO board_edges (board_id, source, target, weight, last_message_at)
                SELECT m.board_id, m.sender, j.value, COUNT(*), MAX(m.created_at)
                FROM board_messages m, json_each(m.mentions_json) AS j
                WHERE m.mentions_json != '[]' AND m.seq <= 5000 AND json_valid(m.mentions_json)
                  AND j.type = 'text' AND j.value != m.sender
                GROUP BY m.board_id, m.sender, j.value;

                CREATE TRIGGER IF NOT EXISTS trg_board_messages_edge_ins
                AFTER INSERT ON board_messages
                WHEN NEW.mentions_json != '[]' AND NEW.seq <= 5000 AND json_valid(NEW.mentions_json)
                BEGIN
                    INSERT INTO board_edges (board_id, source, target, weight, last_message_at)
                    SELECT NEW.board_id, NEW.sender, j.value, 1, NEW.created_at
                    FROM json_each(NEW.mentions_json) AS j
                    WHERE j.type = 'text' AND j.value != NEW.sender
                    ON CONFLICT(board_id, source, target) DO UPDATE SET
                        weight = board_edges.weight + 1,
                        last_message_at = CASE
                            WHEN excluded.last_message_at > board_edges.last_message_at
                            THEN excluded.last_message_at
                            ELSE board_edges.last_message_at
                        END;
                END;

                PRAGMA user_version = {SCHEMA_VERSION};
                COMMIT;
                "#,
            ))?;
        }

        // Everyone who has the database open holds a shared lock on a file next to it. If we
        // can lock it alone, nobody else is running, so work still marked as running is left
        // over from a Legatus that was closed or killed.
        let mut in_use = None;
        if !is_memory
            && let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(format!("{path}.lock"))
        {
            if file.try_lock().is_ok() {
                close_unfinished_work(&conn)?;
                #[cfg(not(unix))]
                let _ = file.unlock();
            }
            // Blocking shared lock ensures we never run unlocked if another process is
            // briefly finishing recovery, and atomically downgrades on Unix `flock`.
            let _ = file.lock_shared();
            in_use = Some(file);
        }

        Ok(Self {
            inner: Arc::new(StoreInner {
                conn: Mutex::new(conn),
                pending: Mutex::new(PendingEvents {
                    events: Vec::new(),
                    oldest: None,
                }),
                bb_gen: AtomicU64::new(0),
                has_directed_msg: AtomicBool::new(false),
                _in_use: in_use,
            }),
        })
    }

    /// Monotonically incremented whenever any blackboard entry or agent message is written.
    pub fn blackboard_gen(&self) -> u64 {
        self.inner.bb_gen.load(Ordering::Acquire)
    }

    pub fn has_directed_messages(&self) -> bool {
        self.inner.has_directed_msg.load(Ordering::Acquire)
    }

    fn bump_blackboard_gen(&self) {
        self.inner.bb_gen.fetch_add(1, Ordering::Release);
    }

    fn note_messages(&self, msgs: &[AgentMessage]) {
        if msgs.iter().any(|m| m.recipient != "*") {
            self.inner.has_directed_msg.store(true, Ordering::Release);
        }
    }

    fn drain_pending(&self) -> Drained<'_> {
        let mut guard = self.inner.pending.lock();
        guard.oldest = None;
        Drained { inner: &self.inner, events: std::mem::take(&mut guard.events) }
    }

    /// Flush any buffered telemetry events to SQLite in one transaction.
    pub fn flush_events(&self) -> Result<()> {
        let mut conn = self.inner.conn.lock();
        let batch = self.drain_pending();
        if !batch.is_empty() {
            write_events_tx(&mut conn, &batch)?;
            batch.written();
        }
        Ok(())
    }

    /// A number that changes when another process writes to the records, and only then.
    pub fn changes_elsewhere(&self) -> Result<i64> {
        Ok(self.inner.conn.lock().query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    /// Queue an event for group-commit persistence. Durable milestones and full batches
    /// commit immediately in one SQLite transaction.
    pub fn queue_event(&self, event: SwarmEvent) -> Result<()> {
        let first;
        let should_flush = {
            let mut guard = self.inner.pending.lock();
            let now = Instant::now();
            first = guard.oldest.is_none();
            if first {
                guard.oldest = Some(now);
            }
            let milestone = event.kind.flushes_event_buffer();
            guard.events.push(event);
            milestone
                || guard.events.len() >= EVENT_BATCH_LIMIT
                || guard
                    .oldest
                    .is_some_and(|t| now.saturating_duration_since(t) >= EVENT_FLUSH_INTERVAL)
        };
        if should_flush {
            self.flush_events()?;
        } else if first {
            flush_after(&self.inner, EVENT_FLUSH_INTERVAL);
        }
        Ok(())
    }

    /// Boards only, newest first, as campaign summaries.
    pub fn list_board_campaigns(&self, limit: usize) -> Result<Vec<CampaignSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.inner.conn.lock();
        board_summaries_on(&conn, CampaignList::Recent(limit))
    }

    /// Count campaigns without fetching their reports, tasks or board messages.
    pub fn campaign_count(&self) -> Result<u64> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT (SELECT COUNT(*) FROM boards) + COUNT(DISTINCT {CAMPAIGN_ID}) FROM missions"
        ))?;
        Ok(stmt.query_row([], |r| r.get(0))?)
    }

    /// Everything started so far, newest first: boards, and missions grouped with the
    /// orders that followed them.
    pub fn list_campaigns(&self, limit: usize) -> Result<Vec<CampaignSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.campaign_summaries(CampaignList::Recent(limit))
    }

    /// Recall must also find work that started before the newest page of history.
    pub fn running_campaigns(&self) -> Result<Vec<CampaignSummary>> {
        self.campaign_summaries(CampaignList::Running)
    }

    fn campaign_summaries(&self, list: CampaignList) -> Result<Vec<CampaignSummary>> {
        let conn = self.inner.conn.lock();
        let mut found = board_summaries_on(&conn, list)?;

        match list {
            CampaignList::Recent(limit) => {
                // Walk missions in descending updated_at order using the covering index
                // `idx_missions_updated_campaign` and stop as soon as we have `limit` distinct
                // campaigns (or fall below the oldest of `limit` already-fetched boards).
                let board_cutoff = (found.len() >= limit).then(|| found[limit - 1].updated_at);
                let mut root_stmt = conn.prepare_cached(&format!(
                    "SELECT {CAMPAIGN_ID}, COALESCE(completed_at, started_at, created_at)
                     FROM missions
                     ORDER BY COALESCE(completed_at, started_at, created_at) DESC"
                ))?;
                let mut rows = root_stmt.query([])?;
                let mut seen: HashSet<String> = HashSet::new();
                let mut roots: Vec<String> = Vec::new();
                while let Some(row) = rows.next()? {
                    if let Some(cutoff) = board_cutoff {
                        let upd_str: String = row.get(1)?;
                        if parse_dt(&upd_str) < cutoff {
                            break;
                        }
                    }
                    let root: String = row.get(0)?;
                    if seen.insert(root.clone()) {
                        roots.push(root);
                        if roots.len() >= limit {
                            break;
                        }
                    }
                }
                drop(rows);

                // Fetch missions for each selected campaign via `idx_missions_campaign`.
                let mut m_stmt = conn.prepare_cached(&format!(
                    r#"
                    SELECT m.id, m.title, m.topology, m.status, m.working_dir,
                        m.input_tokens, m.output_tokens, m.created_at,
                        COALESCE(m.completed_at, m.started_at, m.created_at) AS updated_at,
                        (SELECT COUNT(*) FROM tasks t WHERE t.mission_id = m.id) AS agents,
                        (SELECT COUNT(*) FROM tasks t WHERE t.mission_id = m.id AND t.status IN ('running', 'verifying')) AS working
                    FROM missions m
                    WHERE {CAMPAIGN_ID} = ?1
                    ORDER BY m.created_at DESC, m.rowid DESC
                    "#
                ))?;

                for root in roots {
                    let mut mrows = m_stmt.query(params![&root])?;
                    let mut summary: Option<CampaignSummary> = None;
                    while let Some(row) = mrows.next()? {
                        let agents: usize = row.get(9)?;
                        let tokens =
                            row.get::<_, u64>(5)? + row.get::<_, u64>(6)?;
                        let created_at = parse_dt(&row.get::<_, String>(7)?);
                        let updated_at = parse_dt(&row.get::<_, String>(8)?);
                        if let Some(campaign) = &mut summary {
                            campaign.orders += 1;
                            campaign.messages += agents as u64;
                            campaign.tokens += tokens;
                            campaign.updated_at = campaign.updated_at.max(updated_at);
                            // The first order names the campaign.
                            campaign.title = row.get(1)?;
                            campaign.created_at = created_at;
                        } else {
                            let topo_str: String = row.get(2)?;
                            summary = Some(CampaignSummary {
                                id: root.clone(),
                                latest: row.get(0)?,
                                is_board: false,
                                title: row.get(1)?,
                                topology: Some(Topology::from_str_lossy(&topo_str)),
                                status: row.get(3)?,
                                working_dir: row.get(4)?,
                                agents,
                                working: row.get(10)?,
                                orders: 1,
                                messages: agents as u64,
                                tokens,
                                created_at,
                                updated_at,
                            });
                        }
                    }
                    if let Some(s) = summary {
                        found.push(s);
                    }
                }
                found.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
                found.truncate(limit);
                Ok(found)
            }
            CampaignList::Running => {
                let mut missions = conn.prepare_cached(&format!(
                    r#"
                    SELECT {CAMPAIGN_ID} AS root_id, m.id, m.title, m.topology, m.status, m.working_dir,
                        m.input_tokens, m.output_tokens, m.created_at,
                        COALESCE(m.completed_at, m.started_at, m.created_at) AS updated_at,
                        (SELECT COUNT(*) FROM tasks t WHERE t.mission_id = m.id) AS agents,
                        (SELECT COUNT(*) FROM tasks t WHERE t.mission_id = m.id AND t.status IN ('running', 'verifying')) AS working
                    FROM missions m
                    WHERE {CAMPAIGN_ID} IN (
                        SELECT {CAMPAIGN_ID} FROM missions
                        WHERE status NOT IN ('completed', 'partial', 'failed', 'cancelled')
                    )
                    ORDER BY m.created_at DESC, m.rowid DESC
                    "#
                ))?;
                let mut rows = missions.query([])?;
                let mut at: HashMap<String, usize> = HashMap::new();
                while let Some(row) = rows.next()? {
                    let root: String = row.get(0)?;
                    let agents: usize = row.get(10)?;
                    let tokens = row.get::<_, u64>(6)? + row.get::<_, u64>(7)?;
                    let created_at = parse_dt(&row.get::<_, String>(8)?);
                    let updated_at = parse_dt(&row.get::<_, String>(9)?);
                    if let Some(&i) = at.get(&root) {
                        let campaign = &mut found[i];
                        campaign.orders += 1;
                        campaign.messages += agents as u64;
                        campaign.tokens += tokens;
                        campaign.updated_at = campaign.updated_at.max(updated_at);
                        campaign.title = row.get(2)?;
                        campaign.created_at = created_at;
                        continue;
                    }
                    let status: String = row.get(4)?;
                    if MissionStatus::from_str_lossy(&status).is_terminal() {
                        continue;
                    }
                    let topo_str: String = row.get(3)?;
                    at.insert(root.clone(), found.len());
                    found.push(CampaignSummary {
                        id: root,
                        latest: row.get(1)?,
                        is_board: false,
                        title: row.get(2)?,
                        topology: Some(Topology::from_str_lossy(&topo_str)),
                        status,
                        working_dir: row.get(5)?,
                        agents,
                        working: row.get(11)?,
                        orders: 1,
                        messages: agents as u64,
                        tokens,
                        created_at,
                        updated_at,
                    });
                }
                found.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
                Ok(found)
            }
        }
    }

    /// Every mission of a campaign, oldest first. A follow-up id on its own is
    /// also used by the CLI to follow just the newly submitted order.
    pub fn campaign_missions(&self, campaign_id: &str) -> Result<Vec<Mission>> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {MISSION_COLS} FROM missions WHERE id = ?1 OR {CAMPAIGN_ID} = ?1 ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map(params![campaign_id], row_to_mission)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The last order by submission time, even if another order finished later.
    pub fn latest_campaign_mission_id(&self, campaign_id: &str) -> Result<String> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id FROM missions WHERE {CAMPAIGN_ID} = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1"
        ))?;
        stmt.query_row(params![campaign_id], |row| row.get(0))
            .optional()?
            .ok_or_else(|| LegatusError::NotFound(format!("there is no campaign {campaign_id}")))
    }

    /// The full id for the start of one, as people type it. `last` is the newest mission.
    pub fn resolve_mission(&self, prefix: &str) -> Result<String> {
        let conn = self.inner.conn.lock();
        resolve_id_on(&conn, "missions", "created_at", prefix)
    }

    /// Resolve a mission prefix directly to `(mission_id, campaign_id)` without decoding the full row.
    pub fn resolve_mission_and_campaign(&self, prefix: &str) -> Result<(String, String)> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Err(LegatusError::Validation("id prefix cannot be empty".into()));
        }
        let conn = self.inner.conn.lock();
        let pairs: Vec<(String, String)> = if prefix == "last" {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT id, {CAMPAIGN_ID} FROM missions ORDER BY created_at DESC LIMIT 1"
            ))?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        } else if let Some(upper) = next_utf8_prefix(prefix) {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT id, {CAMPAIGN_ID} FROM missions WHERE id >= ?1 AND id < ?2 LIMIT 2"
            ))?;
            stmt.query_map(params![prefix, upper], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT id, {CAMPAIGN_ID} FROM missions WHERE id >= ?1 LIMIT 2"
            ))?;
            stmt.query_map(params![prefix], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        match pairs.as_slice() {
            [pair] => Ok(pair.clone()),
            [] if prefix == "last" => {
                Err(LegatusError::NotFound("nothing has been started yet".into()))
            }
            [] => Err(LegatusError::NotFound(format!(
                "nothing has an id starting with '{prefix}'"
            ))),
            _ => Err(LegatusError::Validation(format!(
                "more than one id starts with '{prefix}'"
            ))),
        }
    }

    pub fn resolve_board(&self, prefix: &str) -> Result<String> {
        let conn = self.inner.conn.lock();
        resolve_id_on(&conn, "boards", "updated_at", prefix)
    }

    pub fn preference(&self, key: &str) -> Result<Option<String>> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached("SELECT value FROM preferences WHERE key = ?1")?;
        Ok(stmt.query_row(params![key], |r| r.get(0)).optional()?)
    }

    /// Fetch multiple preferences in a single database lock acquisition.
    pub fn preferences(&self, keys: &[&str]) -> Result<HashMap<String, String>> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached("SELECT value FROM preferences WHERE key = ?1")?;
        let mut out = HashMap::with_capacity(keys.len());
        for &key in keys {
            if let Some(val) = stmt.query_row(params![key], |r| r.get(0)).optional()? {
                out.insert(key.to_string(), val);
            }
        }
        Ok(out)
    }

    pub fn set_preference(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO preferences (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )?;
        stmt.execute(params![key, value])?;
        Ok(())
    }

    pub fn insert_mission(&self, m: &Mission) -> Result<()> {
        let config_json = json_to_string(&m.config_json)?;
        let created_at = m.created_at.to_rfc3339();
        let started_at = m.started_at.map(|t| t.to_rfc3339());
        let completed_at = m.completed_at.map(|t| t.to_rfc3339());
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO missions (
                id, title, objective, topology, status, working_dir,
                commander_route, worker_route, critic_route,
                max_concurrency, enable_critic, max_revisions, max_budget_usd,
                final_output, error,
                input_tokens, output_tokens, cached_tokens, num_turns,
                config_json, created_at, started_at, completed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9,
                ?10, ?11, ?12, 0.0,
                ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22
            )
            "#,
        )?;
        stmt.execute(params![
            m.id,
            m.title,
            m.objective,
            m.topology.as_str(),
            m.status.as_str(),
            m.working_dir,
            m.commander_route,
            m.worker_route,
            m.critic_route,
            m.max_concurrency as i64,
            i32::from(m.enable_critic),
            m.max_revisions as i64,
            m.final_output,
            m.error,
            m.usage.input_tokens as i64,
            m.usage.output_tokens as i64,
            m.usage.cached_tokens as i64,
            m.usage.num_turns as i64,
            config_json,
            created_at,
            started_at,
            completed_at,
        ])?;
        Ok(())
    }

    pub fn update_mission_status(
        &self,
        mission_id: &str,
        status: MissionStatus,
        final_output: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let started = matches!(status, MissionStatus::Planning | MissionStatus::Running)
            .then_some(now.as_str());
        let completed = status.is_terminal().then_some(now.as_str());
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            r#"
            UPDATE missions
            SET status = ?1,
                final_output = COALESCE(?2, final_output),
                error = COALESCE(?3, error),
                started_at = COALESCE(started_at, ?4),
                completed_at = COALESCE(?5, completed_at)
            WHERE id = ?6 AND status NOT IN ('completed', 'partial', 'failed', 'cancelled')
            "#,
        )?;
        stmt.execute(params![
            status.as_str(),
            final_output,
            error,
            started,
            completed,
            mission_id,
        ])?;
        Ok(())
    }

    /// Whether somebody recalled a mission. That can be another process, which has no other
    /// way to reach the one that is carrying it out.
    pub fn is_recalled(&self, mission_id: &str) -> Result<bool> {
        let conn = self.inner.conn.lock();
        let mut stmt =
            conn.prepare_cached("SELECT status = 'cancelled' FROM missions WHERE id = ?1")?;
        Ok(stmt
            .query_row(params![mission_id], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    /// Whether an agent was sent away, alone or with its whole board.
    pub fn is_dismissed(&self, board_id: &str, handle: &str) -> Result<bool> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT a.state = 'stopped' OR b.status = 'stopped'
             FROM board_agents a JOIN boards b ON b.id = a.board_id
             WHERE a.board_id = ?1 AND a.handle = ?2",
        )?;
        Ok(stmt
            .query_row(params![board_id, handle], |r| r.get(0))
            .optional()?
            .unwrap_or(false))
    }

    pub fn add_mission_usage(&self, mission_id: &str, usage: &UsageStats) -> Result<()> {
        let conn = self.inner.conn.lock();
        add_mission_usage_on(&conn, mission_id, usage)
    }

    pub fn get_mission(&self, mission_id: &str) -> Result<Mission> {
        let conn = self.inner.conn.lock();
        get_mission_on(&conn, mission_id)
    }

    pub fn list_missions(&self, limit: usize, offset: usize) -> Result<Vec<Mission>> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {MISSION_COLS} FROM missions ORDER BY created_at DESC LIMIT ?1 OFFSET ?2"
        ))?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], row_to_mission)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn upsert_task(&self, t: &TaskNode) -> Result<()> {
        let deps_json = serde_json::to_string(&t.depends_on)?;
        let created_at = t.created_at.to_rfc3339();
        let started_at = t.started_at.map(|d| d.to_rfc3339());
        let completed_at = t.completed_at.map(|d| d.to_rfc3339());
        let conn = self.inner.conn.lock();
        upsert_task_on(&conn, t, &deps_json, &created_at, started_at.as_deref(), completed_at.as_deref())
    }

    /// Batch-upsert multiple tasks and persist events in a single transaction.
    pub fn upsert_tasks_and_events(&self, tasks: &[TaskNode], events: &[SwarmEvent]) -> Result<()> {
        if tasks.is_empty() && events.is_empty() {
            return Ok(());
        }
        let encoded_tasks: Vec<(String, String, Option<String>, Option<String>)> = tasks
            .iter()
            .map(|t| {
                Ok((
                    serde_json::to_string(&t.depends_on)?,
                    t.created_at.to_rfc3339(),
                    t.started_at.map(|d| d.to_rfc3339()),
                    t.completed_at.map(|d| d.to_rfc3339()),
                ))
            })
            .collect::<Result<_>>()?;
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (t, (deps, created, started, completed)) in tasks.iter().zip(&encoded_tasks) {
            upsert_task_on(&tx, t, deps, created, started.as_deref(), completed.as_deref())?;
        }
        for ev in pending.iter() {
            insert_event_on(&tx, ev)?;
        }
        for ev in events {
            insert_event_on(&tx, ev)?;
        }
        tx.commit()?;
        pending.written();
        Ok(())
    }

    /// Lightweight batch transition for tasks moving `Pending -> Running` in a DAG wave,
    /// avoiding re-serializing and re-binding 28 immutable columns per task.
    pub fn update_tasks_running_batch(&self, ids: &[&str], started_at: DateTime<Utc>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let started = started_at.to_rfc3339();
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE tasks SET status = 'running', started_at = ?1 WHERE id = ?2",
            )?;
            for id in ids {
                stmt.execute(params![started, id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Persist a completed or failed task together with mission usage, agent run,
    /// blackboard directives, peer messages, and events in ONE SQLite transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn record_task_finish(
        &self,
        mission_id: &str,
        task: &TaskNode,
        run: Option<&AgentRun>,
        usage: Option<&UsageStats>,
        bb_directives: &[(String, Value, String)],
        messages: &[AgentMessage],
        events: &[SwarmEvent],
    ) -> Result<Vec<BlackboardEntry>> {
        let task_started = task.started_at.map(|d| d.to_rfc3339());
        let task_completed = task.completed_at.map(|d| d.to_rfc3339());
        let run_created = run.map(|r| r.created_at.to_rfc3339());
        let bb_encoded: Vec<(&str, String, &str)> = bb_directives
            .iter()
            .map(|(k, v, a)| Ok((k.as_str(), json_to_string(v)?, a.as_str())))
            .collect::<Result<_>>()?;
        let msg_times: Vec<String> = messages.iter().map(|m| m.created_at.to_rfc3339()).collect();

        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        if let Some(u) = usage {
            add_mission_usage_on(&tx, mission_id, u)?;
        }
        if let (Some(r), Some(rc)) = (run, run_created.as_deref()) {
            insert_agent_run_on(&tx, r, rc)?;
        }

        let mut bb_entries = Vec::with_capacity(bb_directives.len());
        if !bb_directives.is_empty() {
            let now = Utc::now();
            let now_str = now.to_rfc3339();
            for ((key, value, author), (_, value_json, _)) in
                bb_directives.iter().zip(&bb_encoded)
            {
                let next_version =
                    upsert_blackboard_on(&tx, mission_id, key, value_json, author, &now_str)?;
                bb_entries.push(BlackboardEntry {
                    mission_id: mission_id.to_string(),
                    key: key.clone(),
                    value: value.clone(),
                    author: author.clone(),
                    version: next_version,
                    updated_at: now,
                });
            }
        }

        for (msg, created) in messages.iter().zip(&msg_times) {
            insert_message_on(&tx, msg, created)?;
        }

        if update_task_finish_on(&tx, task, task_started.as_deref(), task_completed.as_deref())? == 0
        {
            let deps_json = serde_json::to_string(&task.depends_on)?;
            let task_created = task.created_at.to_rfc3339();
            upsert_task_on(
                &tx,
                task,
                &deps_json,
                &task_created,
                task_started.as_deref(),
                task_completed.as_deref(),
            )?;
        }

        for ev in pending.iter() {
            insert_event_on(&tx, ev)?;
        }
        for entry in &bb_entries {
            let ev = crate::blackboard::Blackboard::build_blackboard_event(mission_id, entry);
            insert_event_on(&tx, &ev)?;
        }
        for ev in events {
            insert_event_on(&tx, ev)?;
        }

        tx.commit()?;
        pending.written();
        if !bb_directives.is_empty() || !messages.is_empty() {
            self.note_messages(messages);
            self.bump_blackboard_gen();
        }
        Ok(bb_entries)
    }

    /// Persist a batch of completed/failed tasks (e.g. a concurrent DAG wave) in ONE SQLite
    /// transaction, summing mission usage into a single UPDATE.
    pub fn record_tasks_finish_batch(
        &self,
        mission_id: &str,
        batch: &[TaskFinishBatchItem<'_>],
    ) -> Result<Vec<Vec<BlackboardEntry>>> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let mut total_usage = UsageStats::default();
        let mut has_usage = false;
        let mut any_bb_or_msg = false;

        struct Encoded<'a> {
            started: Option<String>,
            completed: Option<String>,
            run_created: Option<String>,
            bb_encoded: Vec<(&'a str, String, &'a str)>,
            msg_times: Vec<String>,
        }
        let mut encoded = Vec::with_capacity(batch.len());
        for item in batch {
            if let Some(u) = item.usage {
                total_usage.add_assign(u);
                has_usage = true;
            }
            if !item.bb_directives.is_empty() || !item.messages.is_empty() {
                any_bb_or_msg = true;
            }
            encoded.push(Encoded {
                started: item.task.started_at.map(|d| d.to_rfc3339()),
                completed: item.task.completed_at.map(|d| d.to_rfc3339()),
                run_created: item.run.map(|r| r.created_at.to_rfc3339()),
                bb_encoded: item
                    .bb_directives
                    .iter()
                    .map(|(k, v, a)| Ok((k.as_str(), json_to_string(v)?, a.as_str())))
                    .collect::<Result<_>>()?,
                msg_times: item
                    .messages
                    .iter()
                    .map(|m| m.created_at.to_rfc3339())
                    .collect(),
            });
        }

        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        if has_usage {
            add_mission_usage_on(&tx, mission_id, &total_usage)?;
        }
        for ev in pending.iter() {
            insert_event_on(&tx, ev)?;
        }

        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let mut all_bb = Vec::with_capacity(batch.len());

        for (item, enc) in batch.iter().zip(&encoded) {
            if let (Some(r), Some(rc)) = (item.run, enc.run_created.as_deref()) {
                insert_agent_run_on(&tx, r, rc)?;
            }
            let mut bb_entries = Vec::with_capacity(item.bb_directives.len());
            for ((key, value, author), (_, value_json, _)) in
                item.bb_directives.iter().zip(&enc.bb_encoded)
            {
                let next_version =
                    upsert_blackboard_on(&tx, mission_id, key, value_json, author, &now_str)?;
                bb_entries.push(BlackboardEntry {
                    mission_id: mission_id.to_string(),
                    key: key.clone(),
                    value: value.clone(),
                    author: author.clone(),
                    version: next_version,
                    updated_at: now,
                });
            }
            for (msg, created) in item.messages.iter().zip(&enc.msg_times) {
                insert_message_on(&tx, msg, created)?;
            }
            if update_task_finish_on(
                &tx,
                item.task,
                enc.started.as_deref(),
                enc.completed.as_deref(),
            )? == 0
            {
                let deps = serde_json::to_string(&item.task.depends_on)?;
                let created = item.task.created_at.to_rfc3339();
                upsert_task_on(
                    &tx,
                    item.task,
                    &deps,
                    &created,
                    enc.started.as_deref(),
                    enc.completed.as_deref(),
                )?;
            }
            for entry in &bb_entries {
                let ev = crate::blackboard::Blackboard::build_blackboard_event(mission_id, entry);
                insert_event_on(&tx, &ev)?;
            }
            for ev in item.events {
                insert_event_on(&tx, ev)?;
            }
            all_bb.push(bb_entries);
        }

        tx.commit()?;
        pending.written();
        if any_bb_or_msg {
            for item in batch {
                self.note_messages(item.messages);
            }
            self.bump_blackboard_gen();
        }
        Ok(all_bb)
    }

    pub fn list_tasks(&self, mission_id: &str) -> Result<Vec<TaskNode>> {
        let conn = self.inner.conn.lock();
        list_tasks_on(&conn, mission_id)
    }

    pub fn get_task(&self, task_id: &str) -> Result<TaskNode> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {TASK_COLS} FROM tasks WHERE id = ?1"
        ))?;
        stmt.query_row(params![task_id], row_to_task)
            .optional()?
            .ok_or_else(|| LegatusError::NotFound(format!("task '{task_id}'")))
    }

    pub fn insert_agent_run(&self, run: &AgentRun) -> Result<()> {
        let created_at = run.created_at.to_rfc3339();
        let conn = self.inner.conn.lock();
        insert_agent_run_on(&conn, run, &created_at)
    }

    pub fn list_agent_runs(&self, mission_id: &str) -> Result<Vec<AgentRun>> {
        let conn = self.inner.conn.lock();
        list_agent_runs_on(&conn, mission_id)
    }

    pub fn upsert_blackboard(
        &self,
        mission_id: &str,
        key: &str,
        value: &Value,
        author: &str,
    ) -> Result<BlackboardEntry> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let value_json = json_to_string(value)?;
        let conn = self.inner.conn.lock();
        let next_version =
            upsert_blackboard_on(&conn, mission_id, key, &value_json, author, &now_str)?;
        self.bump_blackboard_gen();

        Ok(BlackboardEntry {
            mission_id: mission_id.to_string(),
            key: key.to_string(),
            value: value.clone(),
            author: author.to_string(),
            version: next_version,
            updated_at: now,
        })
    }

    pub fn list_blackboard(&self, mission_id: &str) -> Result<Vec<BlackboardEntry>> {
        let conn = self.inner.conn.lock();
        list_blackboard_on(&conn, mission_id)
    }

    pub fn insert_message(&self, msg: &AgentMessage) -> Result<()> {
        let created_at = msg.created_at.to_rfc3339();
        let conn = self.inner.conn.lock();
        insert_message_on(&conn, msg, &created_at)?;
        if msg.recipient != "*" {
            self.inner.has_directed_msg.store(true, Ordering::Release);
        }
        self.bump_blackboard_gen();
        Ok(())
    }

    pub fn list_messages(&self, mission_id: &str) -> Result<Vec<AgentMessage>> {
        let conn = self.inner.conn.lock();
        list_messages_on(&conn, mission_id)
    }

    /// Fetch blackboard entries and up to the latest 12 messages relevant to `agent_name` under one lock.
    pub fn list_blackboard_context(
        &self,
        mission_id: &str,
        agent_name: &str,
    ) -> Result<(Vec<BlackboardEntry>, Vec<AgentMessage>)> {
        let conn = self.inner.conn.lock();
        let entries = list_blackboard_on(&conn, mission_id)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, mission_id, sender, recipient, topic, content, created_at
             FROM messages
             WHERE mission_id = ?1 AND (recipient = '*' OR lower(recipient) = lower(?2))
             ORDER BY created_at DESC, rowid DESC
             LIMIT 12",
        )?;
        let rows = stmt.query_map(params![mission_id, agent_name], |r| {
            let created_str: String = r.get(6)?;
            Ok(AgentMessage {
                id: r.get(0)?,
                mission_id: r.get(1)?,
                sender: r.get(2)?,
                recipient: r.get(3)?,
                topic: r.get(4)?,
                content: r.get(5)?,
                created_at: parse_dt(&created_str),
            })
        })?;
        let mut messages: Vec<AgentMessage> = rows.collect::<rusqlite::Result<_>>()?;
        messages.reverse();
        Ok((entries, messages))
    }

    pub fn insert_event(&self, event: &SwarmEvent) -> Result<()> {
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        if pending.is_empty() {
            insert_event_on(&conn, event)
        } else {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for ev in pending.iter() {
                insert_event_on(&tx, ev)?;
            }
            insert_event_on(&tx, event)?;
            tx.commit()?;
            pending.written();
            Ok(())
        }
    }

    pub fn list_events(&self, mission_id: &str, limit: usize) -> Result<Vec<SwarmEvent>> {
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        if !pending.is_empty() {
            write_events_tx(&mut conn, &pending)?;
            pending.written();
        }
        list_events_on(&conn, mission_id, limit, false)
    }

    /// Load only the events that affect the campaign log (`legatus report --full`), skipping
    /// high-volume tool-call and internal log events that are never shown in campaign reports.
    pub fn list_log_events(&self, mission_id: &str, limit: usize) -> Result<Vec<SwarmEvent>> {
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        if !pending.is_empty() {
            write_events_tx(&mut conn, &pending)?;
            pending.written();
        }
        list_events_on(&conn, mission_id, limit, true)
    }

    /// Atomically load a campaign's missions, tasks, and events under ONE connection lock
    /// (after flushing buffered events), preventing TOCTOU skew between tasks and events.
    pub fn load_campaign_missions_snapshot(
        &self,
        campaign_id: &str,
        event_limit: usize,
        log_only: bool,
    ) -> Result<Vec<MissionSnapshot>> {
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        if !pending.is_empty() {
            write_events_tx(&mut conn, &pending)?;
            pending.written();
        }
        let missions: Vec<Mission> = {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {MISSION_COLS} FROM missions WHERE id = ?1 OR {CAMPAIGN_ID} = ?1 ORDER BY created_at, rowid"
            ))?;
            let rows = stmt.query_map(params![campaign_id], row_to_mission)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut out = Vec::with_capacity(missions.len());
        for mission in missions {
            let tasks = list_tasks_on(&conn, &mission.id)?;
            let events = list_events_on(&conn, &mission.id, event_limit, log_only)?;
            out.push((mission, tasks, events));
        }
        Ok(out)
    }

    /// Atomically load a board's full detail and events under ONE connection lock.
    pub fn load_board_campaign_snapshot(
        &self,
        board_id: &str,
        event_limit: usize,
        log_only: bool,
    ) -> Result<(BoardDetail, Vec<SwarmEvent>)> {
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        if !pending.is_empty() {
            write_events_tx(&mut conn, &pending)?;
            pending.written();
        }
        let board = get_board_on(&conn, board_id)?;
        let agents = list_board_agents_on(&conn, board_id)?;
        let messages = list_board_messages_on(&conn, board_id, 0, 1000)?;
        let events = list_events_on(&conn, board_id, event_limit, log_only)?;
        Ok((
            BoardDetail {
                board,
                agents,
                messages,
            },
            events,
        ))
    }

    pub fn get_mission_detail(&self, mission_id: &str) -> Result<MissionDetail> {
        let conn = self.inner.conn.lock();
        let mission = get_mission_on(&conn, mission_id)?;
        let tasks = list_tasks_on(&conn, mission_id)?;
        let runs = list_agent_runs_on(&conn, mission_id)?;
        let blackboard = list_blackboard_on(&conn, mission_id)?;
        let messages = list_messages_on(&conn, mission_id)?;
        Ok(MissionDetail {
            mission,
            tasks,
            runs,
            blackboard,
            messages,
        })
    }

    pub fn get_system_stats(&self) -> Result<SystemStats> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT total_missions, running_missions, completed_missions, failed_missions,
                    total_tasks, completed_tasks, total_agent_runs,
                    total_input_tokens, total_output_tokens
             FROM system_stats_cache WHERE id = 1",
        )?;
        Ok(stmt.query_row([], |r| {
            Ok(SystemStats {
                total_missions: r.get::<_, i64>(0)?.max(0) as u64,
                running_missions: r.get::<_, i64>(1)?.max(0) as u64,
                completed_missions: r.get::<_, i64>(2)?.max(0) as u64,
                failed_missions: r.get::<_, i64>(3)?.max(0) as u64,
                total_tasks: r.get::<_, i64>(4)?.max(0) as u64,
                completed_tasks: r.get::<_, i64>(5)?.max(0) as u64,
                total_agent_runs: r.get::<_, i64>(6)?.max(0) as u64,
                total_input_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                total_output_tokens: r.get::<_, i64>(8)?.max(0) as u64,
            })
        })?)
    }

    // -----------------------------------------------------------------------
    // Swarm Message Board Persistence
    // -----------------------------------------------------------------------

    pub fn insert_board(&self, b: &SwarmBoard) -> Result<()> {
        let created_at = b.created_at.to_rfc3339();
        let updated_at = b.updated_at.to_rfc3339();
        let conn = self.inner.conn.lock();
        insert_board_on(&conn, b, &created_at, &updated_at)
    }

    /// Create a board, enlist all initial agents, and persist initial events in ONE SQLite tx.
    pub fn create_board_batch(
        &self,
        b: &SwarmBoard,
        agents: &[BoardAgent],
        events: &[SwarmEvent],
    ) -> Result<()> {
        let board_created = b.created_at.to_rfc3339();
        let board_updated = b.updated_at.to_rfc3339();
        let agent_times: Vec<(String, Option<String>)> = agents
            .iter()
            .map(|a| (a.created_at.to_rfc3339(), a.last_active_at.map(|d| d.to_rfc3339())))
            .collect();
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        insert_board_on(&tx, b, &board_created, &board_updated)?;
        for (a, (created, active)) in agents.iter().zip(&agent_times) {
            upsert_board_agent_on(&tx, a, created, active.as_deref())?;
        }
        for ev in pending.iter() {
            insert_event_on(&tx, ev)?;
        }
        for ev in events {
            insert_event_on(&tx, ev)?;
        }
        tx.commit()?;
        pending.written();
        Ok(())
    }

    pub fn get_board(&self, board_id: &str) -> Result<SwarmBoard> {
        let conn = self.inner.conn.lock();
        get_board_on(&conn, board_id)
    }

    /// Returns any non-zero legacy `max_budget_usd` stored on a board created before
    /// spending limits were removed, so callers can fail closed rather than run uncapped.
    pub fn board_legacy_budget_usd(&self, board_id: &str) -> Result<Option<f64>> {
        let conn = self.inner.conn.lock();
        let mut stmt =
            conn.prepare_cached("SELECT max_budget_usd FROM boards WHERE id = ?1")?;
        let limit: Option<f64> = stmt
            .query_row(params![board_id], |r| r.get(0))
            .optional()?;
        Ok(limit.filter(|v| !v.is_finite() || *v != 0.0))
    }

    /// Fetch a board together with its legacy budget limit in a single query.
    pub fn get_board_with_legacy_budget(&self, board_id: &str) -> Result<(SwarmBoard, Option<f64>)> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {BOARD_COLS}, max_budget_usd FROM boards WHERE id = ?1"
        ))?;
        stmt.query_row(params![board_id], |r| {
            let board = row_to_board(r)?;
            let limit: f64 = r.get(16)?;
            Ok((board, (!limit.is_finite() || limit != 0.0).then_some(limit)))
        })
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("board '{board_id}'")))
    }

    pub fn list_boards(&self, limit: usize, offset: usize) -> Result<Vec<SwarmBoard>> {
        let conn = self.inner.conn.lock();
        list_boards_on(&conn, limit, offset)
    }

    pub fn update_board_status(&self, board_id: &str, status: BoardStatus) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "UPDATE boards SET status = ?1, updated_at = ?2 WHERE id = ?3",
        )?;
        stmt.execute(params![status.as_str(), now, board_id])?;
        Ok(())
    }

    /// Stop a board and all its agents in one transaction, returning the updated board.
    pub fn stop_board_tx(&self, board_id: &str, event: Option<&SwarmEvent>) -> Result<SwarmBoard> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let _ = get_board_on(&tx, board_id)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE boards SET status = 'stopped', updated_at = ?1 WHERE id = ?2",
            )?;
            stmt.execute(params![now, board_id])?;
        }
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE board_agents SET state = 'stopped', last_active_at = ?1 WHERE board_id = ?2",
            )?;
            stmt.execute(params![now, board_id])?;
        }
        for ev in pending.iter() {
            insert_event_on(&tx, ev)?;
        }
        if let Some(ev) = event {
            insert_event_on(&tx, ev)?;
        }
        let board = get_board_on(&tx, board_id)?;
        tx.commit()?;
        pending.written();
        Ok(board)
    }

    pub fn upsert_board_agent(&self, a: &BoardAgent) -> Result<()> {
        let created_at = a.created_at.to_rfc3339();
        let last_active_at = a.last_active_at.map(|d| d.to_rfc3339());
        let conn = self.inner.conn.lock();
        upsert_board_agent_on(&conn, a, &created_at, last_active_at.as_deref())
    }

    pub fn get_board_agent(&self, board_id: &str, handle: &str) -> Result<BoardAgent> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {BOARD_AGENT_COLS} FROM board_agents WHERE board_id = ?1 AND handle = ?2"
        ))?;
        stmt.query_row(params![board_id, handle], row_to_board_agent)
            .optional()?
            .ok_or_else(|| {
                LegatusError::NotFound(format!("agent '@{handle}' on board '{board_id}'"))
            })
    }

    pub fn list_board_agents(&self, board_id: &str) -> Result<Vec<BoardAgent>> {
        let conn = self.inner.conn.lock();
        list_board_agents_on(&conn, board_id)
    }

    pub fn update_board_agent_state(
        &self,
        board_id: &str,
        handle: &str,
        state: BoardAgentState,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "UPDATE board_agents SET state = ?1, last_active_at = ?2 WHERE board_id = ?3 AND handle = ?4",
        )?;
        stmt.execute(params![state.as_str(), now, board_id, handle])?;
        Ok(())
    }

    /// Load board, agent, and up to 200 unread messages for a wakeup cycle under ONE lock.
    pub fn load_board_turn_unread(
        &self,
        board_id: &str,
        handle: &str,
    ) -> Result<(SwarmBoard, BoardAgent, Vec<BoardMessage>, u64)> {
        let conn = self.inner.conn.lock();
        let board = get_board_on(&conn, board_id)?;
        let agent = {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {BOARD_AGENT_COLS} FROM board_agents WHERE board_id = ?1 AND handle = ?2"
            ))?;
            stmt.query_row(params![board_id, handle], row_to_board_agent)
                .optional()?
                .ok_or_else(|| {
                    LegatusError::NotFound(format!("agent '@{handle}' on board '{board_id}'"))
                })?
        };
        if board.status != BoardStatus::Active
            || board.message_count >= board.max_messages
            || matches!(agent.state, BoardAgentState::Paused | BoardAgentState::Stopped)
        {
            let seen = agent.last_seen_seq;
            return Ok((board, agent, Vec::new(), seen));
        }
        let mut seen = agent.last_seen_seq;
        let mut unread = Vec::new();
        loop {
            let batch = list_board_messages_on(&conn, board_id, seen, 200)?;
            let full = batch.len() == 200;
            if let Some(last) = batch.last() {
                seen = last.seq;
            }
            for m in batch {
                if m.sender != handle {
                    unread.push(m);
                }
            }
            if !full || unread.len() >= 200 {
                break;
            }
        }
        Ok((board, agent, unread, seen))
    }

    /// Mark an agent `working` and return the board roster under ONE lock.
    pub fn begin_board_agent_turn(
        &self,
        board_id: &str,
        handle: &str,
    ) -> Result<Vec<BoardAgent>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.inner.conn.lock();
        {
            let mut stmt = conn.prepare_cached(
                "UPDATE board_agents SET state = 'working', last_active_at = ?1 WHERE board_id = ?2 AND handle = ?3",
            )?;
            stmt.execute(params![now, board_id, handle])?;
        }
        list_board_agents_on(&conn, board_id)
    }

    /// Transition an agent out of `working` under ONE lock. Returns the state to announce
    /// (`Waiting` if it was working, `Stopped` if stopped mid-turn), or `None` otherwise.
    pub fn finish_board_agent_work(
        &self,
        board_id: &str,
        handle: &str,
    ) -> Result<Option<BoardAgentState>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.inner.conn.lock();
        let current: Option<String> = {
            let mut stmt = conn.prepare_cached(
                "SELECT state FROM board_agents WHERE board_id = ?1 AND handle = ?2",
            )?;
            stmt.query_row(params![board_id, handle], |r| r.get(0)).optional()?
        };
        let next = match current.as_deref().map(BoardAgentState::from_str_lossy) {
            Some(BoardAgentState::Working) => BoardAgentState::Waiting,
            Some(BoardAgentState::Stopped) => BoardAgentState::Stopped,
            _ => return Ok(None),
        };
        let mut stmt = conn.prepare_cached(
            "UPDATE board_agents SET state = ?1, last_active_at = ?2 WHERE board_id = ?3 AND handle = ?4",
        )?;
        stmt.execute(params![next.as_str(), now, board_id, handle])?;
        Ok(Some(next))
    }

    pub fn increment_agent_received(&self, board_id: &str, handle: &str) -> Result<()> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "UPDATE board_agents SET messages_received = messages_received + 1 WHERE board_id = ?1 AND handle = ?2",
        )?;
        stmt.execute(params![board_id, handle])?;
        Ok(())
    }

    pub fn increment_agents_received_batch(&self, board_id: &str, handles: &[&str]) -> Result<()> {
        if handles.is_empty() {
            return Ok(());
        }
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE board_agents SET messages_received = messages_received + 1 WHERE board_id = ?1 AND handle = ?2",
            )?;
            for handle in handles {
                stmt.execute(params![board_id, handle])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Advance an agent's read watermark without changing session or stats.
    pub fn advance_board_agent_seq(&self, board_id: &str, handle: &str, seq: u64) -> Result<()> {
        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare_cached(
            "UPDATE board_agents SET last_seen_seq = MAX(last_seen_seq, ?1)
             WHERE board_id = ?2 AND handle = ?3",
        )?;
        stmt.execute(params![seq as i64, board_id, handle])?;
        Ok(())
    }

    /// A turn that was broken off: keep its session, and do not ask for the same again.
    pub fn end_board_agent_turn_early(
        &self,
        board_id: &str,
        handle: &str,
        last_seen_seq: u64,
        session: Option<(&str, &str)>,
    ) -> Result<()> {
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE board_agents SET last_seen_seq = MAX(last_seen_seq, ?1)
                 WHERE board_id = ?2 AND handle = ?3",
            )?;
            stmt.execute(params![last_seen_seq as i64, board_id, handle])?;
        }
        if let Some((provider, session_id)) = session {
            let mut stmt = tx.prepare_cached(
                "UPDATE board_agents SET last_provider = ?1, session_id = ?2
                 WHERE board_id = ?3 AND handle = ?4",
            )?;
            stmt.execute(params![provider, session_id, board_id, handle])?;
        }
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_board_agent_turn(
        &self,
        board_id: &str,
        handle: &str,
        session_id: Option<&str>,
        provider: &str,
        model: &str,
        last_seen_seq: u64,
        usage: &UsageStats,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        record_board_agent_turn_on(
            &tx,
            board_id,
            handle,
            session_id,
            provider,
            model,
            last_seen_seq,
            usage,
            &now,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Post a board message, enforce legacy budget check if requested, determine & increment
    /// wakeable `@mentioned` agents, and flush buffered + `BoardMessagePosted` events in ONE tx.
    pub fn post_board_message_tx(
        &self,
        msg: BoardMessage,
        check_legacy_budget: bool,
    ) -> Result<PostedBoardMessage> {
        let mentions_json = serde_json::to_string(&msg.mentions)?;
        let created_at = msg.created_at.to_rfc3339();
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let res = post_board_message_in_tx(
            &tx,
            msg,
            &mentions_json,
            &created_at,
            check_legacy_budget,
            &pending,
        )?;
        tx.commit()?;
        pending.written();
        Ok(res)
    }

    /// Record an agent's completed board turn AND post its reply message + wakeup counters +
    /// events in ONE SQLite transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn record_board_turn_and_post_tx(
        &self,
        board_id: &str,
        handle: &str,
        session_id: Option<&str>,
        provider: &str,
        model: &str,
        last_seen_seq: u64,
        turn_usage: &UsageStats,
        reply: Option<BoardMessage>,
    ) -> Result<Option<PostedBoardMessage>> {
        let now = Utc::now().to_rfc3339();
        let reply_enc = reply
            .map(|m| {
                let mentions_json = serde_json::to_string(&m.mentions)?;
                let created_at = m.created_at.to_rfc3339();
                Ok::<_, LegatusError>((m, mentions_json, created_at))
            })
            .transpose()?;
        let mut conn = self.inner.conn.lock();
        let pending = self.drain_pending();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        record_board_agent_turn_on(
            &tx,
            board_id,
            handle,
            session_id,
            provider,
            model,
            last_seen_seq,
            turn_usage,
            &now,
        )?;
        let posted = if let Some((msg, mentions_json, created_at)) = reply_enc {
            Some(post_board_message_in_tx(
                &tx,
                msg,
                &mentions_json,
                &created_at,
                false,
                &pending,
            )?)
        } else {
            for ev in pending.iter() {
                insert_event_on(&tx, ev)?;
            }
            None
        };
        tx.commit()?;
        pending.written();
        Ok(posted)
    }

    pub fn insert_board_message(&self, msg: BoardMessage) -> Result<BoardMessage> {
        let mentions_json = serde_json::to_string(&msg.mentions)?;
        let created_at = msg.created_at.to_rfc3339();
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let saved = insert_board_message_on(&tx, msg, &mentions_json, &created_at)?;
        tx.commit()?;
        Ok(saved)
    }

    pub fn list_board_messages(
        &self,
        board_id: &str,
        since_seq: u64,
        limit: usize,
    ) -> Result<Vec<BoardMessage>> {
        let conn = self.inner.conn.lock();
        list_board_messages_on(&conn, board_id, since_seq, limit)
    }

    pub fn get_board_detail(&self, board_id: &str) -> Result<BoardDetail> {
        let conn = self.inner.conn.lock();
        let board = get_board_on(&conn, board_id)?;
        let agents = list_board_agents_on(&conn, board_id)?;
        let messages = list_board_messages_on(&conn, board_id, 0, 1000)?;
        Ok(BoardDetail {
            board,
            agents,
            messages,
        })
    }

    /// Build a live Replit-style swarm communication graph across all boards (or a single board)
    /// using slim column projections and the trigger-maintained `board_edges` table.
    pub fn build_swarm_graph(&self, board_filter: Option<&str>) -> Result<SwarmGraph> {
        let conn = self.inner.conn.lock();
        struct SlimBoard {
            id: String,
            name: String,
            department: String,
            status: BoardStatus,
            message_count: u64,
        }
        let boards: Vec<SlimBoard> = if let Some(bid) = board_filter {
            let mut stmt = conn.prepare_cached(
                "SELECT id, name, department, status, message_count FROM boards WHERE id = ?1",
            )?;
            let board = stmt
                .query_row(params![bid], |r| {
                    let status_str = row_str(r, 3)?;
                    Ok(SlimBoard {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        department: r.get(2)?,
                        status: BoardStatus::from_str_lossy(status_str),
                        message_count: r.get::<_, i64>(4)? as u64,
                    })
                })
                .optional()?
                .ok_or_else(|| LegatusError::NotFound(format!("board '{bid}'")))?;
            vec![board]
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, name, department, status, message_count
                 FROM boards ORDER BY updated_at DESC LIMIT 500",
            )?;
            let rows = stmt.query_map([], |r| {
                let status_str = row_str(r, 3)?;
                Ok(SlimBoard {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    department: r.get(2)?,
                    status: BoardStatus::from_str_lossy(status_str),
                    message_count: r.get::<_, i64>(4)? as u64,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if boards.is_empty() {
            return Ok(SwarmGraph {
                boards: Vec::new(),
                agents: Vec::new(),
                edges: Vec::new(),
                departments: Vec::new(),
                totals: GraphTotals {
                    total_boards: 0,
                    total_agents: 0,
                    working_agents: 0,
                    waiting_agents: 0,
                    total_messages: 0,
                    total_edges: 0,
                },
            });
        }

        let board_index: HashMap<&str, usize> = boards
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id.as_str(), i))
            .collect();

        // Bulk-load only the 10 columns needed for `GraphAgentNode`, skipping timestamps & prompts.
        let mut agents_by_board: Vec<Vec<GraphAgentNode>> =
            (0..boards.len()).map(|_| Vec::new()).collect();
        let decode_agent = |r: &rusqlite::Row<'_>| -> rusqlite::Result<GraphAgentNode> {
            let state_str = row_str(r, 7)?;
            Ok(GraphAgentNode {
                id: r.get(0)?,
                board_id: r.get(1)?,
                handle: r.get(2)?,
                role: r.get(3)?,
                department: r.get(4)?,
                route: r.get(5)?,
                provider: r.get(6)?,
                state: BoardAgentState::from_str_lossy(state_str),
                messages_sent: r.get::<_, i64>(8)? as u64,
                messages_received: r.get::<_, i64>(9)? as u64,
            })
        };
        if let Some(bid) = board_filter {
            let mut stmt = conn.prepare_cached(
                "SELECT id, board_id, handle, role, department, route, last_provider,
                        state, messages_sent, messages_received
                 FROM board_agents WHERE board_id = ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![bid], decode_agent)?;
            for r in rows {
                agents_by_board[0].push(r?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, board_id, handle, role, department, route, last_provider,
                        state, messages_sent, messages_received
                 FROM board_agents ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map([], decode_agent)?;
            for r in rows {
                let agent = r?;
                if let Some(&idx) = board_index.get(agent.board_id.as_str()) {
                    agents_by_board[idx].push(agent);
                }
            }
        }

        let total_agents_est: usize = agents_by_board.iter().map(Vec::len).sum();
        let mut board_nodes = Vec::with_capacity(boards.len());
        let mut agent_nodes = Vec::with_capacity(total_agents_est);
        let mut known_handles: Vec<Vec<String>> = Vec::with_capacity(boards.len());
        let mut dept_map: BTreeMap<String, DepartmentSummary> = BTreeMap::new();
        let mut total_working = 0usize;
        let mut total_waiting = 0usize;
        let mut total_messages = 0u64;

        for (idx, b) in boards.iter().enumerate() {
            let agents = std::mem::take(&mut agents_by_board[idx]);
            let agent_count = agents.len();
            let mut working_in_board = 0usize;
            let mut waiting_in_board = 0usize;
            let mut handles = Vec::with_capacity(agent_count);
            for a in agents {
                match a.state {
                    BoardAgentState::Working => working_in_board += 1,
                    BoardAgentState::Waiting => waiting_in_board += 1,
                    _ => {}
                }
                handles.push(a.handle.clone());
                agent_nodes.push(a);
            }
            known_handles.push(handles);
            total_working += working_in_board;
            total_waiting += waiting_in_board;
            total_messages += b.message_count;

            board_nodes.push(GraphBoardNode {
                id: b.id.clone(),
                name: b.name.clone(),
                department: b.department.clone(),
                status: b.status,
                agent_count,
                working_agents: working_in_board,
                message_count: b.message_count,
            });

            let dept = dept_map
                .entry(b.department.clone())
                .or_insert_with(|| DepartmentSummary {
                    department: b.department.clone(),
                    board_count: 0,
                    agent_count: 0,
                    message_count: 0,
                });
            dept.board_count += 1;
            dept.agent_count += agent_count;
            dept.message_count += b.message_count;
        }

        // Stream pre-aggregated edges in PRIMARY KEY order `(board_id, source, target)`.
        // Boards without `@all` emit directly in sorted order with zero HashMap/sort overhead;
        // boards containing `@all` merge only that board's rows in a tiny local BTreeMap.
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut cur_bidx: Option<usize> = None;
        let mut cur_raw: Vec<(String, String, u64, DateTime<Utc>)> = Vec::new();
        let mut cur_has_all = false;

        let flush_board_edges = |bidx: usize,
                                 raw: &mut Vec<(String, String, u64, DateTime<Utc>)>,
                                 has_all: &mut bool,
                                 out: &mut Vec<GraphEdge>| {
            let bid = &boards[bidx].id;
            if !*has_all {
                out.reserve(raw.len());
                for (source, target, weight, last_message_at) in raw.drain(..) {
                    if target != source {
                        out.push(GraphEdge {
                            board_id: bid.clone(),
                            source,
                            target,
                            weight,
                            last_message_at,
                        });
                    }
                }
            } else {
                let mut merged: BTreeMap<(String, String), (u64, DateTime<Utc>)> = BTreeMap::new();
                let handles = &known_handles[bidx];
                for (source, target, weight, ts) in raw.drain(..) {
                    if target == "all" {
                        for h in handles {
                            if h != &source {
                                merged
                                    .entry((source.clone(), h.clone()))
                                    .and_modify(|e| {
                                        e.0 += weight;
                                        if ts > e.1 {
                                            e.1 = ts;
                                        }
                                    })
                                    .or_insert((weight, ts));
                            }
                        }
                    } else if target != source {
                        merged
                            .entry((source, target))
                            .and_modify(|e| {
                                e.0 += weight;
                                if ts > e.1 {
                                    e.1 = ts;
                                }
                            })
                            .or_insert((weight, ts));
                    }
                }
                out.reserve(merged.len());
                for ((source, target), (weight, last_message_at)) in merged {
                    out.push(GraphEdge {
                        board_id: bid.clone(),
                        source,
                        target,
                        weight,
                        last_message_at,
                    });
                }
            }
            *has_all = false;
        };

        let mut handle_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
            let board_id = row_str(r, 0)?;
            let Some(&bidx) = board_index.get(board_id) else {
                return Ok(());
            };
            if cur_bidx != Some(bidx) {
                if let Some(prev) = cur_bidx {
                    flush_board_edges(prev, &mut cur_raw, &mut cur_has_all, &mut edges);
                }
                cur_bidx = Some(bidx);
            }
            let source = row_str(r, 1)?;
            let target = row_str(r, 2)?;
            let weight = r.get::<_, i64>(3)? as u64;
            let ts = parse_dt(row_str(r, 4)?);
            if target == "all" {
                cur_has_all = true;
            }
            cur_raw.push((source.to_string(), target.to_string(), weight, ts));
            Ok(())
        };

        if let Some(bid) = board_filter {
            let mut stmt = conn.prepare_cached(
                "SELECT board_id, source, target, weight, last_message_at
                 FROM board_edges WHERE board_id = ?1
                 ORDER BY board_id, source, target",
            )?;
            let mut rows = stmt.query(params![bid])?;
            while let Some(r) = rows.next()? {
                handle_row(r)?;
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT board_id, source, target, weight, last_message_at
                 FROM board_edges
                 ORDER BY board_id, source, target",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                handle_row(r)?;
            }
        }
        if let Some(prev) = cur_bidx {
            flush_board_edges(prev, &mut cur_raw, &mut cur_has_all, &mut edges);
        }

        let totals = GraphTotals {
            total_boards: board_nodes.len(),
            total_agents: agent_nodes.len(),
            working_agents: total_working,
            waiting_agents: total_waiting,
            total_messages,
            total_edges: edges.len(),
        };

        Ok(SwarmGraph {
            boards: board_nodes,
            agents: agent_nodes,
            edges,
            departments: dept_map.into_values().collect(),
            totals,
        })
    }
}

/// Why something ended that nobody recalled.
pub const CLOSED: &str = "Legatus was closed before this finished.";

/// The campaign a mission belongs to. The first mission of one gives it its id.
pub fn campaign_of(mission: &Mission) -> &str {
    mission
        .config_json
        .pointer("/metadata/campaign")
        .and_then(Value::as_str)
        .unwrap_or(&mission.id)
}

/// Tightest valid UTF-8 string strictly greater than every string starting with `prefix`.
/// Used to turn prefix lookups into `O(log N)` primary-key B-tree range seeks.
fn next_utf8_prefix(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(c) = chars.pop() {
        let next = match c as u32 {
            0xD7FF => Some('\u{E000}'),
            code if code < char::MAX as u32 => char::from_u32(code + 1),
            _ => None,
        };
        if let Some(ch) = next {
            chars.push(ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn resolve_id_on(conn: &Connection, table: &str, newest: &str, prefix: &str) -> Result<String> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err(LegatusError::Validation("id prefix cannot be empty".into()));
    }
    let ids: Vec<String> = if prefix == "last" {
        let mut stmt =
            conn.prepare_cached(&format!("SELECT id FROM {table} ORDER BY {newest} DESC LIMIT 1"))?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    } else if let Some(upper) = next_utf8_prefix(prefix) {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id FROM {table} WHERE id >= ?1 AND id < ?2 LIMIT 2"
        ))?;
        stmt.query_map(params![prefix, upper], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    } else {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id FROM {table} WHERE id >= ?1 LIMIT 2"
        ))?;
        stmt.query_map(params![prefix], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    match ids.as_slice() {
        [id] => Ok(id.clone()),
        [] if prefix == "last" => {
            Err(LegatusError::NotFound("nothing has been started yet".into()))
        }
        [] => Err(LegatusError::NotFound(format!(
            "nothing has an id starting with '{prefix}'"
        ))),
        _ => Err(LegatusError::Validation(format!(
            "more than one id starts with '{prefix}'"
        ))),
    }
}

/// Mark what a closed Legatus left behind, so nothing looks busy forever.
/// Uses the three partial indexes to skip opening a write transaction when nothing is open.
fn close_unfinished_work(conn: &Connection) -> Result<()> {
    let any_open: i32 = conn.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM missions WHERE status NOT IN ('completed', 'partial', 'failed', 'cancelled'))
            OR EXISTS(SELECT 1 FROM tasks WHERE status NOT IN ('completed', 'failed', 'skipped', 'cancelled'))
            OR EXISTS(SELECT 1 FROM board_agents WHERE state = 'working')",
        [],
        |r| r.get(0),
    )?;
    if any_open == 0 {
        return Ok(());
    }
    let now = Utc::now().to_rfc3339();
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = (|| -> rusqlite::Result<()> {
        conn.execute(
            "UPDATE missions SET status = 'cancelled', error = ?1, completed_at = ?2
             WHERE status NOT IN ('completed', 'partial', 'failed', 'cancelled')",
            params![CLOSED, now],
        )?;
        conn.execute(
            "UPDATE tasks SET status = 'cancelled', error = ?1, completed_at = ?2
             WHERE status NOT IN ('completed', 'failed', 'skipped', 'cancelled')",
            params![CLOSED, now],
        )?;
        conn.execute("UPDATE board_agents SET state = 'waiting' WHERE state = 'working'", [])?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err.into())
        }
    }
}

fn board_summaries_on(conn: &Connection, list: CampaignList) -> Result<Vec<CampaignSummary>> {
    let sql = match list {
        CampaignList::Recent(_) => format!(
            r#"
            SELECT {BOARD_COLS_B},
                (SELECT COUNT(*) FROM board_agents a WHERE a.board_id = b.id) AS agents,
                (SELECT COUNT(*) FROM board_agents a WHERE a.board_id = b.id AND a.state = 'working') AS working,
                (SELECT COUNT(*) FROM board_messages m WHERE m.board_id = b.id AND m.sender_kind = 'human') AS orders
            FROM boards b ORDER BY b.updated_at DESC LIMIT ?1
            "#
        ),
        CampaignList::Running => format!(
            r#"
            SELECT {BOARD_COLS_B},
                (SELECT COUNT(*) FROM board_agents a WHERE a.board_id = b.id) AS agents,
                (SELECT COUNT(*) FROM board_agents a WHERE a.board_id = b.id AND a.state = 'working') AS working,
                (SELECT COUNT(*) FROM board_messages m WHERE m.board_id = b.id AND m.sender_kind = 'human') AS orders
            FROM boards b
            WHERE b.id IN (SELECT board_id FROM board_agents WHERE state = 'working')
            ORDER BY b.updated_at DESC LIMIT ?1
            "#
        ),
    };
    let mut boards = conn.prepare_cached(&sql)?;
    let rows = boards.query_map(params![list.sql_limit()], |r| {
        let board = row_to_board(r)?;
        Ok(CampaignSummary {
            latest: board.id.clone(),
            id: board.id,
            is_board: true,
            title: board.name,
            topology: None,
            status: board.status.as_str().to_string(),
            working_dir: board.working_dir,
            agents: r.get::<_, i64>(16)? as usize,
            working: r.get::<_, i64>(17)? as usize,
            orders: r.get::<_, i64>(18)? as usize,
            messages: board.message_count,
            tokens: board.usage.input_tokens + board.usage.output_tokens,
            created_at: board.created_at,
            updated_at: board.updated_at,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn json_to_string(v: &Value) -> Result<String> {
    if v.is_null() {
        return Ok("null".to_string());
    }
    Ok(serde_json::to_string(v)?)
}

fn add_mission_usage_on(conn: &Connection, mission_id: &str, usage: &UsageStats) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
        UPDATE missions
        SET input_tokens = input_tokens + ?1,
            output_tokens = output_tokens + ?2,
            cached_tokens = cached_tokens + ?3,
            num_turns = num_turns + ?4
        WHERE id = ?5
        "#,
    )?;
    stmt.execute(params![
        usage.input_tokens as i64,
        usage.output_tokens as i64,
        usage.cached_tokens as i64,
        usage.num_turns as i64,
        mission_id,
    ])?;
    Ok(())
}

fn upsert_task_on(
    conn: &Connection,
    t: &TaskNode,
    deps_json: &str,
    created_at: &str,
    started_at: Option<&str>,
    completed_at: Option<&str>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO tasks (
            id, mission_id, task_key, title, description, role, route,
            model_override, depends_on_json, verification_criteria, system_prompt,
            working_dir, use_worktree, priority, status, attempts, revisions,
            assigned_provider, assigned_model, session_id, output, critic_feedback,
            error, input_tokens, output_tokens, cached_tokens, num_turns,
            created_at, started_at, completed_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, ?21, ?22,
            ?23, ?24, ?25, ?26, ?27,
            ?28, ?29, ?30
        )
        ON CONFLICT(id) DO UPDATE SET
            working_dir = excluded.working_dir,
            status = excluded.status,
            attempts = excluded.attempts,
            revisions = excluded.revisions,
            assigned_provider = excluded.assigned_provider,
            assigned_model = excluded.assigned_model,
            session_id = excluded.session_id,
            output = excluded.output,
            critic_feedback = excluded.critic_feedback,
            error = excluded.error,
            input_tokens = excluded.input_tokens,
            output_tokens = excluded.output_tokens,
            cached_tokens = excluded.cached_tokens,
            num_turns = excluded.num_turns,
            started_at = excluded.started_at,
            completed_at = excluded.completed_at
        "#,
    )?;
    stmt.execute(params![
        t.id,
        t.mission_id,
        t.key,
        t.title,
        t.description,
        t.role,
        t.route,
        t.model_override,
        deps_json,
        t.verification_criteria,
        t.system_prompt,
        t.working_dir,
        t.use_worktree.map(i32::from),
        t.priority,
        t.status.as_str(),
        t.attempts as i64,
        t.revisions as i64,
        t.assigned_provider,
        t.assigned_model,
        t.session_id,
        t.output,
        t.critic_feedback,
        t.error,
        t.usage.input_tokens as i64,
        t.usage.output_tokens as i64,
        t.usage.cached_tokens as i64,
        t.usage.num_turns as i64,
        created_at,
        started_at,
        completed_at,
    ])?;
    Ok(())
}

fn insert_agent_run_on(conn: &Connection, run: &AgentRun, created_at: &str) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO agent_runs (
            id, mission_id, task_id, agent_name, phase, route, provider, model,
            session_id, status, duration_ms,
            input_tokens, output_tokens, cached_tokens, num_turns,
            output_preview, error, created_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11,
            ?12, ?13, ?14, ?15,
            ?16, ?17, ?18
        )
        "#,
    )?;
    stmt.execute(params![
        run.id,
        run.mission_id,
        run.task_id,
        run.agent_name,
        run.phase,
        run.route,
        run.provider,
        run.model,
        run.session_id,
        run.status,
        run.duration_ms as i64,
        run.usage.input_tokens as i64,
        run.usage.output_tokens as i64,
        run.usage.cached_tokens as i64,
        run.usage.num_turns as i64,
        run.output_preview,
        run.error,
        created_at,
    ])?;
    Ok(())
}

fn insert_message_on(conn: &Connection, msg: &AgentMessage, created_at: &str) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO messages (id, mission_id, sender, recipient, topic, content, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        "#,
    )?;
    stmt.execute(params![
        msg.id,
        msg.mission_id,
        msg.sender,
        msg.recipient,
        msg.topic,
        msg.content,
        created_at,
    ])?;
    Ok(())
}

fn insert_event_on(conn: &Connection, event: &SwarmEvent) -> Result<()> {
    let data_json = if event.data.is_null() {
        std::borrow::Cow::Borrowed("null")
    } else {
        std::borrow::Cow::Owned(serde_json::to_string(&event.data)?)
    };
    let ts = event.timestamp.to_rfc3339();
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO events (id, mission_id, task_id, agent, kind, message, data_json, timestamp)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
    )?;
    stmt.execute(params![
        event.id,
        event.mission_id,
        event.task_id,
        event.agent,
        event.kind.as_str(),
        event.message,
        data_json.as_ref(),
        ts,
    ])?;
    Ok(())
}

fn list_events_on(
    conn: &Connection,
    mission_id: &str,
    limit: usize,
    log_only: bool,
) -> Result<Vec<SwarmEvent>> {
    let sql = if log_only {
        r#"
        SELECT id, mission_id, task_id, agent, kind, message, data_json, timestamp
        FROM events
        WHERE mission_id = ?1
          AND kind NOT IN (
              'agent_tool_use', 'agent_tool_result', 'agent_log',
              'agent_said', 'blackboard_updated', 'agent_message'
          )
        ORDER BY seq ASC
        LIMIT ?2
        "#
    } else {
        r#"
        SELECT id, mission_id, task_id, agent, kind, message, data_json, timestamp
        FROM events
        WHERE mission_id = ?1
        ORDER BY seq ASC
        LIMIT ?2
        "#
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(params![mission_id, limit as i64], |r| {
        let kind_str: String = r.get(4)?;
        let data_str: String = r.get(6)?;
        let ts_str: String = r.get(7)?;
        let data = if data_str == "null" {
            Value::Null
        } else {
            serde_json::from_str(&data_str).unwrap_or(Value::Null)
        };
        Ok(SwarmEvent {
            id: r.get(0)?,
            mission_id: r.get(1)?,
            task_id: r.get(2)?,
            agent: r.get(3)?,
            kind: SwarmEventKind::from_str_lossy(&kind_str),
            message: r.get(5)?,
            data,
            timestamp: parse_dt(&ts_str),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn write_events_tx(conn: &mut Connection, events: &[SwarmEvent]) -> Result<()> {
    if events.len() == 1 {
        return insert_event_on(conn, &events[0]);
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for ev in events {
        insert_event_on(&tx, ev)?;
    }
    tx.commit()?;
    Ok(())
}

fn get_mission_on(conn: &Connection, mission_id: &str) -> Result<Mission> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {MISSION_COLS} FROM missions WHERE id = ?1"
    ))?;
    stmt.query_row(params![mission_id], row_to_mission)
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("mission '{mission_id}'")))
}

fn list_tasks_on(conn: &Connection, mission_id: &str) -> Result<Vec<TaskNode>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {TASK_COLS} FROM tasks WHERE mission_id = ?1 ORDER BY priority DESC, created_at ASC"
    ))?;
    let rows = stmt.query_map(params![mission_id], row_to_task)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn list_agent_runs_on(conn: &Connection, mission_id: &str) -> Result<Vec<AgentRun>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {AGENT_RUN_COLS} FROM agent_runs WHERE mission_id = ?1 ORDER BY created_at ASC"
    ))?;
    let rows = stmt.query_map(params![mission_id], row_to_agent_run)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn list_blackboard_on(conn: &Connection, mission_id: &str) -> Result<Vec<BlackboardEntry>> {
    let mut stmt = conn.prepare_cached(
        "SELECT mission_id, key, value_json, author, version, updated_at
         FROM blackboard WHERE mission_id = ?1 ORDER BY updated_at ASC",
    )?;
    let rows = stmt.query_map(params![mission_id], |r| {
        let value_str: String = r.get(2)?;
        let updated_str: String = r.get(5)?;
        Ok(BlackboardEntry {
            mission_id: r.get(0)?,
            key: r.get(1)?,
            value: serde_json::from_str(&value_str).unwrap_or(Value::String(value_str)),
            author: r.get(3)?,
            version: r.get::<_, i64>(4)? as u64,
            updated_at: parse_dt(&updated_str),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn list_messages_on(conn: &Connection, mission_id: &str) -> Result<Vec<AgentMessage>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, mission_id, sender, recipient, topic, content, created_at
         FROM messages WHERE mission_id = ?1 ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map(params![mission_id], |r| {
        let created_str: String = r.get(6)?;
        Ok(AgentMessage {
            id: r.get(0)?,
            mission_id: r.get(1)?,
            sender: r.get(2)?,
            recipient: r.get(3)?,
            topic: r.get(4)?,
            content: r.get(5)?,
            created_at: parse_dt(&created_str),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn get_board_on(conn: &Connection, board_id: &str) -> Result<SwarmBoard> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BOARD_COLS} FROM boards WHERE id = ?1"
    ))?;
    stmt.query_row(params![board_id], row_to_board)
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("board '{board_id}'")))
}

fn list_boards_on(conn: &Connection, limit: usize, offset: usize) -> Result<Vec<SwarmBoard>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BOARD_COLS} FROM boards ORDER BY updated_at DESC LIMIT ?1 OFFSET ?2"
    ))?;
    let rows = stmt.query_map(params![limit as i64, offset as i64], row_to_board)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn list_board_agents_on(conn: &Connection, board_id: &str) -> Result<Vec<BoardAgent>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BOARD_AGENT_COLS} FROM board_agents WHERE board_id = ?1 ORDER BY created_at ASC"
    ))?;
    let rows = stmt.query_map(params![board_id], row_to_board_agent)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn list_board_messages_on(
    conn: &Connection,
    board_id: &str,
    since_seq: u64,
    limit: usize,
) -> Result<Vec<BoardMessage>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BOARD_MESSAGE_COLS} FROM board_messages
         WHERE board_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3"
    ))?;
    let rows = stmt.query_map(
        params![board_id, since_seq as i64, limit as i64],
        row_to_board_message,
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn insert_board_on(
    conn: &Connection,
    b: &SwarmBoard,
    created_at: &str,
    updated_at: &str,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO boards (
            id, name, department, goal, working_dir, status,
            max_concurrency, max_messages, max_hops, max_budget_usd,
            message_count, input_tokens, output_tokens, cached_tokens, num_turns,
            created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0.0, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
        "#,
    )?;
    stmt.execute(params![
        b.id,
        b.name,
        b.department,
        b.goal,
        b.working_dir,
        b.status.as_str(),
        b.max_concurrency as i64,
        b.max_messages as i64,
        b.max_hops as i64,
        b.message_count as i64,
        b.usage.input_tokens as i64,
        b.usage.output_tokens as i64,
        b.usage.cached_tokens as i64,
        b.usage.num_turns as i64,
        created_at,
        updated_at,
    ])?;
    Ok(())
}

fn upsert_board_agent_on(
    conn: &Connection,
    a: &BoardAgent,
    created_at: &str,
    last_active_at: Option<&str>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO board_agents (
            id, board_id, handle, role, department, route, model_override,
            system_prompt, working_dir, use_worktree, state, session_id,
            last_provider, last_model, last_seen_seq, messages_sent, messages_received,
            input_tokens, output_tokens, cached_tokens, num_turns,
            created_at, last_active_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, ?21,
            ?22, ?23
        )
        ON CONFLICT(board_id, handle) DO UPDATE SET
            role = excluded.role,
            department = excluded.department,
            route = excluded.route,
            model_override = excluded.model_override,
            system_prompt = excluded.system_prompt,
            working_dir = excluded.working_dir,
            use_worktree = excluded.use_worktree,
            state = excluded.state,
            session_id = excluded.session_id,
            last_provider = excluded.last_provider,
            last_model = excluded.last_model,
            last_seen_seq = excluded.last_seen_seq,
            messages_sent = excluded.messages_sent,
            messages_received = excluded.messages_received,
            input_tokens = excluded.input_tokens,
            output_tokens = excluded.output_tokens,
            cached_tokens = excluded.cached_tokens,
            num_turns = excluded.num_turns,
            last_active_at = excluded.last_active_at
        "#,
    )?;
    stmt.execute(params![
        a.id,
        a.board_id,
        a.handle,
        a.role,
        a.department,
        a.route,
        a.model_override,
        a.system_prompt,
        a.working_dir,
        a.use_worktree.map(i32::from),
        a.state.as_str(),
        a.session_id,
        a.last_provider,
        a.last_model,
        a.last_seen_seq as i64,
        a.messages_sent as i64,
        a.messages_received as i64,
        a.usage.input_tokens as i64,
        a.usage.output_tokens as i64,
        a.usage.cached_tokens as i64,
        a.usage.num_turns as i64,
        created_at,
        last_active_at,
    ])?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_board_agent_turn_on(
    conn: &Connection,
    board_id: &str,
    handle: &str,
    session_id: Option<&str>,
    provider: &str,
    model: &str,
    last_seen_seq: u64,
    usage: &UsageStats,
    now: &str,
) -> Result<()> {
    {
        let mut stmt = conn.prepare_cached(
            r#"
            UPDATE board_agents
            SET session_id = COALESCE(?1, session_id),
                last_provider = ?2,
                last_model = ?3,
                last_seen_seq = MAX(last_seen_seq, ?4),
                messages_sent = messages_sent + 1,
                input_tokens = input_tokens + ?5,
                output_tokens = output_tokens + ?6,
                cached_tokens = cached_tokens + ?7,
                num_turns = num_turns + ?8,
                last_active_at = ?9
            WHERE board_id = ?10 AND handle = ?11
            "#,
        )?;
        stmt.execute(params![
            session_id,
            provider,
            model,
            last_seen_seq as i64,
            usage.input_tokens as i64,
            usage.output_tokens as i64,
            usage.cached_tokens as i64,
            usage.num_turns as i64,
            now,
            board_id,
            handle,
        ])?;
    }
    {
        let mut stmt = conn.prepare_cached(
            r#"
            UPDATE boards
            SET input_tokens = input_tokens + ?1,
                output_tokens = output_tokens + ?2,
                cached_tokens = cached_tokens + ?3,
                num_turns = num_turns + ?4,
                updated_at = ?5
            WHERE id = ?6
            "#,
        )?;
        stmt.execute(params![
            usage.input_tokens as i64,
            usage.output_tokens as i64,
            usage.cached_tokens as i64,
            usage.num_turns as i64,
            now,
            board_id,
        ])?;
    }
    Ok(())
}

fn insert_board_message_on(
    conn: &Connection,
    mut msg: BoardMessage,
    mentions_json: &str,
    created_at: &str,
) -> Result<BoardMessage> {
    let next_seq: i64 = {
        let mut stmt = conn.prepare_cached(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM board_messages WHERE board_id = ?1",
        )?;
        stmt.query_row(params![msg.board_id], |r| r.get(0))?
    };
    msg.seq = next_seq as u64;
    {
        let mut stmt = conn.prepare_cached(
            r#"
            INSERT INTO board_messages (
                id, board_id, seq, sender, sender_kind, mentions_json, content,
                hop_depth, provider, model, duration_ms,
                input_tokens, output_tokens, cached_tokens, num_turns, created_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15, ?16
            )
            "#,
        )?;
        stmt.execute(params![
            msg.id,
            msg.board_id,
            msg.seq as i64,
            msg.sender,
            msg.sender_kind,
            mentions_json,
            msg.content,
            msg.hop_depth as i64,
            msg.provider,
            msg.model,
            msg.duration_ms as i64,
            msg.usage.input_tokens as i64,
            msg.usage.output_tokens as i64,
            msg.usage.cached_tokens as i64,
            msg.usage.num_turns as i64,
            created_at,
        ])?;
    }
    {
        let mut stmt = conn.prepare_cached(
            "UPDATE boards SET message_count = message_count + 1, updated_at = ?1 WHERE id = ?2",
        )?;
        stmt.execute(params![created_at, msg.board_id])?;
    }
    Ok(msg)
}

fn post_board_message_in_tx(
    tx: &Connection,
    msg: BoardMessage,
    mentions_json: &str,
    created_at: &str,
    check_legacy_budget: bool,
    pending: &[SwarmEvent],
) -> Result<PostedBoardMessage> {
    let (board, legacy_budget) = {
        let mut stmt = tx.prepare_cached(&format!(
            "SELECT {BOARD_COLS}, max_budget_usd FROM boards WHERE id = ?1"
        ))?;
        stmt.query_row(params![msg.board_id], |r| {
            let b = row_to_board(r)?;
            let limit: f64 = r.get(16)?;
            Ok((b, (!limit.is_finite() || limit != 0.0).then_some(limit)))
        })
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("board '{}'", msg.board_id)))?
    };
    if check_legacy_budget
        && let Some(limit) = legacy_budget
    {
        return Err(LegatusError::Validation(format!(
            "board '{}' has a saved ${limit:.2} spending limit, which is no longer supported; start a new campaign to continue without a spending limit",
            board.name
        )));
    }

    let saved = insert_board_message_on(tx, msg, mentions_json, created_at)?;
    let ev = crate::board::build_board_message_event(&saved);
    for p in pending {
        insert_event_on(tx, p)?;
    }
    insert_event_on(tx, &ev)?;

    let mut wake_handles = Vec::new();
    if board.status == BoardStatus::Active
        && saved.seq < board.max_messages
        && saved.hop_depth < board.max_hops
        && !saved.mentions.is_empty()
    {
        let mention_all = saved.mentions.iter().any(|m| m == "all");
        let mention_set: std::collections::HashSet<&str> =
            saved.mentions.iter().map(String::as_str).collect();
        let handles: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT handle FROM board_agents
                 WHERE board_id = ?1 AND state NOT IN ('paused', 'stopped')
                 ORDER BY created_at ASC",
            )?;
            stmt.query_map(params![board.id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for handle in handles {
            if handle != saved.sender && (mention_all || mention_set.contains(handle.as_str())) {
                wake_handles.push(handle);
            }
        }
        if !wake_handles.is_empty() {
            let mut stmt = tx.prepare_cached(
                "UPDATE board_agents SET messages_received = messages_received + 1 WHERE board_id = ?1 AND handle = ?2",
            )?;
            for handle in &wake_handles {
                stmt.execute(params![board.id, handle])?;
            }
        }
    }

    Ok((saved, board, wake_handles, ev))
}

fn row_str<'a>(r: &'a rusqlite::Row<'_>, i: usize) -> rusqlite::Result<&'a str> {
    r.get_ref(i)?.as_str().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            i,
            rusqlite::types::Type::Text,
            Box::new(e),
        )
    })
}

fn upsert_blackboard_on(
    conn: &Connection,
    mission_id: &str,
    key: &str,
    value_json: &str,
    author: &str,
    now_str: &str,
) -> Result<u64> {
    let mut stmt = conn.prepare_cached(
        r#"
        INSERT INTO blackboard (mission_id, key, value_json, author, version, updated_at)
        VALUES (?1, ?2, ?3, ?4, 1, ?5)
        ON CONFLICT(mission_id, key) DO UPDATE SET
            value_json = excluded.value_json,
            author = excluded.author,
            version = blackboard.version + 1,
            updated_at = excluded.updated_at
        RETURNING version
        "#,
    )?;
    let version: i64 = stmt.query_row(params![mission_id, key, value_json, author, now_str], |r| {
        r.get(0)
    })?;
    Ok(version as u64)
}

fn update_task_finish_on(
    conn: &Connection,
    t: &TaskNode,
    started_at: Option<&str>,
    completed_at: Option<&str>,
) -> Result<usize> {
    let mut stmt = conn.prepare_cached(
        r#"
        UPDATE tasks SET
            status = ?1,
            attempts = ?2,
            revisions = ?3,
            assigned_provider = ?4,
            assigned_model = ?5,
            session_id = ?6,
            output = ?7,
            critic_feedback = ?8,
            error = ?9,
            input_tokens = ?10,
            output_tokens = ?11,
            cached_tokens = ?12,
            num_turns = ?13,
            started_at = ?14,
            completed_at = ?15
        WHERE id = ?16
        "#,
    )?;
    let changed = stmt.execute(params![
        t.status.as_str(),
        t.attempts as i64,
        t.revisions as i64,
        t.assigned_provider,
        t.assigned_model,
        t.session_id,
        t.output,
        t.critic_feedback,
        t.error,
        t.usage.input_tokens as i64,
        t.usage.output_tokens as i64,
        t.usage.cached_tokens as i64,
        t.usage.num_turns as i64,
        started_at,
        completed_at,
        t.id,
    ])?;
    Ok(changed)
}

fn parse_dt_fast_utc(s: &str) -> Option<DateTime<Utc>> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let d2 = |i: usize| -> Option<u32> {
        let a = b[i].wrapping_sub(b'0');
        let c = b[i + 1].wrapping_sub(b'0');
        if a < 10 && c < 10 {
            Some((a as u32) * 10 + (c as u32))
        } else {
            None
        }
    };
    let year = (d2(0)? * 100 + d2(2)?) as i32;
    let month = d2(5)?;
    let day = d2(8)?;
    let hour = d2(11)?;
    let min = d2(14)?;
    let sec = d2(17)?;

    let mut pos = 19;
    let mut nanos = 0u32;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        let mut scale = 100_000_000u32;
        while pos < b.len() && b[pos].is_ascii_digit() {
            if scale == 0 {
                return None;
            }
            nanos += ((b[pos] - b'0') as u32) * scale;
            scale /= 10;
            pos += 1;
        }
        if pos == start {
            return None;
        }
    }
    match &b[pos..] {
        b"Z" | b"z" | b"+00:00" | b"-00:00" => {}
        _ => return None,
    }
    let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_nano_opt(hour, min, sec, nanos)?;
    Some(DateTime::from_naive_utc_and_offset(naive, Utc))
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    if let Some(dt) = parse_dt_fast_utc(s) {
        return dt;
    }
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn row_to_mission(r: &rusqlite::Row<'_>) -> rusqlite::Result<Mission> {
    let topo_str: String = r.get(3)?;
    let status_str: String = r.get(4)?;
    let config_str: String = r.get(18)?;
    let created_str: String = r.get(19)?;
    let started_str: Option<String> = r.get(20)?;
    let completed_str: Option<String> = r.get(21)?;

    Ok(Mission {
        id: r.get(0)?,
        title: r.get(1)?,
        objective: r.get(2)?,
        topology: Topology::from_str_lossy(&topo_str),
        status: MissionStatus::from_str_lossy(&status_str),
        working_dir: r.get(5)?,
        commander_route: r.get(6)?,
        worker_route: r.get(7)?,
        critic_route: r.get(8)?,
        max_concurrency: r.get::<_, i64>(9)? as usize,
        enable_critic: r.get::<_, i32>(10)? != 0,
        max_revisions: r.get::<_, i64>(11)? as u32,
        final_output: r.get(12)?,
        error: r.get(13)?,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>(14)? as u64,
            output_tokens: r.get::<_, i64>(15)? as u64,
            cached_tokens: r.get::<_, i64>(16)? as u64,
            num_turns: r.get::<_, i64>(17)? as u32,
        },
        config_json: if config_str == "{}" {
            Value::Object(serde_json::Map::new())
        } else if config_str == "null" {
            Value::Null
        } else {
            serde_json::from_str(&config_str).unwrap_or(Value::Null)
        },
        created_at: parse_dt(&created_str),
        started_at: started_str.as_deref().map(parse_dt),
        completed_at: completed_str.as_deref().map(parse_dt),
    })
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskNode> {
    let deps_str: String = r.get(8)?;
    let use_wt: Option<i32> = r.get(12)?;
    let status_str: String = r.get(14)?;
    let created_str: String = r.get(27)?;
    let started_str: Option<String> = r.get(28)?;
    let completed_str: Option<String> = r.get(29)?;

    let depends_on = if deps_str == "[]" {
        Vec::new()
    } else {
        serde_json::from_str(&deps_str).unwrap_or_default()
    };

    Ok(TaskNode {
        id: r.get(0)?,
        mission_id: r.get(1)?,
        key: r.get(2)?,
        title: r.get(3)?,
        description: r.get(4)?,
        role: r.get(5)?,
        route: r.get(6)?,
        model_override: r.get(7)?,
        depends_on,
        verification_criteria: r.get(9)?,
        system_prompt: r.get(10)?,
        working_dir: r.get(11)?,
        use_worktree: use_wt.map(|v| v != 0),
        priority: r.get(13)?,
        status: TaskStatus::from_str_lossy(&status_str),
        attempts: r.get::<_, i64>(15)? as u32,
        revisions: r.get::<_, i64>(16)? as u32,
        assigned_provider: r.get(17)?,
        assigned_model: r.get(18)?,
        session_id: r.get(19)?,
        output: r.get(20)?,
        critic_feedback: r.get(21)?,
        error: r.get(22)?,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>(23)? as u64,
            output_tokens: r.get::<_, i64>(24)? as u64,
            cached_tokens: r.get::<_, i64>(25)? as u64,
            num_turns: r.get::<_, i64>(26)? as u32,
        },
        created_at: parse_dt(&created_str),
        started_at: started_str.as_deref().map(parse_dt),
        completed_at: completed_str.as_deref().map(parse_dt),
    })
}

fn row_to_agent_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRun> {
    let created_str: String = r.get(17)?;
    Ok(AgentRun {
        id: r.get(0)?,
        mission_id: r.get(1)?,
        task_id: r.get(2)?,
        agent_name: r.get(3)?,
        phase: r.get(4)?,
        route: r.get(5)?,
        provider: r.get(6)?,
        model: r.get(7)?,
        session_id: r.get(8)?,
        status: r.get(9)?,
        duration_ms: r.get::<_, i64>(10)? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>(11)? as u64,
            output_tokens: r.get::<_, i64>(12)? as u64,
            cached_tokens: r.get::<_, i64>(13)? as u64,
            num_turns: r.get::<_, i64>(14)? as u32,
        },
        output_preview: r.get(15)?,
        error: r.get(16)?,
        created_at: parse_dt(&created_str),
    })
}

fn row_to_board(r: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmBoard> {
    let status_str: String = r.get(5)?;
    let created_str: String = r.get(14)?;
    let updated_str: String = r.get(15)?;
    Ok(SwarmBoard {
        id: r.get(0)?,
        name: r.get(1)?,
        department: r.get(2)?,
        goal: r.get(3)?,
        working_dir: r.get(4)?,
        status: BoardStatus::from_str_lossy(&status_str),
        max_concurrency: r.get::<_, i64>(6)? as usize,
        max_messages: r.get::<_, i64>(7)? as u64,
        max_hops: r.get::<_, i64>(8)? as u32,
        message_count: r.get::<_, i64>(9)? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>(10)? as u64,
            output_tokens: r.get::<_, i64>(11)? as u64,
            cached_tokens: r.get::<_, i64>(12)? as u64,
            num_turns: r.get::<_, i64>(13)? as u32,
        },
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_board_agent(r: &rusqlite::Row<'_>) -> rusqlite::Result<BoardAgent> {
    let use_wt: Option<i32> = r.get(9)?;
    let state_str: String = r.get(10)?;
    let created_str: String = r.get(21)?;
    let active_str: Option<String> = r.get(22)?;
    Ok(BoardAgent {
        id: r.get(0)?,
        board_id: r.get(1)?,
        handle: r.get(2)?,
        role: r.get(3)?,
        department: r.get(4)?,
        route: r.get(5)?,
        model_override: r.get(6)?,
        system_prompt: r.get(7)?,
        working_dir: r.get(8)?,
        use_worktree: use_wt.map(|v| v != 0),
        state: BoardAgentState::from_str_lossy(&state_str),
        session_id: r.get(11)?,
        last_provider: r.get(12)?,
        last_model: r.get(13)?,
        last_seen_seq: r.get::<_, i64>(14)? as u64,
        messages_sent: r.get::<_, i64>(15)? as u64,
        messages_received: r.get::<_, i64>(16)? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>(17)? as u64,
            output_tokens: r.get::<_, i64>(18)? as u64,
            cached_tokens: r.get::<_, i64>(19)? as u64,
            num_turns: r.get::<_, i64>(20)? as u32,
        },
        created_at: parse_dt(&created_str),
        last_active_at: active_str.as_deref().map(parse_dt),
    })
}

fn row_to_board_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<BoardMessage> {
    let mentions_str: String = r.get(5)?;
    let created_str: String = r.get(15)?;
    let mentions = if mentions_str == "[]" {
        Vec::new()
    } else {
        serde_json::from_str(&mentions_str).unwrap_or_default()
    };
    Ok(BoardMessage {
        id: r.get(0)?,
        board_id: r.get(1)?,
        seq: r.get::<_, i64>(2)? as u64,
        sender: r.get(3)?,
        sender_kind: r.get(4)?,
        mentions,
        content: r.get(6)?,
        hop_depth: r.get::<_, i64>(7)? as u32,
        provider: r.get(8)?,
        model: r.get(9)?,
        duration_ms: r.get::<_, i64>(10)? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>(11)? as u64,
            output_tokens: r.get::<_, i64>(12)? as u64,
            cached_tokens: r.get::<_, i64>(13)? as u64,
            num_turns: r.get::<_, i64>(14)? as u32,
        },
        created_at: parse_dt(&created_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_prefix_upper_bound_handles_ascii_unicode_and_max() {
        assert_eq!(next_utf8_prefix("abc").as_deref(), Some("abd"));
        assert_eq!(next_utf8_prefix("01234567").as_deref(), Some("01234568"));
        assert_eq!(next_utf8_prefix("a\x7f").as_deref(), Some("a\u{0080}"));
        assert_eq!(next_utf8_prefix("a\u{D7FF}").as_deref(), Some("a\u{E000}"));
        assert_eq!(next_utf8_prefix("a\u{10FFFF}").as_deref(), Some("b"));
        assert_eq!(next_utf8_prefix("\u{10FFFF}"), None);
    }

    #[test]
    fn parse_dt_fast_utc_matches_chrono() {
        let cases = [
            "2026-01-15T12:34:56Z",
            "2026-01-15T12:34:56+00:00",
            "2026-01-15T12:34:56-00:00",
            "2026-01-15T12:34:56.5Z",
            "2026-01-15T12:34:56.123+00:00",
            "2026-01-15T12:34:56.123456Z",
            "2026-01-15T12:34:56.123456789+00:00",
            "2026-01-15t00:00:00z",
        ];
        for s in cases {
            let expected = DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
            assert_eq!(parse_dt_fast_utc(s), Some(expected), "fast path mismatch for {s}");
            assert_eq!(parse_dt(s), expected);
        }
        // Non-UTC offsets fall back cleanly to chrono.
        let offset = "2026-01-15T12:34:56.123+05:30";
        assert_eq!(parse_dt_fast_utc(offset), None);
        assert_eq!(
            parse_dt(offset),
            DateTime::parse_from_rfc3339(offset).unwrap().with_timezone(&Utc)
        );
    }

    #[test]
    fn system_stats_cache_tracks_mutations_and_v0_migration() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("stats.db");
        let store = Store::open(db_path.to_str().unwrap()).unwrap();

        let now = Utc::now();
        let m1 = Mission {
            id: "m1".into(),
            title: "M1".into(),
            objective: "Obj".into(),
            topology: Topology::Legion,
            status: MissionStatus::Running,
            working_dir: None,
            commander_route: "alpha".into(),
            worker_route: "alpha".into(),
            critic_route: None,
            max_concurrency: 2,
            enable_critic: false,
            max_revisions: 0,
            final_output: None,
            error: None,
            usage: UsageStats::default(),
            config_json: Value::Object(Default::default()),
            created_at: now,
            started_at: Some(now),
            completed_at: None,
        };
        store.insert_mission(&m1).unwrap();
        store
            .add_mission_usage(
                "m1",
                &UsageStats {
                    input_tokens: 100,
                    output_tokens: 40,
                    cached_tokens: 10,
                    num_turns: 1,
                },
            )
            .unwrap();
        let s = store.get_system_stats().unwrap();
        assert_eq!(s.total_missions, 1);
        assert_eq!(s.running_missions, 1);
        assert_eq!(s.completed_missions, 0);
        assert_eq!(s.total_input_tokens, 100);
        assert_eq!(s.total_output_tokens, 40);

        store
            .update_mission_status("m1", MissionStatus::Completed, Some("ok"), None)
            .unwrap();
        let mut t1 = TaskNode::from_spec(
            "m1",
            crate::models::TaskNodeSpec {
                key: "k1".into(),
                title: "T1".into(),
                description: "D1".into(),
                role: "worker".into(),
                route: "alpha".into(),
                model_override: None,
                depends_on: vec![],
                verification_criteria: None,
                system_prompt: None,
                working_dir: None,
                use_worktree: None,
                priority: 0,
            },
        );
        store.upsert_task(&t1).unwrap();
        store.update_tasks_running_batch(&[t1.id.as_str()], now).unwrap();
        assert_eq!(store.get_system_stats().unwrap().completed_tasks, 0);
        t1.status = TaskStatus::Completed;
        t1.completed_at = Some(now);
        store
            .record_tasks_finish_batch(
                "m1",
                &[TaskFinishBatchItem {
                    task: &t1,
                    run: None,
                    usage: Some(&UsageStats {
                        input_tokens: 50,
                        output_tokens: 25,
                        cached_tokens: 0,
                        num_turns: 1,
                    }),
                    bb_directives: &[],
                    messages: &[],
                    events: &[],
                }],
            )
            .unwrap();
        let s = store.get_system_stats().unwrap();
        assert_eq!(s.running_missions, 0);
        assert_eq!(s.completed_missions, 1);
        assert_eq!(s.total_tasks, 1);
        assert_eq!(s.completed_tasks, 1);
        assert_eq!(s.total_input_tokens, 150);
        assert_eq!(s.total_output_tokens, 65);
        drop(store);

        // Simulate a legacy v0 DB with corrupted/missing cache and ensure migration backfills accurately.
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch(
            "UPDATE system_stats_cache SET total_missions = 999, total_tasks = 999;
             PRAGMA user_version = 0;",
        )
        .unwrap();
        drop(raw);

        let reopened = Store::open(db_path.to_str().unwrap()).unwrap();
        let s2 = reopened.get_system_stats().unwrap();
        assert_eq!(s2.total_missions, 1);
        assert_eq!(s2.completed_missions, 1);
        assert_eq!(s2.total_tasks, 1);
        assert_eq!(s2.completed_tasks, 1);
        assert_eq!(s2.total_input_tokens, 150);
        assert_eq!(s2.total_output_tokens, 65);
    }

    #[test]
    fn board_edges_tracks_direct_mentions_broadcast_and_migration() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("edges.db");
        let store = Store::open(db_path.to_str().unwrap()).unwrap();
        let now = Utc::now();
        let board = SwarmBoard {
            id: "b1".into(),
            name: "War Room".into(),
            department: "EPD".into(),
            goal: "Ship".into(),
            working_dir: None,
            status: BoardStatus::Active,
            max_concurrency: 2,
            max_messages: 100,
            max_hops: 8,
            message_count: 0,
            usage: UsageStats::default(),
            created_at: now,
            updated_at: now,
        };
        let mk_agent = |id: &str, handle: &str| BoardAgent {
            id: id.into(),
            board_id: "b1".into(),
            handle: handle.into(),
            role: "dev".into(),
            department: "EPD".into(),
            route: "alpha".into(),
            model_override: None,
            system_prompt: None,
            working_dir: None,
            use_worktree: None,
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
        store
            .create_board_batch(&board, &[mk_agent("a1", "alice"), mk_agent("a2", "bob")], &[])
            .unwrap();

        let mk_msg = |id: &str, sender: &str, mentions: Vec<&str>| BoardMessage {
            id: id.into(),
            board_id: "b1".into(),
            seq: 0,
            sender: sender.into(),
            sender_kind: "agent".into(),
            mentions: mentions.into_iter().map(String::from).collect(),
            content: "hi".into(),
            hop_depth: 0,
            provider: None,
            model: None,
            duration_ms: 0,
            usage: UsageStats::default(),
            created_at: Utc::now(),
        };
        store
            .insert_board_message(mk_msg("msg1", "alice", vec!["bob", "alice"]))
            .unwrap();
        store
            .insert_board_message(mk_msg("msg2", "alice", vec!["all"]))
            .unwrap();
        // Enlist a third agent AFTER `@all`: graph should expand `@all` to include carol too.
        store.upsert_board_agent(&mk_agent("a3", "carol")).unwrap();

        let graph = store.build_swarm_graph(Some("b1")).unwrap();
        let weights: Vec<(&str, &str, u64)> = graph
            .edges
            .iter()
            .map(|e| (e.source.as_str(), e.target.as_str(), e.weight))
            .collect();
        assert_eq!(weights, vec![("alice", "bob", 2), ("alice", "carol", 1)]);
        drop(store);

        // Simulate legacy v0 migration rebuilding `board_edges` from `board_messages`.
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch("DELETE FROM board_edges; PRAGMA user_version = 0;")
            .unwrap();
        drop(raw);

        let reopened = Store::open(db_path.to_str().unwrap()).unwrap();
        let graph2 = reopened.build_swarm_graph(Some("b1")).unwrap();
        let weights2: Vec<(&str, &str, u64)> = graph2
            .edges
            .iter()
            .map(|e| (e.source.as_str(), e.target.as_str(), e.weight))
            .collect();
        assert_eq!(weights2, vec![("alice", "bob", 2), ("alice", "carol", 1)]);
    }

    #[test]
    fn queued_events_flush_on_list_and_drop_preserving_order() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("events.db");
        {
            let store = Store::open(db_path.to_str().unwrap()).unwrap();
            store
                .queue_event(SwarmEvent::new("m1", SwarmEventKind::AgentLog, "first"))
                .unwrap();
            store
                .queue_event(SwarmEvent::new("m1", SwarmEventKind::AgentLog, "second"))
                .unwrap();
            let listed = store.list_events("m1", 10).unwrap();
            let msgs: Vec<&str> = listed.iter().map(|e| e.message.as_str()).collect();
            assert_eq!(msgs, vec!["first", "second"]);

            // Queue one more event and rely on `Drop` to flush it.
            store
                .queue_event(SwarmEvent::new("m1", SwarmEventKind::AgentLog, "third"))
                .unwrap();
        }
        let reopened = Store::open(db_path.to_str().unwrap()).unwrap();
        let listed = reopened.list_events("m1", 10).unwrap();
        let msgs: Vec<&str> = listed.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(msgs, vec!["first", "second", "third"]);
    }

    fn waiting(store: &Store) -> usize {
        store.inner.pending.lock().events.len()
    }

    #[test]
    fn a_write_that_fails_keeps_the_events_that_were_waiting() {
        let store = Store::open(":memory:").unwrap();
        for text in ["first", "second"] {
            store.queue_event(SwarmEvent::new("m1", SwarmEventKind::AgentLog, text)).unwrap();
        }
        let waited = waiting(&store);
        assert!(waited > 0);
        let nobody = SwarmEvent::new("nowhere", SwarmEventKind::BoardStatusChanged, "stopped");
        assert!(store.stop_board_tx("nowhere", Some(&nobody)).is_err());
        assert_eq!(waiting(&store), waited);
        let told: Vec<String> = store.list_events("m1", 10).unwrap().into_iter().map(|e| e.message).collect();
        assert_eq!(told, ["first", "second"]);
        assert_eq!(waiting(&store), 0);
    }

    #[tokio::test]
    async fn the_last_event_is_written_without_another_one_after_it() {
        let store = Store::open(":memory:").unwrap();
        store.queue_event(SwarmEvent::new("m1", SwarmEventKind::AgentToolUse, "make test")).unwrap();
        for _ in 0..100 {
            if waiting(&store) == 0 {
                return;
            }
            tokio::time::sleep(EVENT_FLUSH_INTERVAL).await;
        }
        panic!("it is still only in memory");
    }

    #[test]
    fn any_limit_will_do() {
        let store = Store::open(":memory:").unwrap();
        assert!(store.list_campaigns(usize::MAX).unwrap().is_empty());
        assert!(store.list_campaigns(u32::MAX as usize).unwrap().is_empty());
    }
}
