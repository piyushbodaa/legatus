use crate::models::{
    BoardDetail, CreateBoardRequest, EnlistAgentRequest, Mission, MissionDetail,
    PostBoardMessageRequest, SwarmBoard, SwarmEvent, SwarmEventKind, SwarmGraph,
};
use crate::orchestrator::OrchestratorEngine;
use crate::router::{ProviderRuntimeStatus, RouteSummary};
use crate::store::SystemStats;
use crate::tui::theme::{detect_git_branch, display_cwd};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

pub const CLI_ROUTE_PRESETS: &[&str] = &[
    "grok-cli",
    "codex-cli",
    "claude-cli",
    "agy-cli",
    "muse-cli",
    "hermes-cli",
    "cli-legion",
    "mock",
];

pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/swarm", "Start 6-CLI swarm (grok, codex, claude, agy, muse, hermes)"),
    ("/demo", "Launch offline 3-department demo swarm ($0)"),
    ("/dashboard", "Open Agent Dashboard view"),
    ("/graph", "Open Swarm Topology graph"),
    ("/galaxy", "Open Global Department Galaxy graph"),
    ("/enlist", "Enlist agent: /enlist <handle> <grok|codex|claude|agy|muse|hermes>"),
    ("/new", "New swarm board wizard"),
    ("/board", "Open active Message Board conversation"),
    ("/pause", "Pause or resume active board"),
    ("/stop", "Stop active board & cancel running agents"),
    ("/welcome", "Return to welcome screen"),
    ("/help", "Show keyboard shortcuts"),
    ("/quit", "Quit Legatus"),
];

/// Welcome screen menu rows (exact Grok Build `welcome/menu.rs` pattern: `label ... shortcut`).
pub const WELCOME_MENU_ITEMS: &[(&str, &str)] = &[
    ("ctrl+n", "New swarm"),
    ("ctrl+d", "Demo swarm ($0)"),
    ("ctrl+a", "Agent dashboard"),
    ("ctrl+g", "Swarm graph"),
    ("ctrl+q", "Quit"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Welcome,
    Board,
    Dashboard,
    Graph,
}

impl ActiveTab {
    pub const ALL: &'static [ActiveTab] = &[
        ActiveTab::Welcome,
        ActiveTab::Board,
        ActiveTab::Dashboard,
        ActiveTab::Graph,
    ];

    pub fn next(&self) -> Self {
        match self {
            Self::Welcome => Self::Dashboard,
            Self::Dashboard => Self::Board,
            Self::Board => Self::Graph,
            Self::Graph => Self::Dashboard,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphScope {
    ActiveBoard,
    GlobalGalaxy,
}

#[derive(Debug, Clone)]
pub enum Modal {
    None,
    Help,
    Enlist(EnlistForm),
    NewBoard(NewBoardForm),
}

#[derive(Debug, Clone)]
pub struct EnlistForm {
    pub handle: String,
    pub role: String,
    pub route_idx: usize,
    pub brief: String,
    pub field: usize,
}

impl Default for EnlistForm {
    fn default() -> Self {
        Self {
            handle: String::new(),
            role: "engineer".to_string(),
            route_idx: 0,
            brief: String::new(),
            field: 0,
        }
    }
}

impl EnlistForm {
    pub fn selected_route(&self) -> &'static str {
        CLI_ROUTE_PRESETS[self.route_idx % CLI_ROUTE_PRESETS.len()]
    }
}

#[derive(Debug, Clone)]
pub struct NewBoardForm {
    pub name: String,
    pub department: String,
    pub goal: String,
    pub preset_idx: usize,
    pub initial_msg: String,
    pub field: usize,
}

impl Default for NewBoardForm {
    fn default() -> Self {
        Self {
            name: String::new(),
            department: "EPD".to_string(),
            goal: String::new(),
            preset_idx: 0,
            initial_msg: String::new(),
            field: 0,
        }
    }
}

impl NewBoardForm {
    pub const PRESETS: &'static [&'static str] = &[
        "6-CLI Swarm (grok · codex · claude · agy · muse · hermes)",
        "Core Trio (grok · codex · claude)",
        "Offline Sim Squad (3 mock agents · $0)",
        "Empty Board",
    ];

    pub fn preset_label(&self) -> &'static str {
        Self::PRESETS[self.preset_idx % Self::PRESETS.len()]
    }
}

