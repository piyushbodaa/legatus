use crate::error::{LegatusError, Result};
use crate::models::{
    AgentMessage, AgentRun, BlackboardEntry, BoardAgent, BoardAgentState, BoardDetail,
    BoardMessage, BoardStatus, DepartmentSummary, GraphAgentNode, GraphBoardNode, GraphEdge,
    GraphTotals, Mission, MissionDetail, MissionStatus, SwarmBoard, SwarmEvent, SwarmEventKind,
    SwarmGraph, TaskNode, TaskStatus, Topology, UsageStats,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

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

// Keep this expression identical in the index and its queries. Like campaign_of,
// an absent or non-string campaign key means the mission starts its own campaign.
const CAMPAIGN_ID: &str = "CASE
    WHEN json_valid(config_json) AND json_type(config_json, '$.metadata.campaign') = 'text'
    THEN json_extract(config_json, '$.metadata.campaign') ELSE id END";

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

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    /// Held for as long as this process uses the database. See [`Store::open`].
    _in_use: Option<Arc<File>>,
}

impl Store {
    pub fn open(path: &str) -> Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            let p = Path::new(path);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            Connection::open(p)?
        };

        conn.execute_batch(&format!(
            r#"
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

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
            CREATE INDEX IF NOT EXISTS idx_tasks_mission ON tasks(mission_id);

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
            CREATE INDEX IF NOT EXISTS idx_boards_updated ON boards(updated_at);
            CREATE INDEX IF NOT EXISTS idx_missions_created ON missions(created_at);
            CREATE INDEX IF NOT EXISTS idx_missions_campaign
                ON missions(({CAMPAIGN_ID}), COALESCE(completed_at, started_at, created_at));

            -- Startup recovery and recall only need the small set of unfinished work.
            CREATE INDEX IF NOT EXISTS idx_missions_open ON missions(id)
                WHERE status NOT IN ('completed', 'failed', 'cancelled');
            CREATE INDEX IF NOT EXISTS idx_tasks_open ON tasks(mission_id)
                WHERE status NOT IN ('completed', 'failed', 'skipped', 'cancelled');
            CREATE INDEX IF NOT EXISTS idx_board_agents_working ON board_agents(board_id)
                WHERE state = 'working';

            CREATE TABLE IF NOT EXISTS preferences (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        ))?;

        // Everyone who has the database open holds a shared lock on a file next to it. If we
        // can lock it alone, nobody else is running, so work still marked as running is left
        // over from a Legatus that was closed or killed.
        let mut in_use = None;
        if path != ":memory:"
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
            in_use = Some(Arc::new(file));
        }

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            _in_use: in_use,
        })
    }

    /// Boards only, newest first, as campaign summaries.
    pub fn list_board_campaigns(&self, limit: usize) -> Result<Vec<CampaignSummary>> {
        self.board_summaries(CampaignList::Recent(limit))
    }

    fn board_summaries(&self, list: CampaignList) -> Result<Vec<CampaignSummary>> {
        let conn = self.conn.lock();
        let mut found = Vec::new();
        let filter = match list {
            CampaignList::Recent(_) => "",
            CampaignList::Running => "WHERE b.id IN (SELECT board_id FROM board_agents WHERE state = 'working')",
        };
        let mut boards = conn.prepare(&format!(
            r#"
            SELECT b.*,
                (SELECT COUNT(*) FROM board_agents a WHERE a.board_id = b.id) AS agents,
                (SELECT COUNT(*) FROM board_agents a WHERE a.board_id = b.id AND a.state = 'working') AS working,
                (SELECT COUNT(*) FROM board_messages m WHERE m.board_id = b.id AND m.sender_kind = 'human') AS orders
            FROM boards b {filter} ORDER BY b.updated_at DESC LIMIT ?1
            "#,
        ))?;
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
                agents: r.get::<_, i64>("agents")? as usize,
                working: r.get::<_, i64>("working")? as usize,
                orders: r.get::<_, i64>("orders")? as usize,
                messages: board.message_count,
                tokens: board.usage.input_tokens + board.usage.output_tokens,
                created_at: board.created_at,
                updated_at: board.updated_at,
            })
        })?;
        for row in rows {
            found.push(row?);
        }
        Ok(found)
    }

    /// Count campaigns without fetching their reports, tasks or board messages.
    pub fn campaign_count(&self) -> Result<u64> {
        let conn = self.conn.lock();
        Ok(conn.query_row(
            &format!("SELECT (SELECT COUNT(*) FROM boards) + COUNT(DISTINCT {CAMPAIGN_ID}) FROM missions"),
            [],
            |r| r.get(0),
        )?)
    }

    /// Everything started so far, newest first: boards, and missions grouped with the
    /// orders that followed them.
    pub fn list_campaigns(&self, limit: usize) -> Result<Vec<CampaignSummary>> {
        self.campaign_summaries(CampaignList::Recent(limit))
    }

    /// Recall must also find work that started before the newest page of history.
    pub fn running_campaigns(&self) -> Result<Vec<CampaignSummary>> {
        self.campaign_summaries(CampaignList::Running)
    }

    fn campaign_summaries(&self, list: CampaignList) -> Result<Vec<CampaignSummary>> {
        let mut found = self.board_summaries(list)?;
        let conn = self.conn.lock();

        // Group before limiting so follow-ups never split a campaign across pages.
        // MIN of the grouping key lets SQLite read both aggregates from the index.
        let roots = match list {
            CampaignList::Recent(_) => format!(
                "SELECT MIN({CAMPAIGN_ID}) FROM missions
                 GROUP BY {CAMPAIGN_ID}
                 ORDER BY MAX(COALESCE(completed_at, started_at, created_at)) DESC LIMIT ?1"
            ),
            CampaignList::Running => format!(
                "SELECT {CAMPAIGN_ID} FROM missions
                 WHERE status NOT IN ('completed', 'failed', 'cancelled') LIMIT ?1"
            ),
        };
        let mut missions = conn.prepare(&format!(
            r#"
            SELECT {CAMPAIGN_ID} AS root_id, m.id, m.title, m.topology, m.status, m.working_dir,
                m.input_tokens, m.output_tokens, m.created_at,
                COALESCE(m.completed_at, m.started_at, m.created_at) AS updated_at,
                (SELECT COUNT(*) FROM tasks t WHERE t.mission_id = m.id) AS agents,
                (SELECT COUNT(*) FROM tasks t WHERE t.mission_id = m.id AND t.status IN ('running', 'verifying')) AS working
            FROM missions m
            WHERE {CAMPAIGN_ID} IN ({roots})
            ORDER BY m.created_at DESC, m.rowid DESC
            "#,
        ))?;
        let mut rows = missions.query(params![list.sql_limit()])?;
        let mut at: HashMap<String, usize> = HashMap::new();
        while let Some(row) = rows.next()? {
            let root: String = row.get("root_id")?;
            let agents: usize = row.get("agents")?;
            let tokens = row.get::<_, u64>("input_tokens")? + row.get::<_, u64>("output_tokens")?;
            let created_at = parse_dt(&row.get::<_, String>("created_at")?);
            let updated_at = parse_dt(&row.get::<_, String>("updated_at")?);
            if let Some(&i) = at.get(&root) {
                let campaign = &mut found[i];
                campaign.orders += 1;
                campaign.messages += agents as u64;
                campaign.tokens += tokens;
                campaign.updated_at = campaign.updated_at.max(updated_at);
                // The first order names the campaign.
                campaign.title = row.get("title")?;
                campaign.created_at = created_at;
                continue;
            }
            // Another terminal may have finished a follow-up while an earlier order
            // is still running. Recall must target a live order in that campaign.
            let status: String = row.get("status")?;
            if matches!(list, CampaignList::Running) && MissionStatus::from_str_lossy(&status).is_terminal() {
                continue;
            }
            at.insert(root.clone(), found.len());
            found.push(CampaignSummary {
                id: root,
                latest: row.get("id")?,
                is_board: false,
                title: row.get("title")?,
                topology: Some(row_topology(row)?),
                status,
                working_dir: row.get("working_dir")?,
                agents,
                working: row.get("working")?,
                orders: 1,
                messages: agents as u64,
                tokens,
                created_at,
                updated_at,
            });
        }
        found.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
        if let CampaignList::Recent(limit) = list {
            found.truncate(limit);
        }
        Ok(found)
    }

    /// Every mission of a campaign, oldest first. A follow-up id on its own is
    /// also used by the CLI to follow just the newly submitted order.
    pub fn campaign_missions(&self, campaign_id: &str) -> Result<Vec<Mission>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT * FROM missions WHERE id = ?1 OR {CAMPAIGN_ID} = ?1 ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map(params![campaign_id], row_to_mission)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The last order by submission time, even if another order finished later.
    pub fn latest_campaign_mission_id(&self, campaign_id: &str) -> Result<String> {
        let conn = self.conn.lock();
        conn.query_row(
            &format!("SELECT id FROM missions WHERE {CAMPAIGN_ID} = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1"),
            params![campaign_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("there is no campaign {campaign_id}")))
    }

    /// The full id for the start of one, as people type it. `last` is the newest mission.
    pub fn resolve_mission(&self, prefix: &str) -> Result<String> {
        self.resolve("missions", "created_at", prefix)
    }

    pub fn resolve_board(&self, prefix: &str) -> Result<String> {
        self.resolve("boards", "updated_at", prefix)
    }

    fn resolve(&self, table: &str, newest: &str, prefix: &str) -> Result<String> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Err(LegatusError::Validation("id prefix cannot be empty".into()));
        }
        let conn = self.conn.lock();
        let ids: Vec<String> = if prefix == "last" {
            conn.prepare(&format!("SELECT id FROM {table} ORDER BY {newest} DESC LIMIT 1"))?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            conn.prepare(&format!("SELECT id FROM {table} WHERE substr(id, 1, length(?1)) = ?1 LIMIT 2"))?
                .query_map(params![prefix], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        match ids.as_slice() {
            [id] => Ok(id.clone()),
            [] if prefix == "last" => Err(LegatusError::NotFound("nothing has been started yet".into())),
            [] => Err(LegatusError::NotFound(format!("nothing has an id starting with '{prefix}'"))),
            _ => Err(LegatusError::Validation(format!("more than one id starts with '{prefix}'"))),
        }
    }

    pub fn preference(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row("SELECT value FROM preferences WHERE key = ?1", params![key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_preference(&self, key: &str, value: &str) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO preferences (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn insert_mission(&self, m: &Mission) -> Result<()> {
        let conn = self.conn.lock();
        let topology = serde_json::to_string(&m.topology)?;
        let config_json = serde_json::to_string(&m.config_json)?;
        conn.execute(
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
            params![
                m.id,
                m.title,
                m.objective,
                topology.trim_matches('"'),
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
                m.created_at.to_rfc3339(),
                m.started_at.map(|t| t.to_rfc3339()),
                m.completed_at.map(|t| t.to_rfc3339()),
            ],
        )?;
        Ok(())
    }

    pub fn update_mission_status(
        &self,
        mission_id: &str,
        status: MissionStatus,
        final_output: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock();
        let now = Utc::now().to_rfc3339();
        let started = if matches!(status, MissionStatus::Planning | MissionStatus::Running) {
            Some(now.clone())
        } else {
            None
        };
        let completed = if status.is_terminal() {
            Some(now)
        } else {
            None
        };
        conn.execute(
            r#"
            UPDATE missions
            SET status = ?1,
                final_output = COALESCE(?2, final_output),
                error = COALESCE(?3, error),
                started_at = COALESCE(started_at, ?4),
                completed_at = COALESCE(?5, completed_at)
            WHERE id = ?6 AND status NOT IN ('completed', 'failed', 'cancelled')
            "#,
            params![
                status.as_str(),
                final_output,
                error,
                started,
                completed,
                mission_id,
            ],
        )?;
        Ok(())
    }

    /// Whether somebody recalled a mission. That can be another process, which has no other
    /// way to reach the one that is carrying it out.
    pub fn is_recalled(&self, mission_id: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached("SELECT status = 'cancelled' FROM missions WHERE id = ?1")?;
        Ok(stmt.query_row(params![mission_id], |r| r.get(0)).optional()?.unwrap_or(false))
    }

    /// Whether an agent was sent away, alone or with its whole board.
    pub fn is_dismissed(&self, board_id: &str, handle: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT a.state = 'stopped' OR b.status = 'stopped'
             FROM board_agents a JOIN boards b ON b.id = a.board_id
             WHERE a.board_id = ?1 AND a.handle = ?2",
        )?;
        Ok(stmt.query_row(params![board_id, handle], |r| r.get(0)).optional()?.unwrap_or(false))
    }

    pub fn add_mission_usage(&self, mission_id: &str, usage: &UsageStats) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            r#"
            UPDATE missions
            SET input_tokens = input_tokens + ?1,
                output_tokens = output_tokens + ?2,
                cached_tokens = cached_tokens + ?3,
                num_turns = num_turns + ?4
            WHERE id = ?5
            "#,
            params![
                usage.input_tokens as i64,
                usage.output_tokens as i64,
                usage.cached_tokens as i64,
                usage.num_turns as i64,
                mission_id,
            ],
        )?;
        Ok(())
    }

    pub fn get_mission(&self, mission_id: &str) -> Result<Mission> {
        let conn = self.conn.lock();
        let mission = conn
            .query_row(
                "SELECT * FROM missions WHERE id = ?1",
                params![mission_id],
                row_to_mission,
            )
            .optional()?
            .ok_or_else(|| LegatusError::NotFound(format!("mission '{mission_id}'")))?;
        Ok(mission)
    }

    pub fn list_missions(&self, limit: usize, offset: usize) -> Result<Vec<Mission>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM missions ORDER BY created_at DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], row_to_mission)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upsert_task(&self, t: &TaskNode) -> Result<()> {
        let conn = self.conn.lock();
        let deps_json = serde_json::to_string(&t.depends_on)?;
        conn.execute(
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
            params![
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
                t.created_at.to_rfc3339(),
                t.started_at.map(|d| d.to_rfc3339()),
                t.completed_at.map(|d| d.to_rfc3339()),
            ],
        )?;
        Ok(())
    }

    pub fn list_tasks(&self, mission_id: &str) -> Result<Vec<TaskNode>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM tasks WHERE mission_id = ?1 ORDER BY priority DESC, created_at ASC",
        )?;
        let rows = stmt.query_map(params![mission_id], row_to_task)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_task(&self, task_id: &str) -> Result<TaskNode> {
        let conn = self.conn.lock();
        conn.query_row("SELECT * FROM tasks WHERE id = ?1", params![task_id], row_to_task)
            .optional()?
            .ok_or_else(|| LegatusError::NotFound(format!("task '{task_id}'")))
    }

    pub fn insert_agent_run(&self, run: &AgentRun) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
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
            params![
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
                run.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_agent_runs(&self, mission_id: &str) -> Result<Vec<AgentRun>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM agent_runs WHERE mission_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![mission_id], row_to_agent_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upsert_blackboard(
        &self,
        mission_id: &str,
        key: &str,
        value: &Value,
        author: &str,
    ) -> Result<BlackboardEntry> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now();
        let value_json = serde_json::to_string(value)?;
        let current_version: Option<i64> = tx
            .query_row(
                "SELECT version FROM blackboard WHERE mission_id = ?1 AND key = ?2",
                params![mission_id, key],
                |r| r.get(0),
            )
            .optional()?;
        let next_version = current_version.unwrap_or(0) + 1;

        tx.execute(
            r#"
            INSERT INTO blackboard (mission_id, key, value_json, author, version, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(mission_id, key) DO UPDATE SET
                value_json = excluded.value_json,
                author = excluded.author,
                version = excluded.version,
                updated_at = excluded.updated_at
            "#,
            params![
                mission_id,
                key,
                value_json,
                author,
                next_version,
                now.to_rfc3339(),
            ],
        )?;
        tx.commit()?;

        Ok(BlackboardEntry {
            mission_id: mission_id.to_string(),
            key: key.to_string(),
            value: value.clone(),
            author: author.to_string(),
            version: next_version as u64,
            updated_at: now,
        })
    }

    pub fn list_blackboard(&self, mission_id: &str) -> Result<Vec<BlackboardEntry>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT mission_id, key, value_json, author, version, updated_at FROM blackboard WHERE mission_id = ?1 ORDER BY updated_at ASC",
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
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn insert_message(&self, msg: &AgentMessage) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO messages (id, mission_id, sender, recipient, topic, content, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
            params![
                msg.id,
                msg.mission_id,
                msg.sender,
                msg.recipient,
                msg.topic,
                msg.content,
                msg.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_messages(&self, mission_id: &str) -> Result<Vec<AgentMessage>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, mission_id, sender, recipient, topic, content, created_at FROM messages WHERE mission_id = ?1 ORDER BY created_at ASC",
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
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn insert_event(&self, event: &SwarmEvent) -> Result<()> {
        let conn = self.conn.lock();
        let kind_json = serde_json::to_string(&event.kind)?;
        let data_json = serde_json::to_string(&event.data)?;
        conn.execute(
            r#"
            INSERT INTO events (id, mission_id, task_id, agent, kind, message, data_json, timestamp)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            "#,
            params![
                event.id,
                event.mission_id,
                event.task_id,
                event.agent,
                kind_json.trim_matches('"'),
                event.message,
                data_json,
                event.timestamp.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_events(&self, mission_id: &str, limit: usize) -> Result<Vec<SwarmEvent>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            r#"
            SELECT id, mission_id, task_id, agent, kind, message, data_json, timestamp
            FROM events
            WHERE mission_id = ?1
            ORDER BY seq ASC
            LIMIT ?2
            "#,
        )?;
        let rows = stmt.query_map(params![mission_id, limit as i64], |r| {
            let kind_str: String = r.get(4)?;
            let data_str: String = r.get(6)?;
            let ts_str: String = r.get(7)?;
            let kind: SwarmEventKind =
                serde_json::from_str(&format!("\"{kind_str}\"")).unwrap_or(SwarmEventKind::AgentLog);
            Ok(SwarmEvent {
                id: r.get(0)?,
                mission_id: r.get(1)?,
                task_id: r.get(2)?,
                agent: r.get(3)?,
                kind,
                message: r.get(5)?,
                data: serde_json::from_str(&data_str).unwrap_or(Value::Null),
                timestamp: parse_dt(&ts_str),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_mission_detail(&self, mission_id: &str) -> Result<MissionDetail> {
        let mission = self.get_mission(mission_id)?;
        let tasks = self.list_tasks(mission_id)?;
        let runs = self.list_agent_runs(mission_id)?;
        let blackboard = self.list_blackboard(mission_id)?;
        let messages = self.list_messages(mission_id)?;
        Ok(MissionDetail {
            mission,
            tasks,
            runs,
            blackboard,
            messages,
        })
    }

    pub fn get_system_stats(&self) -> Result<SystemStats> {
        let conn = self.conn.lock();
        let (total_missions, running_missions, completed_missions, failed_missions, in_tok, out_tok): (
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
        ) = conn.query_row(
            r#"
            SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN status IN ('pending','planning','running','synthesizing') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0)
            FROM missions
            "#,
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;

        let (total_tasks, completed_tasks): (i64, i64) = conn.query_row(
            r#"
            SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0)
            FROM tasks
            "#,
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let total_agent_runs: i64 =
            conn.query_row("SELECT COUNT(*) FROM agent_runs", [], |r| r.get(0))?;

        Ok(SystemStats {
            total_missions: total_missions as u64,
            running_missions: running_missions as u64,
            completed_missions: completed_missions as u64,
            failed_missions: failed_missions as u64,
            total_tasks: total_tasks as u64,
            completed_tasks: completed_tasks as u64,
            total_agent_runs: total_agent_runs as u64,
            total_input_tokens: in_tok as u64,
            total_output_tokens: out_tok as u64,
        })
    }

    // -----------------------------------------------------------------------
    // Swarm Message Board Persistence
    // -----------------------------------------------------------------------

    pub fn insert_board(&self, b: &SwarmBoard) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO boards (
                id, name, department, goal, working_dir, status,
                max_concurrency, max_messages, max_hops, max_budget_usd,
                message_count, input_tokens, output_tokens, cached_tokens, num_turns,
                created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0.0, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
            "#,
            params![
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
                b.created_at.to_rfc3339(),
                b.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_board(&self, board_id: &str) -> Result<SwarmBoard> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT * FROM boards WHERE id = ?1",
            params![board_id],
            row_to_board,
        )
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("board '{board_id}'")))
    }

    /// Returns any non-zero legacy `max_budget_usd` stored on a board created before
    /// spending limits were removed, so callers can fail closed rather than run uncapped.
    pub fn board_legacy_budget_usd(&self, board_id: &str) -> Result<Option<f64>> {
        let conn = self.conn.lock();
        let limit: Option<f64> = conn
            .query_row(
                "SELECT max_budget_usd FROM boards WHERE id = ?1",
                params![board_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(limit.filter(|v| !v.is_finite() || *v != 0.0))
    }

    pub fn list_boards(&self, limit: usize, offset: usize) -> Result<Vec<SwarmBoard>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM boards ORDER BY updated_at DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], row_to_board)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_board_status(&self, board_id: &str, status: BoardStatus) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE boards SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status.as_str(), Utc::now().to_rfc3339(), board_id],
        )?;
        Ok(())
    }

    pub fn upsert_board_agent(&self, a: &BoardAgent) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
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
            params![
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
                a.created_at.to_rfc3339(),
                a.last_active_at.map(|d| d.to_rfc3339()),
            ],
        )?;
        Ok(())
    }

    pub fn get_board_agent(&self, board_id: &str, handle: &str) -> Result<BoardAgent> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT * FROM board_agents WHERE board_id = ?1 AND handle = ?2",
            params![board_id, handle],
            row_to_board_agent,
        )
        .optional()?
        .ok_or_else(|| LegatusError::NotFound(format!("agent '@{handle}' on board '{board_id}'")))
    }

    pub fn list_board_agents(&self, board_id: &str) -> Result<Vec<BoardAgent>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM board_agents WHERE board_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![board_id], row_to_board_agent)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_board_agent_state(
        &self,
        board_id: &str,
        handle: &str,
        state: BoardAgentState,
    ) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE board_agents SET state = ?1, last_active_at = ?2 WHERE board_id = ?3 AND handle = ?4",
            params![state.as_str(), Utc::now().to_rfc3339(), board_id, handle],
        )?;
        Ok(())
    }

    pub fn increment_agent_received(&self, board_id: &str, handle: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE board_agents SET messages_received = messages_received + 1 WHERE board_id = ?1 AND handle = ?2",
            params![board_id, handle],
        )?;
        Ok(())
    }

    /// Advance an agent's read watermark without changing session or stats.
    pub fn advance_board_agent_seq(&self, board_id: &str, handle: &str, seq: u64) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE board_agents SET last_seen_seq = MAX(last_seen_seq, ?1)
             WHERE board_id = ?2 AND handle = ?3",
            params![seq as i64, board_id, handle],
        )?;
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
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE board_agents SET last_seen_seq = MAX(last_seen_seq, ?1)
             WHERE board_id = ?2 AND handle = ?3",
            params![last_seen_seq as i64, board_id, handle],
        )?;
        if let Some((provider, session_id)) = session {
            tx.execute(
                "UPDATE board_agents SET last_provider = ?1, session_id = ?2
                 WHERE board_id = ?3 AND handle = ?4",
                params![provider, session_id, board_id, handle],
            )?;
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
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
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
            params![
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
            ],
        )?;
        tx.execute(
            r#"
            UPDATE boards
            SET input_tokens = input_tokens + ?1,
                output_tokens = output_tokens + ?2,
                cached_tokens = cached_tokens + ?3,
                num_turns = num_turns + ?4,
                updated_at = ?5
            WHERE id = ?6
            "#,
            params![
                usage.input_tokens as i64,
                usage.output_tokens as i64,
                usage.cached_tokens as i64,
                usage.num_turns as i64,
                now,
                board_id,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn insert_board_message(&self, mut msg: BoardMessage) -> Result<BoardMessage> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let next_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM board_messages WHERE board_id = ?1",
            params![msg.board_id],
            |r| r.get(0),
        )?;
        msg.seq = next_seq as u64;
        let mentions_json = serde_json::to_string(&msg.mentions)?;
        tx.execute(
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
            params![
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
                msg.created_at.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "UPDATE boards SET message_count = message_count + 1, updated_at = ?1 WHERE id = ?2",
            params![msg.created_at.to_rfc3339(), msg.board_id],
        )?;
        tx.commit()?;
        Ok(msg)
    }

    pub fn list_board_messages(
        &self,
        board_id: &str,
        since_seq: u64,
        limit: usize,
    ) -> Result<Vec<BoardMessage>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM board_messages WHERE board_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![board_id, since_seq as i64, limit as i64],
            row_to_board_message,
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_board_detail(&self, board_id: &str) -> Result<BoardDetail> {
        let board = self.get_board(board_id)?;
        let agents = self.list_board_agents(board_id)?;
        let messages = self.list_board_messages(board_id, 0, 1000)?;
        Ok(BoardDetail {
            board,
            agents,
            messages,
        })
    }

    /// Build a live Replit-style swarm communication graph across all boards (or a single board).
    pub fn build_swarm_graph(&self, board_filter: Option<&str>) -> Result<SwarmGraph> {
        let boards = match board_filter {
            Some(bid) => vec![self.get_board(bid)?],
            None => self.list_boards(500, 0)?,
        };

        let mut board_nodes = Vec::new();
        let mut agent_nodes = Vec::new();
        let mut edge_map: std::collections::BTreeMap<(String, String, String), (u64, DateTime<Utc>)> =
            std::collections::BTreeMap::new();
        let mut dept_map: std::collections::BTreeMap<String, DepartmentSummary> =
            std::collections::BTreeMap::new();

        let mut total_working = 0usize;
        let mut total_waiting = 0usize;
        let mut total_messages = 0u64;

        for b in &boards {
            let agents = self.list_board_agents(&b.id)?;
            let messages = self.list_board_messages(&b.id, 0, 5000)?;

            let working_in_board = agents
                .iter()
                .filter(|a| a.state == BoardAgentState::Working)
                .count();
            let waiting_in_board = agents
                .iter()
                .filter(|a| a.state == BoardAgentState::Waiting)
                .count();

            total_working += working_in_board;
            total_waiting += waiting_in_board;
            total_messages += b.message_count;

            board_nodes.push(GraphBoardNode {
                id: b.id.clone(),
                name: b.name.clone(),
                department: b.department.clone(),
                status: b.status,
                agent_count: agents.len(),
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
            dept.agent_count += agents.len();
            dept.message_count += b.message_count;

            for a in &agents {
                agent_nodes.push(GraphAgentNode {
                    id: a.id.clone(),
                    board_id: a.board_id.clone(),
                    handle: a.handle.clone(),
                    role: a.role.clone(),
                    department: a.department.clone(),
                    route: a.route.clone(),
                    provider: a.last_provider.clone(),
                    state: a.state,
                    messages_sent: a.messages_sent,
                    messages_received: a.messages_received,
                });
            }

            let known_handles: Vec<String> = agents.iter().map(|a| a.handle.clone()).collect();
            for m in &messages {
                for target in &m.mentions {
                    if target == "all" {
                        for h in &known_handles {
                            if h != &m.sender {
                                let key = (b.id.clone(), m.sender.clone(), h.clone());
                                let entry = edge_map.entry(key).or_insert((0, m.created_at));
                                entry.0 += 1;
                                if m.created_at > entry.1 {
                                    entry.1 = m.created_at;
                                }
                            }
                        }
                    } else if target != &m.sender {
                        let key = (b.id.clone(), m.sender.clone(), target.clone());
                        let entry = edge_map.entry(key).or_insert((0, m.created_at));
                        entry.0 += 1;
                        if m.created_at > entry.1 {
                            entry.1 = m.created_at;
                        }
                    }
                }
            }
        }

        let edges: Vec<GraphEdge> = edge_map
            .into_iter()
            .map(|((board_id, source, target), (weight, last_message_at))| GraphEdge {
                board_id,
                source,
                target,
                weight,
                last_message_at,
            })
            .collect();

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

/// Mark what a closed Legatus left behind, so nothing looks busy forever.
fn close_unfinished_work(conn: &Connection) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "UPDATE missions SET status = 'cancelled', error = ?1, completed_at = ?2
         WHERE status NOT IN ('completed', 'failed', 'cancelled')",
        params![CLOSED, now],
    )?;
    conn.execute(
        "UPDATE tasks SET status = 'cancelled', error = ?1, completed_at = ?2
         WHERE status NOT IN ('completed', 'failed', 'skipped', 'cancelled')",
        params![CLOSED, now],
    )?;
    conn.execute("UPDATE board_agents SET state = 'waiting' WHERE state = 'working'", [])?;
    Ok(())
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn row_topology(r: &rusqlite::Row<'_>) -> rusqlite::Result<Topology> {
    let topology: String = r.get("topology")?;
    Ok(serde_json::from_str(&format!("\"{topology}\"")).unwrap_or(Topology::Legion))
}

fn row_to_mission(r: &rusqlite::Row<'_>) -> rusqlite::Result<Mission> {
    let topology = row_topology(r)?;
    let status_str: String = r.get("status")?;
    let config_str: String = r.get("config_json")?;
    let created_str: String = r.get("created_at")?;
    let started_str: Option<String> = r.get("started_at")?;
    let completed_str: Option<String> = r.get("completed_at")?;

    Ok(Mission {
        id: r.get("id")?,
        title: r.get("title")?,
        objective: r.get("objective")?,
        topology,
        status: MissionStatus::from_str_lossy(&status_str),
        working_dir: r.get("working_dir")?,
        commander_route: r.get("commander_route")?,
        worker_route: r.get("worker_route")?,
        critic_route: r.get("critic_route")?,
        max_concurrency: r.get::<_, i64>("max_concurrency")? as usize,
        enable_critic: r.get::<_, i32>("enable_critic")? != 0,
        max_revisions: r.get::<_, i64>("max_revisions")? as u32,
        final_output: r.get("final_output")?,
        error: r.get("error")?,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>("input_tokens")? as u64,
            output_tokens: r.get::<_, i64>("output_tokens")? as u64,
            cached_tokens: r.get::<_, i64>("cached_tokens")? as u64,
            num_turns: r.get::<_, i64>("num_turns")? as u32,
        },
        config_json: serde_json::from_str(&config_str).unwrap_or(Value::Null),
        created_at: parse_dt(&created_str),
        started_at: started_str.as_deref().map(parse_dt),
        completed_at: completed_str.as_deref().map(parse_dt),
    })
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskNode> {
    let deps_str: String = r.get("depends_on_json")?;
    let status_str: String = r.get("status")?;
    let created_str: String = r.get("created_at")?;
    let started_str: Option<String> = r.get("started_at")?;
    let completed_str: Option<String> = r.get("completed_at")?;
    let use_wt: Option<i32> = r.get("use_worktree")?;

    Ok(TaskNode {
        id: r.get("id")?,
        mission_id: r.get("mission_id")?,
        key: r.get("task_key")?,
        title: r.get("title")?,
        description: r.get("description")?,
        role: r.get("role")?,
        route: r.get("route")?,
        model_override: r.get("model_override")?,
        depends_on: serde_json::from_str(&deps_str).unwrap_or_default(),
        verification_criteria: r.get("verification_criteria")?,
        system_prompt: r.get("system_prompt")?,
        working_dir: r.get("working_dir")?,
        use_worktree: use_wt.map(|v| v != 0),
        priority: r.get("priority")?,
        status: TaskStatus::from_str_lossy(&status_str),
        attempts: r.get::<_, i64>("attempts")? as u32,
        revisions: r.get::<_, i64>("revisions")? as u32,
        assigned_provider: r.get("assigned_provider")?,
        assigned_model: r.get("assigned_model")?,
        session_id: r.get("session_id")?,
        output: r.get("output")?,
        critic_feedback: r.get("critic_feedback")?,
        error: r.get("error")?,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>("input_tokens")? as u64,
            output_tokens: r.get::<_, i64>("output_tokens")? as u64,
            cached_tokens: r.get::<_, i64>("cached_tokens")? as u64,
            num_turns: r.get::<_, i64>("num_turns")? as u32,
        },
        created_at: parse_dt(&created_str),
        started_at: started_str.as_deref().map(parse_dt),
        completed_at: completed_str.as_deref().map(parse_dt),
    })
}

fn row_to_agent_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentRun> {
    let created_str: String = r.get("created_at")?;
    Ok(AgentRun {
        id: r.get("id")?,
        mission_id: r.get("mission_id")?,
        task_id: r.get("task_id")?,
        agent_name: r.get("agent_name")?,
        phase: r.get("phase")?,
        route: r.get("route")?,
        provider: r.get("provider")?,
        model: r.get("model")?,
        session_id: r.get("session_id")?,
        status: r.get("status")?,
        duration_ms: r.get::<_, i64>("duration_ms")? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>("input_tokens")? as u64,
            output_tokens: r.get::<_, i64>("output_tokens")? as u64,
            cached_tokens: r.get::<_, i64>("cached_tokens")? as u64,
            num_turns: r.get::<_, i64>("num_turns")? as u32,
        },
        output_preview: r.get("output_preview")?,
        error: r.get("error")?,
        created_at: parse_dt(&created_str),
    })
}

fn row_to_board(r: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmBoard> {
    let status_str: String = r.get("status")?;
    let created_str: String = r.get("created_at")?;
    let updated_str: String = r.get("updated_at")?;
    Ok(SwarmBoard {
        id: r.get("id")?,
        name: r.get("name")?,
        department: r.get("department")?,
        goal: r.get("goal")?,
        working_dir: r.get("working_dir")?,
        status: BoardStatus::from_str_lossy(&status_str),
        max_concurrency: r.get::<_, i64>("max_concurrency")? as usize,
        max_messages: r.get::<_, i64>("max_messages")? as u64,
        max_hops: r.get::<_, i64>("max_hops")? as u32,
        message_count: r.get::<_, i64>("message_count")? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>("input_tokens")? as u64,
            output_tokens: r.get::<_, i64>("output_tokens")? as u64,
            cached_tokens: r.get::<_, i64>("cached_tokens")? as u64,
            num_turns: r.get::<_, i64>("num_turns")? as u32,
        },
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_board_agent(r: &rusqlite::Row<'_>) -> rusqlite::Result<BoardAgent> {
    let state_str: String = r.get("state")?;
    let created_str: String = r.get("created_at")?;
    let active_str: Option<String> = r.get("last_active_at")?;
    let use_wt: Option<i32> = r.get("use_worktree")?;
    Ok(BoardAgent {
        id: r.get("id")?,
        board_id: r.get("board_id")?,
        handle: r.get("handle")?,
        role: r.get("role")?,
        department: r.get("department")?,
        route: r.get("route")?,
        model_override: r.get("model_override")?,
        system_prompt: r.get("system_prompt")?,
        working_dir: r.get("working_dir")?,
        use_worktree: use_wt.map(|v| v != 0),
        state: BoardAgentState::from_str_lossy(&state_str),
        session_id: r.get("session_id")?,
        last_provider: r.get("last_provider")?,
        last_model: r.get("last_model")?,
        last_seen_seq: r.get::<_, i64>("last_seen_seq")? as u64,
        messages_sent: r.get::<_, i64>("messages_sent")? as u64,
        messages_received: r.get::<_, i64>("messages_received")? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>("input_tokens")? as u64,
            output_tokens: r.get::<_, i64>("output_tokens")? as u64,
            cached_tokens: r.get::<_, i64>("cached_tokens")? as u64,
            num_turns: r.get::<_, i64>("num_turns")? as u32,
        },
        created_at: parse_dt(&created_str),
        last_active_at: active_str.as_deref().map(parse_dt),
    })
}

fn row_to_board_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<BoardMessage> {
    let mentions_str: String = r.get("mentions_json")?;
    let created_str: String = r.get("created_at")?;
    Ok(BoardMessage {
        id: r.get("id")?,
        board_id: r.get("board_id")?,
        seq: r.get::<_, i64>("seq")? as u64,
        sender: r.get("sender")?,
        sender_kind: r.get("sender_kind")?,
        mentions: serde_json::from_str(&mentions_str).unwrap_or_default(),
        content: r.get("content")?,
        hop_depth: r.get::<_, i64>("hop_depth")? as u32,
        provider: r.get("provider")?,
        model: r.get("model")?,
        duration_ms: r.get::<_, i64>("duration_ms")? as u64,
        usage: UsageStats {
            input_tokens: r.get::<_, i64>("input_tokens")? as u64,
            output_tokens: r.get::<_, i64>("output_tokens")? as u64,
            cached_tokens: r.get::<_, i64>("cached_tokens")? as u64,
            num_turns: r.get::<_, i64>("num_turns")? as u32,
        },
        created_at: parse_dt(&created_str),
    })
}
