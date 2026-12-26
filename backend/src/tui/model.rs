//! What is going on in a campaign, put together from the events of its agents.

use crate::models::{
    BoardAgent, BoardAgentState, BoardDetail, BoardMessage, BoardStatus, Mission, MissionStatus,
    SwarmBoard, SwarmEvent, SwarmEventKind, TaskNode, TaskStatus, UsageStats,
};
use crate::tui::motion::Flow;
use crate::tui::text::without_directives;
use crate::army::Army;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// What an event refers to, read from the database before the event reaches the screen.
#[derive(Debug, Clone, Default)]
pub enum Extra {
    #[default]
    None,
    Mission(Box<Mission>),
    Task(Box<TaskNode>),
    Message(Box<BoardMessage>),
    Member(Box<BoardAgent>),
    Board(Box<SwarmBoard>),
}

/// Borrowed view of [`Extra`] so historical replay avoids deep-cloning tasks and missions.
#[derive(Debug, Clone, Copy, Default)]
pub enum ExtraRef<'a> {
    #[default]
    None,
    Mission(&'a Mission),
    Task(&'a TaskNode),
    Message(&'a BoardMessage),
    Member(&'a BoardAgent),
    Board(&'a SwarmBoard),
}

impl Extra {
    pub fn as_ref(&self) -> ExtraRef<'_> {
        match self {
            Self::None => ExtraRef::None,
            Self::Mission(m) => ExtraRef::Mission(m),
            Self::Task(t) => ExtraRef::Task(t),
            Self::Message(m) => ExtraRef::Message(m),
            Self::Member(m) => ExtraRef::Member(m),
            Self::Board(b) => ExtraRef::Board(b),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    /// Its turn has not come.
    #[default]
    Waiting,
    Working,
    /// Its work is being checked by the tribune.
    Review,
    Done,
    Failed,
    Stopped,
    /// On a board, ready to be named.
    Ready,
}

impl State {
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Working | Self::Review)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Quiet,
    Good,
    Warn,
    Bad,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub summary: String,
    /// Whether it went well. `None` while it is running.
    pub ok: Option<bool>,
    pub output: String,
}

/// One thing an agent was told, said or did.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Brief(String),
    Said(String),
    Tool(Tool),
    Note(Tone, String),
}

#[derive(Debug, Clone, Default)]
pub struct Agent {
    /// The task, the board agent, or the mission it commands.
    pub id: String,
    pub key: String,
    pub name: String,
    pub title: String,
    /// The order of the campaign it was called up for, counted from zero.
    pub order: usize,
    pub commands: bool,
    /// Keys of the agents whose work it needs first.
    pub after: Vec<String>,
    pub state: State,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// The provider the session belongs to, and its id.
    pub session: Option<(String, String)>,
    pub folder: Option<String>,
    pub started: Option<DateTime<Utc>>,
    pub ended: Option<DateTime<Utc>>,
    pub usage: UsageStats,
    pub steps: Vec<Step>,
    /// What it is writing at this moment.
    pub live: String,
    pub flow: Flow,
    live_chars: usize,
    shown_cache: (usize, usize),
    pub thinking: bool,
    /// Goes up whenever `steps` change.
    pub rev: u64,
}

impl Agent {
    pub fn seconds(&self, now: DateTime<Utc>) -> Option<u64> {
        let end = if self.state.is_busy() { now } else { self.ended? };
        Some((end - self.started?).num_seconds().max(0) as u64)
    }

    pub fn push_live(&mut self, chunk: &str) {
        self.live.push_str(chunk);
        self.live_chars += if chunk.is_ascii() {
            chunk.len()
        } else {
            chunk.chars().count()
        };
    }

    pub fn clear_live(&mut self) {
        self.live.clear();
        self.live_chars = 0;
        self.shown_cache = (0, 0);
        self.flow.restart();
    }

    pub fn restore_live(&mut self, live: String, flow: Flow) {
        self.live_chars = if live.is_ascii() {
            live.len()
        } else {
            live.chars().count()
        };
        self.live = live;
        self.flow = flow;
        self.shown_cache = (0, 0);
    }

    /// As much of what it is writing as has flowed onto the screen.
    pub fn writing(&self) -> &str {
        let shown = self.flow.shown();
        if shown == 0 {
            return "";
        }
        if self.live.is_ascii() {
            return &self.live[..shown.min(self.live.len())];
        }
        if shown >= self.live_chars && self.live_chars > 0 {
            return &self.live;
        }
        let (cached_chars, cached_bytes) = self.shown_cache;
        if cached_chars == shown && cached_bytes <= self.live.len() && self.live.is_char_boundary(cached_bytes) {
            return &self.live[..cached_bytes];
        }
        let end = self
            .live
            .char_indices()
            .nth(shown)
            .map_or(self.live.len(), |(i, _)| i);
        &self.live[..end]
    }

    /// Let more of it flow. With `all` it appears at once.
    pub fn flow_on(&mut self, all: bool) {
        let total = if self.live_chars == 0 && !self.live.is_empty() {
            self.live_chars = if self.live.is_ascii() {
                self.live.len()
            } else {
                self.live.chars().count()
            };
            self.live_chars
        } else {
            self.live_chars
        };
        if all {
            self.flow.skip_to(total);
            self.shown_cache = (total, self.live.len());
        } else {
            let target = self.flow.advance(total);
            if self.live.is_ascii() {
                self.shown_cache = (target, target.min(self.live.len()));
            } else if target >= total {
                self.shown_cache = (total, self.live.len());
            } else {
                let (prev_chars, prev_bytes) = self.shown_cache;
                if target >= prev_chars && prev_bytes <= self.live.len() && self.live.is_char_boundary(prev_bytes) {
                    let delta = target - prev_chars;
                    let end = self.live[prev_bytes..]
                        .char_indices()
                        .nth(delta)
                        .map_or(self.live.len(), |(i, _)| prev_bytes + i);
                    self.shown_cache = (target, end);
                } else {
                    let end = self
                        .live
                        .char_indices()
                        .nth(target)
                        .map_or(self.live.len(), |(i, _)| i);
                    self.shown_cache = (target, end);
                }
            }
        }
    }

    fn step(&mut self, step: Step) {
        self.steps.push(step);
        self.rev += 1;
    }

    /// Keep what it was writing as something it said.
    fn settle(&mut self) {
        let text = std::mem::take(&mut self.live);
        self.live_chars = 0;
        self.shown_cache = (0, 0);
        self.flow.restart();
        self.say(&text);
    }

    /// Something it said is complete. The same words may be announced again when its work
    /// is accepted, and are not repeated then. Plans have a place of their own.
    fn say(&mut self, text: &str) {
        let text = without_directives(text);
        if text.is_empty() || (self.commands && looks_like_json(&text)) {
            return;
        }
        let mut before = self
            .steps
            .iter()
            .rev()
            .take_while(|s| !matches!(s, Step::Tool(_) | Step::Brief(_)));
        if before.all(|s| !matches!(s, Step::Said(existing) if existing == &text)) {
            self.step(Step::Said(text));
        }
    }

    fn begin(&mut self, at: DateTime<Utc>) {
        self.state = State::Working;
        self.started = Some(at);
        self.ended = None;
        self.thinking = false;
        self.clear_live();
    }

    fn end(&mut self, state: State, at: DateTime<Utc>) {
        self.state = state;
        self.ended = Some(at);
        self.thinking = false;
        for step in &mut self.steps {
            if let Step::Tool(tool) = step {
                tool.ok.get_or_insert(state == State::Done || state == State::Ready);
            }
        }
        self.rev += 1;
    }

    /// The tool that is running, or the last one that ran.
    pub fn last_tool(&self) -> Option<&Tool> {
        self.steps.iter().rev().find_map(|s| match s {
            Step::Tool(tool) => Some(tool),
            _ => None,
        })
    }

    pub fn tools_used(&self) -> usize {
        self.steps.iter().filter(|s| matches!(s, Step::Tool(_))).count()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub key: String,
    pub title: String,
    pub after: Vec<String>,
}

/// One entry in the log of a campaign.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// What you asked for.
    Order(String),
    Plan { strategy: String, tasks: Vec<Planned> },
    /// An agent's finished work, or its message on a board.
    Dispatch { agent: usize, text: String, ok: bool },
    /// The answer to the whole order.
    Report { agent: usize, text: String },
    Note(Tone, String),
}

#[derive(Debug, Clone)]
pub struct Logged {
    pub entry: Entry,
    pub seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Planning,
    Fighting,
    Reporting,
    Done,
    /// There is a report, but some of the work was not done.
    Partial,
    Failed,
    Recalled,
    /// A board with nobody at work.
    Ready,
    Halted,
    Dismissed,
}

impl Phase {
    /// Whether the order in hand is still being carried out.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Planning | Self::Fighting | Self::Reporting)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Campaign {
    /// The board, or the first mission.
    pub id: String,
    pub is_board: bool,
    pub title: String,
    pub formation: &'static str,
    pub folder: Option<String>,
    /// The latest mission. Empty for a board.
    pub mission: String,
    pub phase: Phase,
    pub agents: Vec<Agent>,
    pub log: Vec<Logged>,
    /// Orders given so far.
    pub orders: usize,
    /// Who wrote to whom on a board, the latest at the end. Nobody means you.
    pub links: Vec<(Option<usize>, usize)>,
    pub started: Option<DateTime<Utc>>,
    pub ended: Option<DateTime<Utc>>,
    army: Arc<Army>,
    agent_by_id: HashMap<String, usize>,
    spent: HashMap<String, UsageStats>,
    last_message: u64,
    /// The newest events this was read from. They may be announced once more.
    recent: HashSet<String>,
}

impl Campaign {
    pub fn of_missions(army: Arc<Army>, missions: &[(Mission, Vec<TaskNode>, Vec<SwarmEvent>)]) -> Self {
        let mut campaign = Self { army, ..Default::default() };
        for (mission, tasks, events) in missions {
            // Whatever the events say, the mission itself is known.
            campaign.open_mission(mission, mission.created_at);
            let task_by_id: HashMap<&str, &TaskNode> =
                tasks.iter().map(|t| (t.id.as_str(), t)).collect();
            for event in events {
                let extra = match event.kind {
                    SwarmEventKind::MissionCreated => continue,
                    SwarmEventKind::MissionCompleted
                    | SwarmEventKind::MissionFailed
                    | SwarmEventKind::MissionCancelled => ExtraRef::Mission(mission),
                    _ => event
                        .task_id
                        .as_deref()
                        .and_then(|tid| task_by_id.get(tid).copied())
                        .map_or(ExtraRef::None, ExtraRef::Task),
                };
                campaign.apply_ref(event, extra);
            }
            campaign.remember(events);
            // Legatus may have been closed in the middle of it.
            if mission.status.is_terminal() && campaign.phase.is_open() {
                campaign.close_mission(mission, mission.completed_at.unwrap_or(mission.created_at));
            }
        }
        campaign
    }

    pub fn of_board(army: Arc<Army>, detail: &BoardDetail, events: &[SwarmEvent]) -> Self {
        let BoardDetail { board, agents: members, messages } = detail;
        let mut campaign = Self {
            army,
            id: board.id.clone(),
            is_board: true,
            title: board.name.clone(),
            formation: crate::army::formation_name(None),
            folder: board.working_dir.clone(),
            started: Some(board.created_at),
            ..Default::default()
        };
        for member in members {
            // Until the events say otherwise, nobody is at work.
            campaign.member(&BoardAgent { state: BoardAgentState::Waiting, ..member.clone() });
        }
        let mut messages = messages.iter().peekable();
        for event in events {
            while let Some(message) = messages.next_if(|m| m.created_at <= event.timestamp) {
                campaign.message(message);
            }
            campaign.apply_ref(event, ExtraRef::None);
        }
        for message in messages {
            campaign.message(message);
        }
        for member in members {
            campaign.member(member);
        }
        campaign.board_status(board.status);
        campaign.remember(events);
        campaign
    }

    /// Whether an event belongs here. Later orders of a campaign are missions of their own.
    pub fn covers(&self, event: &SwarmEvent) -> bool {
        event.mission_id == self.id
            || self.spent.contains_key(&event.mission_id)
            || (event.kind == SwarmEventKind::MissionCreated && event.data["campaign"] == self.id.as_str())
    }

    fn remember(&mut self, events: &[SwarmEvent]) {
        self.recent.extend(events.iter().rev().take(500).map(|e| e.id.clone()));
    }

    /// Whether this was already counted when the campaign was read.
    pub fn knows(&self, event: &SwarmEvent) -> bool {
        self.recent.contains(&event.id)
    }

    pub fn working(&self) -> usize {
        self.agents.iter().filter(|a| a.state.is_busy()).count()
    }

    pub fn is_busy(&self) -> bool {
        if self.is_board { self.working() > 0 } else { self.phase.is_open() }
    }

    pub fn usage(&self) -> UsageStats {
        let mut total = UsageStats::default();
        for (id, usage) in &self.spent {
            if !self.is_board && self.phase.is_open() && id == &self.mission {
                continue;
            }
            total.add_assign(usage);
        }
        // A mission is only added up when it ends.
        if !self.is_board && self.phase.is_open() {
            let order = self.orders.saturating_sub(1);
            for agent in self.agents.iter().filter(|a| a.order == order) {
                total.add_assign(&agent.usage);
            }
        }
        total
    }

    /// The text of the last report, or of the last thing an agent said.
    pub fn last_words(&self) -> Option<&str> {
        self.log.iter().rev().find_map(|l| match &l.entry {
            Entry::Report { text, .. } | Entry::Dispatch { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn apply(&mut self, event: &SwarmEvent, extra: &Extra) {
        self.apply_ref(event, extra.as_ref());
    }

    pub fn apply_ref(&mut self, event: &SwarmEvent, extra: ExtraRef<'_>) {
        use SwarmEventKind as Kind;
        let at = event.timestamp;
        let text = |key: &str| event.data[key].as_str().unwrap_or_default().to_string();

        match (event.kind, extra) {
            (Kind::MissionCreated, ExtraRef::Mission(mission)) => return self.open_mission(mission, at),
            (Kind::MissionCompleted | Kind::MissionFailed | Kind::MissionCancelled, ExtraRef::Mission(mission)) => {
                return self.close_mission(mission, at);
            }
            (Kind::BoardMessagePosted, ExtraRef::Message(message)) => return self.message(message),
            (Kind::BoardAgentEnlisted, ExtraRef::Member(member)) => {
                let new = self.position(&member.id).is_none();
                self.member(member);
                if new && !self.log.is_empty() {
                    let text = format!("{} joined as {}", member.handle, member.role);
                    self.note(Tone::Quiet, text);
                }
                return;
            }
            (Kind::BoardAgentStateChanged, _) => {
                let busy = event.data["state"] == "working";
                let handle = event.data["handle"].as_str();
                if let Some(agent) = self.agents.iter_mut().find(|a| Some(a.key.as_str()) == handle) {
                    match (agent.state.is_busy(), busy) {
                        (false, true) => agent.begin(at),
                        (true, false) => {
                            agent.settle();
                            agent.end(State::Ready, at);
                        }
                        _ => {}
                    }
                }
                if let ExtraRef::Member(member) = extra {
                    self.member(member);
                }
                return self.settle_board();
            }
            (Kind::BoardStatusChanged, ExtraRef::Board(board)) => return self.board_status(board.status),
            (Kind::TaskQueued | Kind::TaskSpawned, ExtraRef::Task(task)) => {
                self.task(task);
                return;
            }
            (Kind::PlanCreated, _) => return self.plan(event),
            _ => {}
        }

        let Some(i) = self.actor(event, extra) else { return };
        let reviewing = event.agent.as_deref().is_some_and(|a| a.starts_with("tribune:"));
        match event.kind {
            Kind::AgentAssigned if reviewing => {
                self.agents[i].state = State::Review;
                self.agents[i].settle();
            }
            Kind::AgentAssigned => {
                let order_open = self.phase.is_open();
                let agent = &mut self.agents[i];
                if let Some(provider) = event.data["provider"].as_str() {
                    // A new attempt starts from nothing.
                    agent.settle();
                    agent.provider = Some(provider.to_string());
                    agent.model = None;
                    if !agent.state.is_busy() {
                        agent.begin(at);
                    }
                    if agent.commands && order_open {
                        let reporting = event.agent.as_deref() == Some("commander:synthesizer");
                        self.phase = if reporting { Phase::Reporting } else { Phase::Planning };
                    }
                }
                if let Some(model) = event.data["model"].as_str() {
                    self.agents[i].model = Some(model.to_string());
                }
            }
            Kind::AgentLog if event.data["session_id"].is_string() => {
                if !reviewing {
                    let provider = event.data["provider"].as_str().map(String::from);
                    let provider = provider.or_else(|| self.agents[i].provider.clone()).unwrap_or_default();
                    self.agents[i].session = Some((provider, text("session_id")));
                }
            }
            Kind::AgentLog => self.agents[i].step(Step::Note(Tone::Quiet, event.message.clone())),
            Kind::AgentThinking => self.agents[i].thinking = true,
            Kind::AgentChunk if !reviewing => {
                self.agents[i].thinking = false;
                self.agents[i].push_live(&event.message);
            }
            Kind::AgentSaid if !reviewing => {
                let agent = &mut self.agents[i];
                agent.clear_live();
                agent.say(&event.message);
                if event.data["for_review"] == true {
                    agent.state = State::Review;
                }
            }
            Kind::AgentToolUse if !reviewing => {
                let agent = &mut self.agents[i];
                agent.settle();
                agent.thinking = false;
                agent.step(Step::Tool(Tool {
                    id: text("call_id"),
                    name: text("tool"),
                    summary: text("summary"),
                    ok: None,
                    output: String::new(),
                }));
            }
            Kind::AgentToolResult => {
                let id = event.data["call_id"].as_str().unwrap_or_default();
                let agent = &mut self.agents[i];
                let tool = agent.steps.iter_mut().rev().find_map(|s| match s {
                    Step::Tool(tool) if tool.id == id => Some(tool),
                    _ => None,
                });
                if let Some(tool) = tool {
                    tool.ok = Some(event.data["ok"].as_bool().unwrap_or(true));
                    tool.output = text("output");
                    if tool.summary.is_empty() {
                        tool.summary = text("summary");
                    }
                    agent.rev += 1;
                }
            }
            Kind::TaskStarted => {
                self.agents[i].begin(at);
                self.phase = Phase::Fighting;
            }
            Kind::TaskCompleted => self.task_done(i, extra, at),
            Kind::TaskFailed => self.task_failed(i, event, extra, at),
            Kind::ProviderFallback => {
                let why = readable_error(&text("reason"));
                let (from, to) = (text("from"), text("to"));
                let (from, to) = (self.army.name_of(&from).to_string(), self.army.name_of(&to).to_string());
                let next = if from == to { "It tries again.".into() } else { format!("{to} takes over.") };
                let name = self.agents[i].name.clone();
                self.agents[i].step(Step::Note(Tone::Warn, format!("{from} gave up: {why}")));
                self.note(Tone::Warn, format!("{name}: {from} gave up. {next} {why}"));
            }
            Kind::CriticVerdict => {
                let approved = event.data["approved"].as_bool().unwrap_or(false);
                let why = event.message.split_once("): ").map_or("", |(_, w)| w).trim().to_string();
                let name = self.agents[i].name.clone();
                if approved {
                    self.agents[i].step(Step::Note(Tone::Good, format!("The tribune approved it. {why}")));
                } else {
                    self.agents[i].step(Step::Note(Tone::Warn, format!("The tribune sent it back. {why}")));
                    self.note(Tone::Warn, format!("The tribune sent {name} back. {why}"));
                }
            }
            Kind::TaskRevisionRequested => self.agents[i].state = State::Working,
            _ => {}
        }
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.agent_by_id.get(id).copied()
    }

    fn push_agent(&mut self, agent: Agent) -> usize {
        let idx = self.agents.len();
        self.agent_by_id.insert(agent.id.clone(), idx);
        self.agents.push(agent);
        idx
    }

    /// The agent an event is about.
    fn actor(&mut self, event: &SwarmEvent, extra: ExtraRef<'_>) -> Option<usize> {
        if let Some(id) = &event.task_id {
            if let Some(i) = self.position(id) {
                return Some(i);
            }
            if let ExtraRef::Task(task) = extra {
                return Some(self.task(task));
            }
        }
        if event.agent.as_deref().is_some_and(|a| a.starts_with("commander")) {
            return self.position(&event.mission_id).filter(|&i| self.agents[i].commands);
        }
        None
    }

    fn note(&mut self, tone: Tone, text: String) {
        self.log.push(Logged { entry: Entry::Note(tone, text), seconds: None });
    }

    fn open_mission(&mut self, mission: &Mission, at: DateTime<Utc>) {
        if self.spent.contains_key(&mission.id) {
            return;
        }
        if self.id.is_empty() {
            self.id = crate::store::campaign_of(mission).to_string();
            self.title = mission.title.clone();
        }
        self.formation = crate::army::formation_name(Some(mission.topology));
        self.folder = mission.working_dir.clone().or(self.folder.take());
        self.mission = mission.id.clone();
        self.phase = Phase::Planning;
        self.started = Some(at);
        self.ended = None;
        self.spent.insert(mission.id.clone(), mission.usage.clone());
        self.log.push(Logged { entry: Entry::Order(mission.objective.clone()), seconds: None });
        self.push_agent(Agent {
            id: mission.id.clone(),
            key: "legatus".into(),
            name: "Legatus".into(),
            title: "Plans the work and writes the report".into(),
            order: self.orders,
            commands: true,
            folder: mission.working_dir.clone(),
            ..Default::default()
        });
        self.orders += 1;
    }

    fn close_mission(&mut self, mission: &Mission, at: DateTime<Utc>) {
        if !self.phase.is_open() {
            return;
        }
        self.spent.insert(mission.id.clone(), mission.usage.clone());
        self.ended = Some(at);
        let (phase, state) = match mission.status {
            MissionStatus::Completed => (Phase::Done, State::Done),
            MissionStatus::Partial => (Phase::Partial, State::Done),
            MissionStatus::Cancelled => (Phase::Recalled, State::Stopped),
            _ => (Phase::Failed, State::Failed),
        };
        self.phase = phase;
        let order = self.orders.saturating_sub(1);
        for agent in self.agents.iter_mut().filter(|a| a.order == order) {
            if agent.state.is_busy() || agent.state == State::Waiting {
                agent.clear_live();
                agent.end(if agent.commands { state } else { State::Stopped }, at);
            }
        }
        let seconds = self.started.map(|s| (at - s).num_seconds().max(0) as u64);
        let commander = self.position(&mission.id).unwrap_or(0);
        let entry = match (&mission.final_output, phase) {
            (Some(text), Phase::Done | Phase::Partial) => {
                self.agents[commander].say(text);
                Entry::Report { agent: commander, text: without_directives(text) }
            }
            (_, Phase::Recalled) => Entry::Note(
                Tone::Quiet,
                match mission.error.as_deref() {
                    Some(why) if why == crate::store::CLOSED => why.to_string(),
                    _ => "You recalled this order.".to_string(),
                },
            ),
            _ => Entry::Note(Tone::Bad, mission.error.clone().unwrap_or_else(|| "The order failed.".into())),
        };
        self.log.push(Logged { entry, seconds });
        // Below the report, where it is not missed.
        if let (Phase::Partial, Some(what)) = (phase, &mission.error) {
            self.note(Tone::Warn, format!("Partly done. {what}"));
        }
    }

    /// Add an agent for a task, or bring it up to date.
    fn task(&mut self, task: &TaskNode) -> usize {
        let i = self.position(&task.id).unwrap_or_else(|| {
            let (name, round) = display_name(&task.key);
            self.push_agent(Agent {
                id: task.id.clone(),
                key: task.key.clone(),
                name,
                title: round.unwrap_or_else(|| task.title.clone()),
                order: self.orders.saturating_sub(1),
                after: task.depends_on.clone(),
                folder: task.working_dir.clone().or_else(|| self.folder.clone()),
                steps: vec![Step::Brief(task.description.clone())],
                ..Default::default()
            })
        });
        self.agents[i].usage = task.usage.clone();
        i
    }

    fn task_done(&mut self, i: usize, extra: ExtraRef<'_>, at: DateTime<Utc>) {
        let agent = &mut self.agents[i];
        let mut said = std::mem::take(&mut agent.live);
        agent.live_chars = 0;
        agent.shown_cache = (0, 0);
        agent.flow.restart();
        if let ExtraRef::Task(task) = extra {
            said = task.output.clone().unwrap_or(said);
            agent.usage = task.usage.clone();
            agent.folder = task.working_dir.clone().or(agent.folder.take());
            agent.provider = task.assigned_provider.clone().or(agent.provider.take());
            agent.model = task.assigned_model.clone().or(agent.model.take());
            if let (Some(provider), Some(id)) = (&task.assigned_provider, &task.session_id) {
                agent.session = Some((provider.clone(), id.clone()));
            }
        }
        agent.say(&said);
        agent.end(State::Done, at);
        let text = without_directives(&said);
        let seconds = agent.seconds(at);
        self.log.push(Logged { entry: Entry::Dispatch { agent: i, text, ok: true }, seconds });
    }

    fn task_failed(&mut self, i: usize, event: &SwarmEvent, extra: ExtraRef<'_>, at: DateTime<Utc>) {
        let status = match extra {
            ExtraRef::Task(task) => task.status,
            _ => TaskStatus::Failed,
        };
        let agent = &mut self.agents[i];
        if let ExtraRef::Task(task) = extra {
            agent.folder = task.working_dir.clone().or(agent.folder.take());
        }
        agent.settle();
        let why = event.data["error"].as_str().map(readable_error);
        match status {
            TaskStatus::Cancelled => agent.end(State::Stopped, at),
            TaskStatus::Skipped => {
                agent.step(Step::Note(Tone::Quiet, "Not started, because the work it needs is missing.".into()));
                agent.end(State::Stopped, at);
                let name = agent.name.clone();
                let why = why.unwrap_or_else(|| "skipped, because the work it needs is missing".into());
                self.note(Tone::Warn, format!("{name}: {why}"));
            }
            _ => {
                let why = why.unwrap_or_else(|| "It failed without saying why.".into());
                agent.step(Step::Note(Tone::Bad, why.clone()));
                agent.end(State::Failed, at);
                let seconds = agent.seconds(at);
                self.log.push(Logged { entry: Entry::Dispatch { agent: i, text: why, ok: false }, seconds });
            }
        }
    }

    fn plan(&mut self, event: &SwarmEvent) {
        self.phase = Phase::Fighting;
        let list = |v: &Value| -> Vec<String> {
            v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect()
        };
        let tasks: Vec<Planned> = event.data["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| Planned {
                key: t["key"].as_str().unwrap_or_default().to_string(),
                title: t["title"].as_str().unwrap_or_default().to_string(),
                after: list(&t["depends_on"]),
            })
            .collect();
        let commander = self.agents.iter().rposition(|a| a.commands);
        if tasks.is_empty() {
            return;
        }
        let strategy = event.data["strategy"].as_str().unwrap_or_default().to_string();
        let mut seconds = None;
        if let Some(i) = commander {
            let agent = &mut self.agents[i];
            agent.clear_live();
            agent.say(&strategy);
            agent.end(State::Done, event.timestamp);
            seconds = agent.seconds(event.timestamp);
        }
        self.log.push(Logged { entry: Entry::Plan { strategy, tasks }, seconds });
    }

    /// Add a member of the board, or bring it up to date.
    fn member(&mut self, member: &BoardAgent) {
        let i = self.position(&member.id).unwrap_or_else(|| {
            self.push_agent(Agent {
                id: member.id.clone(),
                key: member.handle.clone(),
                name: member.handle.clone(),
                title: member.role.clone(),
                state: State::Ready,
                folder: member.working_dir.clone().or_else(|| self.folder.clone()),
                ..Default::default()
            })
        });
        let agent = &mut self.agents[i];
        agent.usage = member.usage.clone();
        agent.provider = member.last_provider.clone().or_else(|| agent.provider.take()).or_else(|| Some(member.route.clone()));
        if let (Some(provider), Some(id)) = (&member.last_provider, &member.session_id) {
            agent.session = Some((provider.clone(), id.clone()));
            agent.model = member.last_model.clone();
        }
        agent.state = match member.state {
            BoardAgentState::Working => State::Working,
            BoardAgentState::Stopped => State::Stopped,
            BoardAgentState::Waiting | BoardAgentState::Paused => State::Ready,
        };
        self.spent.insert(member.id.clone(), member.usage.clone());
        self.settle_board();
    }

    fn message(&mut self, message: &BoardMessage) {
        if message.seq <= self.last_message {
            return;
        }
        self.last_message = message.seq;
        let at = message.created_at;
        let text = without_directives(&message.content);
        let from = self.agents.iter().position(|a| a.key == message.sender);
        let entry = match (message.sender_kind.as_str(), from) {
            ("agent", Some(i)) => {
                let agent = &mut self.agents[i];
                agent.clear_live();
                agent.provider = message.provider.clone().or(agent.provider.take());
                agent.ended = Some(at);
                agent.say(&text);
                Entry::Dispatch { agent: i, text, ok: true }
            }
            ("system", _) if message.sender == "system" => Entry::Note(Tone::Bad, readable_error(&text)),
            ("system", _) => Entry::Note(Tone::Quiet, text),
            ("agent", None) => Entry::Note(Tone::Quiet, format!("{}: {text}", message.sender)),
            _ => {
                self.orders += 1;
                Entry::Order(text)
            }
        };
        // Whoever is named finds the message at the start of its next turn.
        let named = |a: &Agent| message.mentions.iter().any(|m| *m == a.key || m == "all");
        for (i, agent) in self.agents.iter_mut().enumerate().filter(|(_, a)| a.key != message.sender) {
            if named(agent) {
                let sender = if message.sender_kind == "human" { "You" } else { &message.sender };
                agent.step(Step::Brief(format!("{sender}: {}", without_directives(&message.content))));
                self.links.retain(|link| *link != (from, i));
                self.links.push((from, i));
            }
        }
        let seconds = (message.duration_ms > 0).then_some(message.duration_ms / 1000);
        self.log.push(Logged { entry, seconds });
    }

    fn board_status(&mut self, status: BoardStatus) {
        self.phase = match status {
            BoardStatus::Active => Phase::Ready,
            BoardStatus::Paused => Phase::Halted,
            BoardStatus::Stopped => Phase::Dismissed,
        };
        self.settle_board();
    }

    fn settle_board(&mut self) {
        match (self.phase, self.working()) {
            (Phase::Planning | Phase::Fighting, 0) => self.phase = Phase::Ready,
            (Phase::Planning | Phase::Ready, 1..) => self.phase = Phase::Fighting,
            _ => {}
        }
    }
}

/// Keys are made for looking things up. These are the names people see.
fn display_name(key: &str) -> (String, Option<String>) {
    if key == "cohort_primary" {
        return ("worker".into(), None);
    }
    let mut parts = key.splitn(3, '_');
    if let (Some(first), Some(number), Some(rest)) = (parts.next(), parts.next(), parts.next())
        && number.bytes().all(|b| b.is_ascii_digit())
    {
        if first == "legionnaire" {
            return (rest.replace('_', " "), None);
        }
        if let Some(round) = first.strip_prefix('r').filter(|r| r.parse::<u8>().is_ok()) {
            return (rest.replace('_', " "), Some(format!("Round {round}")));
        }
    }
    (key.replace('_', " "), None)
}

/// Drop the wrapping that errors collect on their way up.
pub fn readable_error(error: &str) -> String {
    let mut text = error.trim();
    if let Some(rest) = text.strip_prefix("provider '").and_then(|t| t.split_once("' failed: ")) {
        text = rest.1;
    }
    for prefix in ["internal error: ", "validation error: ", "configuration error: "] {
        text = text.strip_prefix(prefix).unwrap_or(text);
    }
    text.replace("provider '", "")
        .replace("' failed: ", ": ")
        .replace("no available provider for route", "nobody is ready for route")
}

pub fn looks_like_json(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with('{') || text.starts_with("```json") || text.starts_with("[{")
}

/// The titles in a plan that is still being written.
pub fn titles_so_far(json: &str) -> Vec<String> {
    let mut titles = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find("\"title\"") {
        rest = &rest[at + 7..];
        let Some(value) = rest.trim_start().strip_prefix(':').map(str::trim_start) else { continue };
        let Some(value) = value.strip_prefix('"') else { continue };
        let Some(end) = value.find('"') else { break };
        titles.push(value[..end].to_string());
        rest = &value[end..];
    }
    titles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_for_people() {
        assert_eq!(display_name("legionnaire_01_architect"), ("architect".into(), None));
        assert_eq!(display_name("r2_3_skeptic"), ("skeptic".into(), Some("Round 2".into())));
        assert_eq!(display_name("login_form"), ("login form".into(), None));
        assert_eq!(display_name("retry_2_times"), ("retry 2 times".into(), None));
    }

    #[test]
    fn a_plan_can_be_read_while_it_is_written() {
        let json = r#"{"strategy": "x", "tasks": [{"key": "a", "title": "Survey the code", "description": "y"}, {"key": "b", "title": "Build th"#;
        assert_eq!(titles_so_far(json), ["Survey the code"]);
        assert!(titles_so_far("").is_empty());
    }

    #[test]
    fn errors_lose_their_wrapping() {
        assert_eq!(readable_error("provider 'codex-cli' failed: not signed in"), "not signed in");
        assert_eq!(readable_error("claude could not finish: provider 'x' failed: no"), "claude could not finish: x: no");
    }
}