#[derive(Debug, Clone)]
pub struct EdgePulse {
    pub board_id: String,
    pub source: String,
    pub target: String,
    pub created_at: Instant,
    pub duration_secs: f64,
}

impl EdgePulse {
    pub fn progress(&self) -> Option<f64> {
        let elapsed = self.created_at.elapsed().as_secs_f64();
        if elapsed >= self.duration_secs {
            None
        } else {
            Some(elapsed / self.duration_secs)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActivityLine {
    pub timestamp: DateTime<Utc>,
    pub agent: String,
    pub kind: SwarmEventKind,
    pub text: String,
}

pub struct TuiApp {
    pub engine: OrchestratorEngine,
    pub tab: ActiveTab,
    pub graph_scope: GraphScope,
    pub modal: Modal,
    pub tick: u64,
    pub should_quit: bool,

    // Cached environment metadata (like Grok Build's `location_parts`)
    pub cwd_display: String,
    pub git_branch: Option<String>,

    // Welcome screen menu selection
    pub welcome_menu_idx: usize,

    // Cached snapshots refreshed from SQLite + router
    pub boards: Vec<SwarmBoard>,
    pub active_board_idx: usize,
    pub active_board: Option<BoardDetail>,
    pub graph_board: Option<SwarmGraph>,
    pub graph_global: Option<SwarmGraph>,
    pub providers: Vec<ProviderRuntimeStatus>,
    pub routes: Vec<RouteSummary>,
    pub missions: Vec<Mission>,
    pub selected_mission_idx: usize,
    pub selected_mission_detail: Option<MissionDetail>,
    pub stats: Option<SystemStats>,

    // Selection, scroll & always-ready prompt bar
    pub selected_agent_idx: usize,
    pub board_scroll_offset: u16,
    pub follow_tail: bool,
    pub composer_input: String,
    pub autocomplete_idx: usize,

    // Live telemetry
    pub recent_activity: VecDeque<ActivityLine>,
    pub agent_streams: HashMap<String, VecDeque<String>>,
    pub pulses: Vec<EdgePulse>,
    pub status_banner: Option<(String, Instant)>,
}

impl TuiApp {
    pub fn new(engine: OrchestratorEngine, initial_board_id: Option<&str>) -> Self {
        let mut app = Self {
            engine,
            tab: ActiveTab::Welcome,
            graph_scope: GraphScope::ActiveBoard,
            modal: Modal::None,
            tick: 0,
            should_quit: false,
            cwd_display: display_cwd(),
            git_branch: detect_git_branch(),
            welcome_menu_idx: 0,
            boards: Vec::new(),
            active_board_idx: 0,
            active_board: None,
            graph_board: None,
            graph_global: None,
            providers: Vec::new(),
            routes: Vec::new(),
            missions: Vec::new(),
            selected_mission_idx: 0,
            selected_mission_detail: None,
            stats: None,
            selected_agent_idx: 0,
            board_scroll_offset: 0,
            follow_tail: true,
            composer_input: String::new(),
            autocomplete_idx: 0,
            recent_activity: VecDeque::with_capacity(60),
            agent_streams: HashMap::new(),
            pulses: Vec::new(),
            status_banner: None,
        };

        app.refresh_data();
        if let Some(bid) = initial_board_id
            && let Some(idx) = app.boards.iter().position(|b| b.id == bid)
        {
            app.active_board_idx = idx;
            app.tab = ActiveTab::Board;
            app.refresh_data();
        }
        app
    }

    pub fn set_banner(&mut self, msg: impl Into<String>) {
        self.status_banner = Some((msg.into(), Instant::now()));
    }

    pub fn active_banner(&self) -> Option<&str> {
        self.status_banner.as_ref().and_then(|(msg, ts)| {
            if ts.elapsed().as_secs() < 5 {
                Some(msg.as_str())
            } else {
                None
            }
        })
    }

    pub fn refresh_data(&mut self) {
        let prev_board_id = self.boards.get(self.active_board_idx).map(|b| b.id.clone());

        self.boards = self.engine.store.list_boards(200, 0).unwrap_or_default();
        if let Some(pid) = prev_board_id
            && let Some(idx) = self.boards.iter().position(|b| b.id == pid)
        {
            self.active_board_idx = idx;
        }
        if !self.boards.is_empty() && self.active_board_idx >= self.boards.len() {
            self.active_board_idx = 0;
        }

        if let Some(b) = self.boards.get(self.active_board_idx) {
            let bid = b.id.clone();
            self.active_board = self.engine.store.get_board_detail(&bid).ok();
            self.graph_board = self.engine.boards.graph(Some(&bid)).ok();
            if let Some(detail) = &self.active_board
                && !detail.agents.is_empty()
                && self.selected_agent_idx >= detail.agents.len()
            {
                self.selected_agent_idx = detail.agents.len() - 1;
            }
        } else {
            self.active_board = None;
            self.graph_board = None;
        }

        self.graph_global = self.engine.boards.graph(None).ok();
        self.providers = self.engine.router.provider_statuses();
        self.routes = self.engine.router.route_summaries();
        self.missions = self.engine.store.list_missions(50, 0).unwrap_or_default();
        if !self.missions.is_empty() && self.selected_mission_idx >= self.missions.len() {
            self.selected_mission_idx = self.missions.len() - 1;
        }
        self.selected_mission_detail = self
            .missions
            .get(self.selected_mission_idx)
            .and_then(|m| self.engine.store.get_mission_detail(&m.id).ok());
        self.stats = self.engine.store.get_system_stats().ok();
    }

    pub fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.pulses.retain(|p| p.progress().is_some());
        if self.tick.is_multiple_of(8) {
            self.refresh_data();
        }
    }

    pub fn on_swarm_event(&mut self, ev: SwarmEvent) {
        let agent_name = ev
            .agent
            .clone()
            .unwrap_or_else(|| "legatus".to_string());

        if matches!(ev.kind, SwarmEventKind::AgentChunk) {
            let buf = self
                .agent_streams
                .entry(agent_name)
                .or_insert_with(|| VecDeque::with_capacity(80));
            for line in ev.message.lines() {
                if buf.len() >= 80 {
                    buf.pop_front();
                }
                buf.push_back(line.to_string());
            }
            return;
        }

        if matches!(ev.kind, SwarmEventKind::AgentToolUse) {
            let buf = self
                .agent_streams
                .entry(agent_name.clone())
                .or_insert_with(|| VecDeque::with_capacity(80));
            if buf.len() >= 80 {
                buf.pop_front();
            }
            buf.push_back(format!("↳ {}", ev.message));
        }

        if matches!(ev.kind, SwarmEventKind::BoardMessagePosted)
            && let Some(mentions) = ev.data.get("mentions").and_then(|v| v.as_array())
        {
            let sender = ev
                .data
                .get("sender")
                .and_then(|v| v.as_str())
                .unwrap_or(&agent_name)
                .to_string();
            let board_id = ev.mission_id.clone();
            for m in mentions {
                if let Some(target) = m.as_str() {
                    if target == "all" {
                        if let Some(detail) = &self.active_board
                            && detail.board.id == board_id
                        {
                            for a in &detail.agents {
                                if a.handle != sender {
                                    self.pulses.push(EdgePulse {
                                        board_id: board_id.clone(),
                                        source: sender.clone(),
                                        target: a.handle.clone(),
                                        created_at: Instant::now(),
                                        duration_secs: 2.2,
                                    });
                                }
                            }
                        }
                    } else {
                        self.pulses.push(EdgePulse {
                            board_id: board_id.clone(),
                            source: sender.clone(),
                            target: target.to_string(),
                            created_at: Instant::now(),
                            duration_secs: 2.2,
                        });
                    }
                }
            }
        }

        if self.recent_activity.len() >= 60 {
            self.recent_activity.pop_front();
        }
        self.recent_activity.push_back(ActivityLine {
            timestamp: ev.timestamp,
            agent: agent_name,
            kind: ev.kind,
            text: ev.message,
        });

        if matches!(
            ev.kind,
            SwarmEventKind::BoardCreated
                | SwarmEventKind::BoardAgentEnlisted
                | SwarmEventKind::BoardAgentStateChanged
                | SwarmEventKind::BoardMessagePosted
                | SwarmEventKind::BoardStatusChanged
                | SwarmEventKind::MissionCreated
                | SwarmEventKind::MissionCompleted
                | SwarmEventKind::MissionFailed
                | SwarmEventKind::TaskCompleted
                | SwarmEventKind::TaskStarted
        ) {
            self.refresh_data();
        }
    }

    pub fn select_next_board(&mut self) {
        if !self.boards.is_empty() {
            self.active_board_idx = (self.active_board_idx + 1) % self.boards.len();
            self.selected_agent_idx = 0;
            self.board_scroll_offset = 0;
            self.follow_tail = true;
            self.refresh_data();
        }
    }

    pub fn select_prev_board(&mut self) {
        if !self.boards.is_empty() {
            self.active_board_idx =
                (self.active_board_idx + self.boards.len() - 1) % self.boards.len();
            self.selected_agent_idx = 0;
            self.board_scroll_offset = 0;
            self.follow_tail = true;
            self.refresh_data();
        }
    }

    pub fn select_next_item(&mut self) {
        match self.tab {
            ActiveTab::Welcome => {
                self.welcome_menu_idx = (self.welcome_menu_idx + 1) % WELCOME_MENU_ITEMS.len();
            }
            ActiveTab::Dashboard | ActiveTab::Board | ActiveTab::Graph => {
                if let Some(detail) = &self.active_board
                    && !detail.agents.is_empty()
                {
                    self.selected_agent_idx = (self.selected_agent_idx + 1) % detail.agents.len();
                }
            }
        }
    }

    pub fn select_prev_item(&mut self) {
        match self.tab {
            ActiveTab::Welcome => {
                self.welcome_menu_idx =
                    (self.welcome_menu_idx + WELCOME_MENU_ITEMS.len() - 1) % WELCOME_MENU_ITEMS.len();
            }
            ActiveTab::Dashboard | ActiveTab::Board | ActiveTab::Graph => {
                if let Some(detail) = &self.active_board
                    && !detail.agents.is_empty()
                {
                    self.selected_agent_idx =
                        (self.selected_agent_idx + detail.agents.len() - 1) % detail.agents.len();
                }
            }
        }
    }

    pub fn activate_welcome_menu(&mut self) {
        match self.welcome_menu_idx {
            0 => self.modal = Modal::NewBoard(NewBoardForm::default()),
            1 => {
                self.launch_demo_swarm();
                self.tab = ActiveTab::Board;
            }
            2 => self.tab = ActiveTab::Dashboard,
            3 => self.tab = ActiveTab::Graph,
            4 => self.should_quit = true,
            _ => {}
        }
    }

    pub fn matching_slash_commands(&self) -> Vec<(&'static str, &'static str)> {
        let trimmed = self.composer_input.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains(' ') {
            return Vec::new();
        }
        SLASH_COMMANDS
            .iter()
            .copied()
            .filter(|(cmd, _)| cmd.starts_with(trimmed))
            .collect()
    }

    pub fn submit_composer(&mut self) {
        let raw = self.composer_input.trim().to_string();
        if raw.is_empty() {
            if self.tab == ActiveTab::Welcome {
                self.activate_welcome_menu();
            } else if self.tab == ActiveTab::Dashboard && self.active_board.is_some() {
                self.tab = ActiveTab::Board;
            }
            return;
        }
        self.composer_input.clear();
        self.autocomplete_idx = 0;

        if raw.starts_with('/') {
            self.handle_slash_command(&raw);
            return;
        }

        // If on Welcome screen or no board yet, spin up the 6-CLI board and start immediately!
        if self.active_board.is_none() || self.tab == ActiveTab::Welcome {
            let objective = raw.clone();
            let title: String = objective.chars().take(30).collect();
            let content = if objective.contains('@') {
                objective.clone()
            } else {
                format!("@grok @agy {objective}")
            };
            self.spawn_six_cli_board(&title, "EPD", &objective, Some(content));
            self.tab = ActiveTab::Board;
            return;
        }

        let Some(detail) = self.active_board.clone() else {
            return;
        };

        let content = if raw.contains('@') {
            raw
        } else if let Some(first) = detail.agents.first() {
            format!("@{} {}", first.handle, raw)
        } else {
            raw
        };

        match self.engine.boards.post_message(
            &detail.board.id,
            PostBoardMessageRequest {
                sender: "human".to_string(),
                sender_kind: "human".to_string(),
                content,
            },
        ) {
            Ok(msg) => {
                self.follow_tail = true;
                self.tab = ActiveTab::Board;
                if !msg.mentions.is_empty() {
                    self.set_banner(format!("waking @{}", msg.mentions.join(", @")));
                }
                self.refresh_data();
            }
            Err(e) => self.set_banner(format!("error: {e}")),
        }
    }

    fn handle_slash_command(&mut self, raw: &str) {
        let mut parts = raw.splitn(2, ' ');
        let cmd = parts.next().unwrap_or("").to_lowercase();
        let rest = parts.next().unwrap_or("").trim();

        match cmd.as_str() {
            "/demo" => {
                self.launch_demo_swarm();
                self.tab = ActiveTab::Board;
            }
            "/swarm" => {
                let goal = if rest.is_empty() {
                    "Collaborate on this repository".to_string()
                } else {
                    rest.to_string()
                };
                let title = if rest.is_empty() {
                    format!("Swarm #{}", self.boards.len() + 1)
                } else {
                    rest.chars().take(28).collect()
                };
                let opening = (!rest.is_empty())
                    .then(|| format!("@grok @agy plan and coordinate the swarm for: {rest}"));
                self.spawn_six_cli_board(&title, "EPD", &goal, opening);
                self.tab = ActiveTab::Board;
            }
            "/new" => {
                if rest.is_empty() {
                    self.modal = Modal::NewBoard(NewBoardForm::default());
                } else {
                    self.spawn_six_cli_board(rest, "EPD", "", None);
                    self.tab = ActiveTab::Board;
                }
            }
            "/enlist" => {
                if rest.is_empty() {
                    self.modal = Modal::Enlist(EnlistForm::default());
                    return;
                }
                let args: Vec<&str> = rest.split_whitespace().collect();
                let handle = args.first().copied().unwrap_or("worker").to_string();
                let cli_arg = args.get(1).copied().unwrap_or("grok");
                let role = args.get(2).copied().unwrap_or("specialist").to_string();
                let route = normalize_cli_alias(cli_arg);

                let Some(board_id) = self.active_board.as_ref().map(|d| d.board.id.clone()) else {
                    self.set_banner("no active board — run /swarm or /new first");
                    return;
                };
                match self.engine.boards.enlist_agent(
                    &board_id,
                    EnlistAgentRequest {
                        handle,
                        role,
                        department: None,
                        route,
                        model_override: None,
                        system_prompt: None,
                        working_dir: None,
                        use_worktree: None,
                        initial_brief: None,
                    },
                ) {
                    Ok(a) => {
                        self.set_banner(format!("enlisted @{} ({})", a.handle, a.route));
                        self.refresh_data();
                    }
                    Err(e) => self.set_banner(format!("enlist error: {e}")),
                }
            }
            "/dashboard" | "/fleet" | "/agents" => self.tab = ActiveTab::Dashboard,
            "/graph" => {
                self.graph_scope = GraphScope::ActiveBoard;
                self.tab = ActiveTab::Graph;
            }
            "/galaxy" => {
                self.graph_scope = GraphScope::GlobalGalaxy;
                self.tab = ActiveTab::Graph;
            }
            "/board" => {
                if self.active_board.is_some() {
                    self.tab = ActiveTab::Board;
                } else {
                    self.tab = ActiveTab::Welcome;
                }
            }
            "/welcome" | "/home" => self.tab = ActiveTab::Welcome,
            "/next" => self.select_next_board(),
            "/prev" => self.select_prev_board(),
            "/pause" | "/resume" => self.toggle_pause_active_board(),
            "/stop" => self.stop_active_board(),
            "/help" => self.modal = Modal::Help,
            "/quit" | "/exit" | "/q" => self.should_quit = true,
            _ => self.set_banner(format!("unknown command {cmd} — type /help")),
        }
    }

    pub fn spawn_six_cli_board(
        &mut self,
        name: &str,
        department: &str,
        goal: &str,
        initial_message: Option<String>,
    ) {
        let six_roster = vec![
            mk_enlist("grok", "build lead", "grok-cli"),
            mk_enlist("codex", "systems eng", "codex-cli"),
            mk_enlist("claude", "architect", "claude-cli"),
            mk_enlist("agy", "planner", "agy-cli"),
            mk_enlist("muse", "reviewer", "muse-cli"),
            mk_enlist("hermes", "automation", "hermes-cli"),
        ];

        match self.engine.boards.create_board(CreateBoardRequest {
            name: name.to_string(),
            department: department.to_string(),
            goal: goal.to_string(),
            working_dir: std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().to_string()),
            max_concurrency: None,
            max_messages: None,
            max_hops: Some(8),
            max_budget_usd: None,
            agents: six_roster,
            initial_message,
        }) {
            Ok(detail) => {
                self.refresh_data();
                if let Some(idx) = self.boards.iter().position(|b| b.id == detail.board.id) {
                    self.active_board_idx = idx;
                    self.refresh_data();
                }
                self.set_banner(format!(
                    "started 6-cli swarm '{}' (grok · codex · claude · agy · muse · hermes)",
                    detail.board.name
                ));
            }
            Err(e) => self.set_banner(format!("board error: {e}")),
        }
    }

    pub fn autocomplete(&mut self) {
        if self.composer_input.starts_with('/') && !self.composer_input.contains(' ') {
            let matches = self.matching_slash_commands();
            if !matches.is_empty() {
                let (chosen, _) = matches[self.autocomplete_idx % matches.len()];
                self.autocomplete_idx = self.autocomplete_idx.wrapping_add(1);
                self.composer_input = format!("{chosen} ");
                return;
            }
        }

        let mut handles: Vec<String> = self
            .active_board
            .as_ref()
            .map(|d| d.agents.iter().map(|a| a.handle.clone()).collect())
            .unwrap_or_else(|| {
                vec![
                    "grok".into(),
                    "codex".into(),
                    "claude".into(),
                    "agy".into(),
                    "muse".into(),
                    "hermes".into(),
                ]
            });
        handles.push("all".to_string());

        if let Some(at_pos) = self.composer_input.rfind('@') {
            let prefix = &self.composer_input[at_pos + 1..];
            if !prefix.contains(' ') {
                let matches: Vec<&String> = handles
                    .iter()
                    .filter(|h| h.starts_with(&prefix.to_lowercase()))
                    .collect();
                if !matches.is_empty() {
                    let chosen = matches[self.autocomplete_idx % matches.len()];
                    self.autocomplete_idx = self.autocomplete_idx.wrapping_add(1);
                    self.composer_input.truncate(at_pos);
                    self.composer_input.push('@');
                    self.composer_input.push_str(chosen);
                    self.composer_input.push(' ');
                    return;
                }
            }
        }

        let chosen = &handles[self.autocomplete_idx % handles.len()];
        self.autocomplete_idx = self.autocomplete_idx.wrapping_add(1);
        if !self.composer_input.is_empty() && !self.composer_input.ends_with(' ') {
            self.composer_input.push(' ');
        }
        self.composer_input.push('@');
        self.composer_input.push_str(chosen);
        self.composer_input.push(' ');
    }

    pub fn submit_enlist_modal(&mut self) {
        let Modal::Enlist(form) = self.modal.clone() else {
            return;
        };
        let Some(board_id) = self.active_board.as_ref().map(|d| d.board.id.clone()) else {
            self.set_banner("create a board first with ctrl+n or /swarm");
            self.modal = Modal::None;
            return;
        };
        let route = form.selected_route().to_string();
        match self.engine.boards.enlist_agent(
            &board_id,
            EnlistAgentRequest {
                handle: form.handle,
                role: form.role,
                department: None,
                route,
                model_override: None,
                system_prompt: None,
                working_dir: None,
                use_worktree: None,
                initial_brief: (!form.brief.trim().is_empty()).then_some(form.brief),
            },
        ) {
            Ok(a) => {
                self.modal = Modal::None;
                self.set_banner(format!("enlisted @{} via {}", a.handle, a.route));
                self.refresh_data();
            }
            Err(e) => self.set_banner(format!("enlist error: {e}")),
        }
    }

    pub fn submit_new_board_modal(&mut self) {
        let Modal::NewBoard(form) = self.modal.clone() else {
            return;
        };
        let name = if form.name.trim().is_empty() {
            format!("Swarm #{}", self.boards.len() + 1)
        } else {
            form.name.trim().to_string()
        };
        let dept = if form.department.trim().is_empty() {
            "EPD".to_string()
        } else {
            form.department.trim().to_string()
        };

        let agents = match form.preset_idx % NewBoardForm::PRESETS.len() {
            0 => vec![
                mk_enlist("grok", "build lead", "grok-cli"),
                mk_enlist("codex", "systems eng", "codex-cli"),
                mk_enlist("claude", "architect", "claude-cli"),
                mk_enlist("agy", "planner", "agy-cli"),
                mk_enlist("muse", "reviewer", "muse-cli"),
                mk_enlist("hermes", "automation", "hermes-cli"),
            ],
            1 => vec![
                mk_enlist("grok", "build lead", "grok-cli"),
                mk_enlist("codex", "systems eng", "codex-cli"),
                mk_enlist("claude", "architect", "claude-cli"),
            ],
            2 => vec![
                mk_enlist("architect", "architect", "mock"),
                mk_enlist("backend", "backend", "mock"),
                mk_enlist("reviewer", "reviewer", "mock"),
            ],
            _ => Vec::new(),
        };

        let initial_message = (!form.initial_msg.trim().is_empty()).then_some(form.initial_msg);

        match self.engine.boards.create_board(CreateBoardRequest {
            name,
            department: dept,
            goal: form.goal,
            working_dir: std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().to_string()),
            max_concurrency: None,
            max_messages: None,
            max_hops: Some(8),
            max_budget_usd: None,
            agents,
            initial_message,
        }) {
            Ok(detail) => {
                self.modal = Modal::None;
                self.tab = ActiveTab::Board;
                self.refresh_data();
                if let Some(idx) = self.boards.iter().position(|b| b.id == detail.board.id) {
                    self.active_board_idx = idx;
                    self.refresh_data();
                }
                self.set_banner(format!(
                    "created '{}' ({} agents)",
                    detail.board.name,
                    detail.agents.len()
                ));
            }
            Err(e) => self.set_banner(format!("create board error: {e}")),
        }
    }

    pub fn launch_demo_swarm(&mut self) {
        let demos = [
            (
                "Core Product",
                "EPD",
                "Design and ship distributed swarm runtime",
                vec![
                    mk_enlist("architect", "architect", "mock"),
                    mk_enlist("backend", "rust lead", "mock"),
                    mk_enlist("reviewer", "security", "mock"),
                    mk_enlist("perf", "optimizer", "mock"),
                ],
                "@architect kick off Core Product and coordinate @backend, @reviewer, and @perf",
            ),
            (
                "Security Ops",
                "Security",
                "Continuous sandbox & permission audit",
                vec![
                    mk_enlist("architect", "threat lead", "mock"),
                    mk_enlist("reviewer", "red team", "mock"),
                    mk_enlist("ops", "responder", "mock"),
                ],
                "@architect model CLI sandbox risks and ping @reviewer and @ops",
            ),
            (
                "Growth & DX",
                "Product",
                "CLI visuals & documentation polish",
                vec![
                    mk_enlist("backend", "dx writer", "mock"),
                    mk_enlist("reviewer", "ux critic", "mock"),
                ],
                "@backend draft quickstart guide and ask @reviewer for feedback",
            ),
        ];

        let mut first_id = None;
        for (name, dept, goal, agents, msg) in demos {
            if let Ok(detail) = self.engine.boards.create_board(CreateBoardRequest {
                name: name.to_string(),
                department: dept.to_string(),
                goal: goal.to_string(),
                working_dir: None,
                max_concurrency: Some(8),
                max_messages: Some(60),
                max_hops: Some(3),
                max_budget_usd: None,
                agents,
                initial_message: Some(msg.to_string()),
            }) && first_id.is_none()
            {
                first_id = Some(detail.board.id);
            }
        }

        self.refresh_data();
        if let Some(id) = first_id
            && let Some(idx) = self.boards.iter().position(|b| b.id == id)
        {
            self.active_board_idx = idx;
            self.refresh_data();
        }
        self.set_banner("demo swarm active ($0) — ctrl+g for graph, /galaxy for global view");
    }

    pub fn toggle_pause_active_board(&mut self) {
        let Some(detail) = &self.active_board else {
            return;
        };
        let bid = detail.board.id.clone();
        let res = match detail.board.status {
            crate::models::BoardStatus::Active => self.engine.boards.pause_board(&bid),
            _ => self.engine.boards.resume_board(&bid),
        };
        match res {
            Ok(b) => {
                self.set_banner(format!("board '{}' is {}", b.name, b.status.as_str()));
                self.refresh_data();
            }
            Err(e) => self.set_banner(format!("pause error: {e}")),
        }
    }

    pub fn stop_active_board(&mut self) {
        let Some(bid) = self.active_board.as_ref().map(|d| d.board.id.clone()) else {
            return;
        };
        match self.engine.boards.stop_board(&bid) {
            Ok(b) => {
                self.set_banner(format!("stopped board '{}'", b.name));
                self.refresh_data();
            }
            Err(e) => self.set_banner(format!("stop error: {e}")),
        }
    }
}

fn normalize_cli_alias(input: &str) -> String {
    match input.to_lowercase().as_str() {
        "grok" | "grok-build" => "grok-cli".to_string(),
        "codex" => "codex-cli".to_string(),
        "claude" | "claude-code" => "claude-cli".to_string(),
        "agy" | "antigravity" => "agy-cli".to_string(),
        "muse" | "muse-code" => "muse-cli".to_string(),
        "hermes" | "hermes-agent" => "hermes-cli".to_string(),
        "sim" => "mock".to_string(),
        other => other.to_string(),
    }
}

fn mk_enlist(handle: &str, role: &str, route: &str) -> EnlistAgentRequest {
    EnlistAgentRequest {
        handle: handle.to_string(),
        role: role.to_string(),
        department: None,
        route: route.to_string(),
        model_override: None,
        system_prompt: None,
        working_dir: None,
        use_worktree: None,
        initial_brief: None,
    }
}
