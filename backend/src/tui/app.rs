//! What you can do, and what happens then.
//!
//! One rule holds on every screen: typing writes an order, the arrows pick something,
//! Enter goes in and Esc goes out. There is no other place the keys could be going.

use crate::army::{Army, Formation, Standing};
use crate::models::{SwarmEvent, SwarmEventKind, UsageStats};
use crate::store::CampaignSummary;
use crate::tui::editor::Editor;
use crate::tui::feed::{BoardChange, Feed, Job, Msg, Target};
use crate::tui::legion::{Legion, Shape};
use crate::tui::model::{Agent, Campaign, Extra, Phase, State, Step, Tone};
use crate::tui::motion::{self, progress};
use crate::tui::scroll::Scroll;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Home: who is ready, and everything you have started.
    Camp,
    Campaign,
    Agent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Sheet {
    Keys,
    Cohorts(usize),
    /// Agents are still at work. Really quit?
    Leave,
    /// What agents have written down for each other.
    Notes(Vec<(String, String, String)>),
}

/// Something only the owner of the terminal can do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Quit,
    TakeOver { name: String, program: String, args: Vec<String>, folder: Option<String> },
    Copy(String),
    Notify(String),
    Suspend,
}

pub struct Command {
    pub name: &'static str,
    pub argument: &'static str,
    pub help: &'static str,
    place: Place,
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Anywhere,
    Campaign,
    Board,
}

const fn command(name: &'static str, argument: &'static str, help: &'static str, place: Place) -> Command {
    Command { name, argument, help, place }
}

pub const COMMANDS: &[Command] = &[
    command("formation", "legion, wedge, circle or open", "Choose how agents work together", Place::Anywhere),
    command("cohorts", "", "Choose which agent CLIs take part", Place::Anywhere),
    command("tribune", "", "Have a second agent check each piece of work", Place::Anywhere),
    command("worktrees", "", "Give each agent a git worktree of its own", Place::Anywhere),
    command("march", "file", "Carry out a plan written in a file", Place::Anywhere),
    command("recall", "", "Stop what is running", Place::Campaign),
    command("map", "", "See who waits for whom, and who talks to whom", Place::Campaign),
    command("takeover", "", "Continue with the chosen agent in its own CLI", Place::Campaign),
    command("notes", "", "Read what agents wrote down for each other", Place::Campaign),
    command("copy", "", "Copy the last report", Place::Campaign),
    command("enlist", "name cohort", "Add an agent to this campaign", Place::Board),
    command("halt", "", "Let nobody start anything new", Place::Board),
    command("advance", "", "Carry on after a halt, or call everyone back", Place::Board),
    command("dismiss", "", "Send everyone away", Place::Board),
    command("camp", "", "Go back to all campaigns", Place::Campaign),
    command("motion", "", "Turn movement on or off", Place::Anywhere),
    command("help", "", "Show all keys", Place::Anywhere),
    command("quit", "", "Leave Legatus", Place::Anywhere),
];

/// Orders to try when nothing has been started yet.
pub const IDEAS: [&str; 3] = [
    "Explain how this project works, and where to start reading",
    "Find the most likely cause of a failing test, and fix it",
    "Review the changes on this branch for mistakes",
];
pub const DRILL_ORDER: &str = "Let people sign in with passkeys";

/// What can be completed at the cursor.
pub struct Menu {
    /// What is typed, what is shown next to it.
    pub items: Vec<(String, String)>,
    range: std::ops::Range<usize>,
}

/// Where things were drawn, so that a click finds them.
#[derive(Default)]
pub struct Places {
    pub rows: Vec<(Rect, Hit)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hit {
    Campaign(usize),
    Idea(usize),
    Agent(usize),
    Log,
    Transcript,
    Camp,
    Title,
    Formation,
    Cohorts,
}

pub struct App {
    pub feed: Feed,
    pub army: Arc<Army>,
    pub standing: Standing,
    /// Non-zero `budget_usd` read from an older saved `standing` preference. Requires one
    /// explicit confirmation before sending so old spending limits are never silently dropped.
    legacy_budget: Option<f64>,
    pub drill: bool,
    pub motion: bool,

    pub view: View,
    pub map: bool,
    pub sheet: Option<Sheet>,

    pub camp: Vec<CampaignSummary>,
    pub camp_read: bool,
    pub picked: Option<usize>,
    /// Campaigns that finished while you were looking elsewhere.
    pub unread: HashSet<String>,

    pub campaign: Option<Campaign>,
    /// The chosen agent of the campaign.
    pub agent: usize,
    /// You chose it yourself, so it does not change on its own.
    held: bool,
    pub log: Scroll,
    pub transcript: Scroll,
    /// The chosen step of the agent, and the steps that are opened up.
    pub step: Option<usize>,
    pub opened: HashSet<usize>,

    pub editor: Editor,
    pub menu_at: usize,
    menu_closed: bool,
    history: Vec<String>,
    recalled: Option<usize>,
    draft: String,
    /// Orders waiting for a mission to end, by campaign.
    pub queue: HashMap<String, Vec<(String, Standing)>>,

    pub folder: PathBuf,
    pub branch: Option<String>,
    pub versions: HashMap<String, String>,
    pub notice: Option<(Tone, String, Instant)>,
    /// An order is on its way, or a campaign is being read.
    sending: Option<String>,
    opening: usize,
    pub(super) open_seq: u64,
    reloading: bool,
    pub(super) finished_missions: HashSet<String>,
    early: Vec<(SwarmEvent, Extra)>,
    camp_stale: bool,
    camp_asked: Instant,

    pub legion: Legion,
    named_again: Option<Instant>,
    pub now: Instant,
    pub born: Instant,
    pub shown: Instant,
    last_input: Instant,
    armed: Option<Instant>,
    pub focused: bool,
    pub places: Places,
    /// Columns the order box had when it was last drawn.
    pub order_width: usize,
    pub actions: Vec<Action>,
}

impl App {
    pub fn new(feed: Feed, folder: PathBuf, order: Option<String>, drill: bool) -> Self {
        let now = Instant::now();
        let army = feed.army.clone();
        let prefs = feed
            .engine
            .store
            .preferences(&["standing", "orders", "motion"])
            .unwrap_or_default();
        let standing_raw = prefs.get("standing").cloned();
        let legacy_budget = (!drill)
            .then_some(standing_raw.as_deref())
            .flatten()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .and_then(|v| v.get("budget_usd").and_then(serde_json::Value::as_f64))
            .filter(|limit| !limit.is_finite() || *limit != 0.0);
        let standing = standing_raw.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let notice = legacy_budget.map(|limit| {
            (
                Tone::Warn,
                format!(
                    "Your earlier ${limit:.2} spending limit is no longer enforced. Sending an order will run without one."
                ),
                now,
            )
        });
        let history = prefs
            .get("orders")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let motion = prefs.get("motion").map(String::as_str) != Some("off");
        let mut editor = Editor::default();
        if let Some(order) = order.or_else(|| drill.then(|| DRILL_ORDER.to_string())) {
            editor.set(order);
        }
        feed.refresh_camp();
        feed.ask_versions();
        feed.ask_branch(folder.clone());
        Self {
            army,
            standing,
            legacy_budget,
            drill,
            motion,
            view: View::Camp,
            map: false,
            sheet: None,
            camp: Vec::new(),
            camp_read: false,
            picked: None,
            unread: HashSet::new(),
            campaign: None,
            agent: 0,
            held: false,
            log: Scroll::default(),
            transcript: Scroll::default(),
            step: None,
            opened: HashSet::new(),
            editor,
            menu_at: 0,
            menu_closed: false,
            history,
            recalled: None,
            draft: String::new(),
            queue: HashMap::new(),
            folder,
            branch: None,
            versions: HashMap::new(),
            notice,
            sending: None,
            opening: 0,
            open_seq: 0,
            reloading: false,
            finished_missions: HashSet::new(),
            early: Vec::new(),
            camp_stale: false,
            camp_asked: now,
            legion: Legion::new(now, !motion),
            named_again: None,
            now,
            born: now,
            shown: now,
            last_input: now,
            armed: None,
            focused: true,
            places: Places::default(),
            order_width: 80,
            actions: Vec::new(),
            feed,
        }
    }

    // ---- What the screen needs to know -------------------------------------------------

    /// Seconds since the start, the clock of everything that moves.
    pub fn clock(&self) -> f32 {
        if self.motion { self.now.saturating_duration_since(self.born).as_secs_f32() } else { 0.0 }
    }

    pub fn window_title(&self) -> String {
        match &self.campaign {
            Some(c) if self.view != View::Camp => match c.working() {
                0 => format!("{} · Legatus", c.title),
                n => format!("({n}) {} · Legatus", c.title),
            },
            _ => "Legatus".into(),
        }
    }

    /// The sign of somebody at work.
    pub fn tent(&self, seed: usize) -> &'static str {
        if self.motion { motion::tent(self.clock(), seed) } else { "⣿" }
    }

    pub fn chosen_agent(&self) -> Option<&Agent> {
        self.campaign.as_ref()?.agents.get(self.agent)
    }

    /// The breeze that moves the standard. It dies down when nothing happens, and then
    /// nothing has to be drawn at all.
    pub fn wind(&self) -> f32 {
        let still = self.now.saturating_duration_since(self.last_input).as_secs_f32();
        if self.motion { 1.0 - motion::ease_in_out((still - 5.0) / 1.5) } else { 0.0 }
    }

    pub fn is_sending(&self) -> bool {
        self.sending.is_some()
    }

    /// Folder of what is on screen: where the next order will be carried out.
    pub fn place(&self) -> String {
        match (&self.view, &self.campaign) {
            (View::Campaign | View::Agent, Some(c)) if c.folder.is_some() => c.folder.clone().unwrap_or_default(),
            _ => self.folder.display().to_string(),
        }
    }

    /// Agents an order on this screen would reach, when it is a board.
    pub fn receivers(&self) -> Option<Vec<String>> {
        let (handles, lead): (Vec<String>, Option<String>) = match (self.view, &self.campaign) {
            (View::Camp, _) if self.standing.formation == Formation::Open => {
                let handles: Vec<String> =
                    self.army.chosen(&self.standing.cohorts).iter().map(|c| c.id.clone()).collect();
                let lead = handles.first().cloned();
                (handles, lead)
            }
            (View::Campaign | View::Agent, Some(c)) if c.is_board => {
                let handles: Vec<String> =
                    c.agents.iter().filter(|a| a.state != State::Stopped).map(|a| a.key.clone()).collect();
                let lead = if self.view == View::Agent {
                    self.chosen_agent().map(|a| a.key.clone())
                } else {
                    handles.first().cloned()
                };
                (handles, lead)
            }
            _ => return None,
        };
        let named = crate::board::extract_mentions(self.editor.text(), "human");
        if named.iter().any(|m| m == "all") {
            return Some(vec!["everyone".into()]);
        }
        let named: Vec<String> = named.into_iter().filter(|m| handles.contains(m)).collect();
        Some(if named.is_empty() { lead.into_iter().collect() } else { named })
    }

    /// Commands that make sense here.
    pub fn commands(&self) -> impl Iterator<Item = &'static Command> {
        let campaign = self.campaign.as_ref().filter(|_| self.view != View::Camp);
        let (inside, board) = (campaign.is_some(), campaign.is_some_and(|c| c.is_board));
        COMMANDS.iter().filter(move |c| match c.place {
            Place::Anywhere => true,
            Place::Campaign => inside,
            Place::Board => board,
        })
    }

    pub fn menu(&self) -> Option<Menu> {
        if self.menu_closed || self.sheet.is_some() {
            return None;
        }
        let text = &self.editor.text()[..self.editor.cursor()];
        if let Some(typed) = self.editor.text().strip_prefix('/') {
            if let Some((name, argument)) = typed.split_once(' ') {
                let start = name.len() + 2;
                let choices: Vec<(String, String)> = match name {
                    "formation" => Formation::ALL
                        .iter()
                        .map(|f| (f.name().to_lowercase(), f.summary().to_string()))
                        .collect(),
                    "enlist" if argument.contains(' ') => {
                        let (_, cohort) = argument.split_once(' ')?;
                        let ready = self.army.cohorts.iter().filter(|c| c.ready && c.id.starts_with(cohort));
                        let items = ready.map(|c| (c.id.clone(), c.name.clone())).collect();
                        let start = start + argument.len() - cohort.len();
                        return Self::menu_of(items, start..self.editor.text().len());
                    }
                    _ => return None,
                };
                let word = argument.to_lowercase();
                let items = choices.into_iter().filter(|(c, _)| c.starts_with(&word)).collect();
                return Self::menu_of(items, start..self.editor.text().len());
            }
            let items = self
                .commands()
                .filter(|c| c.name.starts_with(typed))
                .chain(self.commands().filter(|c| !c.name.starts_with(typed) && c.name.contains(typed)))
                .map(|c| (format!("/{}", c.name), c.help.to_string()))
                .collect();
            return Self::menu_of(items, 0..self.editor.text().len());
        }
        // Names of agents, while one is being typed.
        self.receivers()?;
        let start = text.rfind('@')?;
        let typed = &text[start + 1..];
        let before = text[..start].chars().last();
        if typed.contains(|c: char| c.is_whitespace()) || before.is_some_and(char::is_alphanumeric) {
            return None;
        }
        let mut items: Vec<(String, String)> = match (self.view, &self.campaign) {
            (View::Campaign | View::Agent, Some(c)) => {
                c.agents.iter().filter(|a| a.state != State::Stopped).map(|a| (a.key.clone(), a.title.clone())).collect()
            }
            _ => self.army.chosen(&self.standing.cohorts).iter().map(|c| (c.id.clone(), c.name.clone())).collect(),
        };
        items.push(("all".into(), "Everyone".into()));
        items.retain(|(name, _)| name.starts_with(&typed.to_lowercase()));
        // Nothing left to complete.
        if items.len() == 1 && items[0].0 == typed {
            return None;
        }
        let items = items.into_iter().map(|(n, t)| (format!("@{n}"), t)).collect();
        Self::menu_of(items, start..self.editor.cursor())
    }

    fn menu_of(items: Vec<(String, String)>, range: std::ops::Range<usize>) -> Option<Menu> {
        (!items.is_empty()).then_some(Menu { items, range })
    }

    /// When the screen has to be drawn again without anything happening.
    pub fn next_frame(&self) -> Option<Duration> {
        let camp = self.view == View::Camp;
        let scroll_moving = match self.view {
            View::Campaign if !self.map => self.log.is_moving(),
            View::Agent => self.transcript.is_moving(),
            _ => false,
        };
        let notice_fading = self.notice.as_ref().is_some_and(|n| progress(n.2, self.now, 160) < 1.0);
        let moving = self.motion
            && (scroll_moving
                || notice_fading
                || progress(self.shown, self.now, 200) < 1.0
                || (camp && (self.legion.is_moving(self.now) || self.wind() > 0.0)));
        if moving {
            return Some(motion::FRAME);
        }
        let busy = match (&self.campaign, self.view) {
            (Some(c), View::Campaign | View::Agent) => c.is_busy(),
            _ => self.camp.iter().any(is_running),
        };
        let mut wait = (busy || self.is_sending()).then(|| {
            Duration::from_millis(if !self.motion { 1000 } else if self.focused { 50 } else { 125 })
        });
        let mut sooner = |at: Duration| wait = Some(wait.map_or(at, |w: Duration| w.min(at)));
        let ends = [
            self.notice.as_ref().map(|n| (n.2, NOTICE)),
            self.armed.map(|a| (a, ARMED)),
            self.named_again.map(|n| (n, NAMED)),
        ];
        for (since, long) in ends.into_iter().flatten() {
            sooner(long.saturating_sub(self.now.saturating_duration_since(since)) + Duration::from_millis(5));
        }
        if self.camp_stale {
            sooner(CAMP_PAUSE.saturating_sub(self.now.saturating_duration_since(self.camp_asked)));
        }
        if camp && !self.camp.is_empty() {
            sooner(Duration::from_secs(30));
        }
        wait
    }

    /// Bring everything that depends on time up to date, before a frame is drawn.
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
        let over = |since: Instant, long: Duration| now.saturating_duration_since(since) >= long;
        if self.notice.as_ref().is_some_and(|n| over(n.2, NOTICE)) {
            self.notice = None;
        }
        if self.armed.is_some_and(|a| over(a, ARMED)) {
            self.armed = None;
        }
        if self.named_again.is_some_and(|n| over(n, NAMED)) {
            self.named_again = None;
            self.legion.form(Shape::Name, now);
        }
        if self.camp_stale && over(self.camp_asked, CAMP_PAUSE) {
            self.camp_stale = false;
            self.camp_asked = now;
            self.feed.refresh_camp();
        }
        for agent in self.campaign.iter_mut().flat_map(|c| &mut c.agents).filter(|a| !a.live.is_empty()) {
            agent.flow_on(!self.motion);
        }
    }

    // ---- What happens ------------------------------------------------------------------

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Input(event) => self.input(event),
            Msg::Event(event) => self.event(event.0, event.1),
            Msg::Missed => {
                self.camp_stale = true;
                if let Some(c) = &self.campaign
                    && !self.reloading
                {
                    self.reloading = true;
                    self.opening += 1;
                    self.feed.open(c.id.clone(), c.is_board, self.open_seq);
                }
            }
            Msg::Elsewhere => {
                self.camp_stale = true;
                // What happens here is announced. What another process does has to be read.
                if let Some(c) = self.campaign.as_ref().filter(|_| self.view != View::Camp)
                    && !self.reloading
                    && !self.feed.engine.runs_here(&c.mission)
                    && (!c.is_board || self.feed.engine.boards.is_board_idle(&c.id))
                {
                    self.reloading = true;
                    self.opening += 1;
                    self.feed.open(c.id.clone(), c.is_board, self.open_seq);
                }
            }
            Msg::Camp(camp) => {
                let picked = self.picked.and_then(|i| self.camp.get(i)).map(|c| c.id.clone());
                self.picked = picked.and_then(|id| camp.iter().position(|c| c.id == id));
                self.camp = camp;
                self.camp_read = true;
            }
            Msg::Opened(seq, campaign) => self.show(seq, *campaign),
            Msg::Notes(notes) => {
                if notes.is_empty() {
                    self.say(Tone::Quiet, "Nobody has written anything down.");
                } else {
                    self.sheet = Some(Sheet::Notes(notes));
                }
            }
            Msg::Sent => self.sending = None,
            Msg::Failed(job, why) => {
                if matches!(job, Job::Open | Job::Start) {
                    self.opening = self.opening.saturating_sub(1);
                    self.reloading = false;
                    if self.opening == 0 {
                        self.early.clear();
                    }
                }
                // Nothing is lost when an order cannot be sent.
                if matches!(job, Job::Send | Job::Start)
                    && let Some(order) = self.sending.take()
                    && self.editor.is_empty()
                {
                    self.editor.set(order);
                }
                self.say(Tone::Bad, why);
            }
            Msg::Notice(tone, text) => self.say(tone, text),
            Msg::Version(id, version) => {
                self.versions.insert(id, version);
            }
            Msg::Branch(folder, branch) => {
                if folder == self.folder {
                    self.branch = branch;
                }
            }
            Msg::HangUp => self.actions.push(Action::Quit),
        }
    }

    fn event(&mut self, event: SwarmEvent, extra: Extra) {
        use SwarmEventKind as Kind;
        if self.opening > 0 {
            self.early.push((event.clone(), extra.clone()));
        }
        if let Some(campaign) = &mut self.campaign
            && campaign.covers(&event)
            && !campaign.knows(&event)
        {
            campaign.apply(&event, &extra);
            self.follow();
        }
        match (event.kind, &extra) {
            (Kind::MissionCompleted | Kind::MissionFailed | Kind::MissionCancelled, Extra::Mission(mission)) => {
                let id = crate::store::campaign_of(mission).to_string();
                let partly = mission.status == crate::models::MissionStatus::Partial;
                self.finished(&id, &mission.id, &mission.title, event.kind, partly);
            }
            (Kind::BoardAgentStateChanged, _)
                if event.data["state"] == "waiting" && self.feed.engine.boards.is_board_idle(&event.mission_id) =>
            {
                let title = self.camp.iter().find(|c| c.id == event.mission_id).map(|c| c.title.clone());
                self.arrived(&event.mission_id, &title.unwrap_or_else(|| "Your agents".into()), "ready");
            }
            _ => {}
        }
        self.camp_stale |= !matches!(
            event.kind,
            Kind::AgentChunk
                | Kind::AgentThinking
                | Kind::AgentSaid
                | Kind::AgentToolUse
                | Kind::AgentToolResult
                | Kind::AgentLog
        );
    }

    /// Show the agent that is at work, unless you are looking at one you chose.
    fn follow(&mut self) {
        let Some(campaign) = &self.campaign else { return };
        if self.held || self.view != View::Campaign {
            return;
        }
        if campaign.agents.get(self.agent).is_none_or(|a| !a.state.is_busy()) {
            let busy = campaign.agents.iter().position(|a| a.state.is_busy());
            self.agent = busy.unwrap_or(self.agent.min(campaign.agents.len().saturating_sub(1)));
        }
    }

    fn finished(&mut self, campaign: &str, mission: &str, title: &str, how: SwarmEventKind, partly: bool) {
        if !self.finished_missions.insert(mission.to_string()) {
            return;
        }
        let done = how == SwarmEventKind::MissionCompleted && !partly;
        let waiting = self.queue.get_mut(campaign).filter(|q| !q.is_empty()).map(|q| q.remove(0));
        if let Some((order, standing)) = waiting {
            if done {
                self.sending = Some(order.clone());
                self.feed.send(
                    order,
                    standing,
                    None,
                    Target::FollowUp { mission: mission.into() },
                    self.open_seq,
                );
                return;
            }
            // It was meant to follow something that did not happen, so you decide.
            self.queue.entry(campaign.to_string()).or_default().insert(0, (order, standing));
            self.give_back(campaign);
        }
        match how {
            SwarmEventKind::MissionCompleted if partly => self.arrived(campaign, title, "partly done"),
            SwarmEventKind::MissionCompleted => self.arrived(campaign, title, "done"),
            SwarmEventKind::MissionFailed => self.arrived(campaign, title, "failed"),
            _ => {}
        }
    }

    /// Put orders that did not go out back into the box, all of them. If there is something
    /// in it, or the campaign is not on screen, they wait.
    fn give_back(&mut self, campaign: &str) {
        let shown = self.view != View::Camp && self.campaign.as_ref().is_some_and(|c| c.id == campaign);
        if !shown || !self.editor.is_empty() {
            return;
        }
        if let Some(waiting) = self.queue.remove(campaign).filter(|q| !q.is_empty()) {
            let orders: Vec<String> = waiting.into_iter().map(|(order, _)| order).collect();
            self.editor.set(orders.join("\n\n"));
        }
    }

    fn arrived(&mut self, campaign: &str, title: &str, how: &str) {
        let in_sight = self.view != View::Camp && self.campaign.as_ref().is_some_and(|c| c.id == campaign);
        if !in_sight {
            self.unread.insert(campaign.to_string());
            let tone = match how {
                "failed" => Tone::Bad,
                "partly done" => Tone::Warn,
                _ => Tone::Good,
            };
            self.say(tone, format!("{title}: {how}"));
        }
        if !self.focused {
            self.actions.push(Action::Notify(format!("{title}: {how}")));
        }
    }

    fn show(&mut self, seq: u64, mut campaign: Campaign) {
        self.opening = self.opening.saturating_sub(1);
        self.reloading = false;
        if seq != self.open_seq {
            if self.opening == 0 {
                self.early.clear();
            }
            return;
        }
        for (event, extra) in &self.early {
            if campaign.covers(event) && !campaign.knows(event) {
                campaign.apply(event, extra);
            }
        }
        if self.opening == 0 {
            self.early.clear();
        }
        self.sending = None;
        self.unread.remove(&campaign.id);
        let again = self.view != View::Camp && self.campaign.as_ref().is_some_and(|c| c.id == campaign.id);
        // One that had ended before is no news.
        let was_open =
            self.campaign.as_ref().is_some_and(|old| old.phase.is_open() || old.mission != campaign.mission);
        // What an agent was writing is not stored, so it is carried over only if it is still working.
        if let (true, Some(old)) = (again, self.campaign.take()) {
            for agent in &mut campaign.agents {
                if agent.state.is_busy()
                    && let Some(before) = old.agents.iter().find(|a| a.id == agent.id && a.live.len() > agent.live.len())
                {
                    agent.restore_live(before.live.clone(), before.flow.clone());
                }
            }
        }
        let trigger_finished = if again && was_open && !campaign.is_board && !campaign.phase.is_open() {
            let how = match campaign.phase {
                Phase::Done | Phase::Partial => Some(SwarmEventKind::MissionCompleted),
                Phase::Failed => Some(SwarmEventKind::MissionFailed),
                Phase::Recalled => Some(SwarmEventKind::MissionCancelled),
                _ => None,
            };
            let partly = campaign.phase == Phase::Partial;
            how.map(|h| (campaign.id.clone(), campaign.mission.clone(), campaign.title.clone(), h, partly))
        } else {
            None
        };
        let agent_count = campaign.agents.len();
        self.campaign = Some(campaign);
        if again {
            self.log.invalidate();
            self.transcript.invalidate();
            self.agent = self.agent.min(agent_count.saturating_sub(1));
            let steps_len = self.chosen_agent().map_or(0, |a| a.steps.len());
            self.step = self.step.filter(|&s| s < steps_len);
            self.opened.retain(|&s| s < steps_len);
        } else {
            self.view = View::Campaign;
            self.map = false;
            self.held = false;
            self.agent = 0;
            self.log.reset();
            self.enter();
        }
        self.follow();
        if let Some((cid, mid, title, how, partly)) = trigger_finished {
            self.finished(&cid, &mid, &title, how, partly);
        }
        let stuck = self.campaign.as_ref().filter(|c| {
            !c.is_board && matches!(c.phase, Phase::Partial | Phase::Failed | Phase::Recalled)
        });
        if let Some(id) = stuck.map(|c| c.id.clone()) {
            self.give_back(&id);
        }
    }

    /// Something else is on screen now.
    fn enter(&mut self) {
        self.shown = self.now;
        self.menu_at = 0;
        self.step = None;
        self.places.rows.clear();
        self.log.snap();
        self.transcript.snap();
    }

    pub fn say(&mut self, tone: Tone, text: impl Into<String>) {
        self.notice = Some((tone, text.into(), self.now));
    }

    /// Read a campaign, and show it when it is there.
    pub fn open(&mut self, id: String, is_board: bool) {
        self.open_seq += 1;
        self.reloading = false;
        self.opening += 1;
        self.feed.open(id, is_board, self.open_seq);
    }

    /// The terminal is ours again. Somebody may have worked with an agent in the meantime.
    pub fn returned(&mut self, from: Option<(String, Option<String>)>) {
        self.now = Instant::now();
        self.shown = self.now;
        self.last_input = self.now;
        self.feed.ask_branch(self.folder.clone());
        match from {
            Some((name, Some(why))) => self.say(Tone::Bad, format!("{name} could not be opened: {why}")),
            Some((name, None)) => self.say(Tone::Quiet, format!("Back from {name}. Its next order carries on from there.")),
            None => {}
        }
    }

    // ---- Keys --------------------------------------------------------------------------

    fn input(&mut self, event: Event) {
        self.now = Instant::now();
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.last_input = self.now;
                self.key(key);
            }
            Event::Paste(text) => {
                self.last_input = self.now;
                if self.sheet.is_none() {
                    let clean = crate::tui::text::plain(&text.replace("\r\n", "\n").replace('\r', "\n"));
                    self.write(&clean);
                }
            }
            Event::Mouse(mouse) => self.mouse(mouse),
            Event::FocusGained => {
                self.focused = true;
                self.feed.ask_branch(self.folder.clone());
            }
            Event::FocusLost => self.focused = false,
            _ => {}
        }
    }

    fn write(&mut self, text: &str) {
        self.editor.insert(text);
        self.menu_at = 0;
        self.menu_closed = false;
        self.recalled = None;
        self.picked = None;
        self.step = None;
    }

    fn key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let stop = control && matches!(key.code, KeyCode::Char('c' | 'd'));
        let armed = if stop { self.armed.take() } else { None };
        if !stop {
            self.armed = None;
        }
        // Whoever starts typing does not want to wait for the parade.
        self.legion.finish(self.now);

        if self.sheet.is_some() {
            return self.sheet_key(key, stop);
        }
        if let Some(menu) = self.menu() {
            let last = menu.items.len() - 1;
            self.menu_at = self.menu_at.min(last);
            match key.code {
                KeyCode::Up => return self.menu_at = self.menu_at.checked_sub(1).unwrap_or(last),
                KeyCode::Down => return self.menu_at = if self.menu_at == last { 0 } else { self.menu_at + 1 },
                KeyCode::Tab => return self.complete(&menu, false),
                KeyCode::Enter if !alt && !shift => return self.complete(&menu, true),
                KeyCode::Esc => return self.menu_closed = true,
                _ => {}
            }
        }

        match key.code {
            KeyCode::Char('c' | 'd') if control => self.stop(armed.is_some(), key.code == KeyCode::Char('d')),
            KeyCode::Char('x') if control => self.sheet = Some(Sheet::Keys),
            KeyCode::Char('z') if control && cfg!(unix) => self.actions.push(Action::Suspend),
            KeyCode::F(1) => self.sheet = Some(Sheet::Keys),
            KeyCode::Char('?') if self.editor.is_empty() => self.sheet = Some(Sheet::Keys),
            KeyCode::Char('g') if control => self.toggle_map(),
            KeyCode::Char('o') if control => self.take_over(),
            KeyCode::Char('t') if control => self.sheet = Some(Sheet::Cohorts(0)),
            KeyCode::Char('y') if control => self.copy(),
            KeyCode::BackTab => self.change_formation(self.standing.formation.next()),
            KeyCode::Tab => self.tab(),
            KeyCode::Esc => self.back(),

            KeyCode::PageUp if self.view == View::Camp => self.roam(-10),
            KeyCode::PageDown if self.view == View::Camp => self.roam(10),
            KeyCode::Home if self.view == View::Camp && self.editor.is_empty() => self.roam(isize::MIN),
            KeyCode::End if self.view == View::Camp && self.editor.is_empty() => self.roam(isize::MAX),
            KeyCode::PageUp if self.has_scroll() => self.scroll().page(true),
            KeyCode::PageDown if self.has_scroll() => self.scroll().page(false),
            KeyCode::Home if (control || self.editor.is_empty()) && self.has_scroll() => self.scroll().go_to_start(),
            KeyCode::End if (control || self.editor.is_empty()) && self.has_scroll() => self.scroll().go_to_end(),
            KeyCode::Up if (control || shift) && self.has_scroll() => self.scroll().by(1),
            KeyCode::Down if (control || shift) && self.has_scroll() => self.scroll().by(-1),

            KeyCode::Enter if alt || shift => self.write("\n"),
            KeyCode::Char('j') if control => self.write("\n"),
            KeyCode::Enter => self.submit(),
            KeyCode::Up => self.vertical(false),
            KeyCode::Down => self.vertical(true),
            KeyCode::Char('p') if control => self.older(),
            KeyCode::Char('n') if control => self.newer(),

            KeyCode::Left if self.map && self.editor.is_empty() => self.pick_on_map(false),
            KeyCode::Right if self.map && self.editor.is_empty() => self.pick_on_map(true),
            KeyCode::Left if control || alt => self.editor.word_left(),
            KeyCode::Right if control || alt => self.editor.word_right(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            KeyCode::Char('a') if control => self.editor.home(),
            KeyCode::Char('e') if control => self.editor.end(),
            KeyCode::Char('b') if alt => self.editor.word_left(),
            KeyCode::Char('f') if alt => self.editor.word_right(),
            KeyCode::Char('b') if control => self.editor.left(),
            KeyCode::Char('f') if control => self.editor.right(),

            KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Char('w' | 'h' | 'u' | 'k')
                if (control && !alt) || matches!(key.code, KeyCode::Backspace | KeyCode::Delete) =>
            {
                match key.code {
                    KeyCode::Backspace if alt || control => self.editor.delete_word(),
                    KeyCode::Char('w') => self.editor.delete_word(),
                    KeyCode::Char('h') => self.editor.backspace(),
                    KeyCode::Char('u') => self.editor.delete_to_start(),
                    KeyCode::Char('k') => self.editor.delete_to_end(),
                    KeyCode::Delete => self.editor.delete(),
                    _ => self.editor.backspace(),
                }
                self.menu_closed = false;
                self.menu_at = 0;
                self.recalled = None;
            }
            KeyCode::Char(c) if !control && !alt => self.write(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
    }

    /// Ctrl+C clears what is written, then recalls what is running, then quits. The last
    /// two only when it is pressed twice.
    fn stop(&mut self, again: bool, only_quit: bool) {
        if !self.editor.is_empty() {
            if !only_quit {
                self.draft = self.editor.take();
                self.menu_closed = false;
            } else {
                self.editor.delete();
            }
            return;
        }
        let running = !only_quit && self.view != View::Camp && self.campaign.as_ref().is_some_and(Campaign::is_busy);
        if !again {
            self.armed = Some(self.now);
            let key = if only_quit { "Ctrl+D" } else { "Ctrl+C" };
            let what = if running { "recall this order" } else { "quit" };
            self.say(Tone::Quiet, format!("Press {key} again to {what}"));
        } else if running {
            self.recall();
        } else {
            self.leave();
        }
    }

    fn leave(&mut self) {
        let engine = &self.feed.engine;
        if engine.running_missions() + engine.boards.working_agents() > 0 {
            self.sheet = Some(Sheet::Leave);
        } else {
            self.actions.push(Action::Quit);
        }
    }

    fn sheet_key(&mut self, key: KeyEvent, stop: bool) {
        let close = stop || matches!(key.code, KeyCode::Esc | KeyCode::Char('q'));
        match self.sheet.as_mut() {
            Some(Sheet::Leave) => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => self.actions.push(Action::Quit),
                _ if stop => self.actions.push(Action::Quit),
                KeyCode::Esc | KeyCode::Char('n' | 'q') => self.sheet = None,
                _ => {}
            },
            Some(Sheet::Cohorts(at)) => {
                let last = self.army.cohorts.len().saturating_sub(1);
                match key.code {
                    KeyCode::Up => *at = at.checked_sub(1).unwrap_or(last),
                    KeyCode::Down => *at = if *at == last { 0 } else { *at + 1 },
                    KeyCode::Char(' ') => {
                        let at = *at;
                        self.toggle_cohort(at);
                    }
                    KeyCode::Char('a') => self.set_cohorts(Vec::new()),
                    KeyCode::Enter | KeyCode::Tab => self.sheet = None,
                    _ if close => self.sheet = None,
                    _ => {}
                }
            }
            Some(Sheet::Keys | Sheet::Notes(_))
                if close || matches!(key.code, KeyCode::Enter | KeyCode::Char('?' | 'x' | ' ') | KeyCode::F(1)) =>
            {
                self.sheet = None;
            }
            _ => {}
        }
    }

    fn has_scroll(&self) -> bool {
        self.view == View::Agent || (self.view == View::Campaign && !self.map)
    }

    fn scroll(&mut self) -> &mut Scroll {
        if self.view == View::Agent { &mut self.transcript } else { &mut self.log }
    }

    fn tab(&mut self) {
        match self.view {
            View::Camp => self.sheet = Some(Sheet::Cohorts(0)),
            View::Campaign => self.toggle_map(),
            View::Agent => {
                let count = self.campaign.as_ref().map_or(0, |c| c.agents.len());
                if count > 1 {
                    self.agent = (self.agent + 1) % count;
                    self.open_agent();
                }
            }
        }
    }

    fn toggle_map(&mut self) {
        if self.view != View::Camp {
            self.map = !(self.map && self.view == View::Campaign);
            self.view = View::Campaign;
            self.enter();
        }
    }

    fn back(&mut self) {
        match self.view {
            View::Agent => {
                self.view = View::Campaign;
                self.enter();
            }
            View::Campaign if self.map => {
                self.map = false;
                self.enter();
            }
            View::Campaign => self.go_to_camp(),
            View::Camp if self.picked.is_some() => self.picked = None,
            View::Camp => {}
        }
    }

    fn go_to_camp(&mut self) {
        self.open_seq += 1;
        self.reloading = false;
        self.view = View::Camp;
        let here = self.campaign.take().map(|c| c.id);
        self.picked = here.and_then(|id| self.camp.iter().position(|c| c.id == id));
        self.camp_stale = true;
        self.camp_asked = self.now.checked_sub(CAMP_PAUSE).unwrap_or(self.now);
        self.enter();
    }

    /// Up and down move through the text first, then through what is on screen.
    fn vertical(&mut self, down: bool) {
        if !self.editor.is_empty() {
            if !self.editor.vertical(self.order_width, down) {
                if down { self.newer() } else { self.older() }
            }
            return;
        }
        match self.view {
            View::Camp => {
                let count = if self.camp.is_empty() { IDEAS.len() } else { self.camp.len() };
                self.picked = step(self.picked, count, down);
            }
            View::Campaign => {
                let order = self.ranks();
                let at = order.iter().position(|i| *i == self.agent);
                if let Some(next) = step(at, order.len(), down) {
                    self.agent = order[next];
                    self.held = true;
                    self.show_dispatch();
                }
            }
            View::Agent => {
                let count = self.chosen_agent().map_or(0, |a| a.steps.len());
                self.step = step(self.step.or(count.checked_sub(1).filter(|_| !down)), count, down);
                if let Some(at) = self.step {
                    self.transcript.show(at);
                }
            }
        }
    }

    /// Move through the list at camp, up to its ends.
    fn roam(&mut self, by: isize) {
        let count = if self.camp.is_empty() { IDEAS.len() } else { self.camp.len() };
        let last = count as isize - 1;
        let at = match self.picked {
            Some(at) => (at as isize).saturating_add(by),
            None if by < 0 => 0,
            None => by - 1,
        };
        self.picked = Some(at.clamp(0, last) as usize);
    }

    /// Whether the newest line is in sight.
    pub fn is_at_end(&self) -> bool {
        match self.view {
            View::Camp => true,
            View::Campaign => self.map || self.log.is_at_end(),
            View::Agent => self.transcript.is_at_end(),
        }
    }

    /// Agents in the order they are listed: the latest order first.
    pub fn ranks(&self) -> Vec<usize> {
        let Some(campaign) = &self.campaign else { return Vec::new() };
        let mut all: Vec<usize> = (0..campaign.agents.len()).collect();
        all.sort_by_key(|i| std::cmp::Reverse(campaign.agents[*i].order));
        all
    }

    fn pick_on_map(&mut self, right: bool) {
        let order = self.ranks();
        let at = order.iter().position(|i| *i == self.agent);
        if let Some(next) = step(at, order.len(), right) {
            self.agent = order[next];
            self.held = true;
        }
    }

    /// Bring what the chosen agent reported into view.
    fn show_dispatch(&mut self) {
        if self.map {
            return;
        }
        let Some(campaign) = &self.campaign else { return };
        use crate::tui::model::Entry;
        let is_commander = campaign.agents.get(self.agent).is_some_and(|a| a.commands);
        let at = campaign.log.iter().rposition(|l| match &l.entry {
            Entry::Dispatch { agent, .. } | Entry::Report { agent, .. } => *agent == self.agent,
            Entry::Plan { .. } => is_commander,
            _ => false,
        });
        match at {
            Some(at) => self.log.show(at),
            None => self.log.go_to_end(),
        }
    }

    fn open_agent(&mut self) {
        if self.chosen_agent().is_some() {
            self.view = View::Agent;
            self.held = true;
            self.opened.clear();
            self.transcript.reset();
            self.enter();
        }
    }

    fn open_picked(&mut self) {
        match self.view {
            View::Camp => {
                let Some(at) = self.picked else { return };
                if let Some(campaign) = self.camp.get(at) {
                    self.open(campaign.id.clone(), campaign.is_board);
                } else if let Some(idea) = IDEAS.get(at) {
                    self.picked = None;
                    self.editor.set(*idea);
                }
            }
            View::Campaign => self.open_agent(),
            View::Agent => {
                if let Some(at) = self.step
                    && !self.opened.remove(&at)
                {
                    self.opened.insert(at);
                }
            }
        }
    }

    // ---- Orders ------------------------------------------------------------------------

    fn complete(&mut self, menu: &Menu, run: bool) {
        let (word, _) = &menu.items[self.menu_at];
        let argument = COMMANDS.iter().find(|c| word.strip_prefix('/') == Some(c.name)).map(|c| c.argument);
        let mut text = word.clone();
        let done = match argument {
            Some("") => run,
            Some(_) => false,
            // A word after a command finishes it, unless more is expected.
            None => run && self.editor.text().starts_with('/'),
        };
        if !done {
            text.push(' ');
        }
        self.editor.replace(menu.range.clone(), &text);
        self.menu_at = 0;
        if done {
            self.submit();
        }
    }

    fn submit(&mut self) {
        let text = self.editor.text().trim().to_string();
        if text.is_empty() {
            return self.open_picked();
        }
        if let Some(command) = text.strip_prefix('/') {
            let command = command.to_string();
            self.editor.take();
            return self.run_command(&command);
        }
        if self.is_sending() {
            return;
        }
        if self.army.chosen(&self.standing.cohorts).is_empty() {
            return self.say(Tone::Bad, "No agent CLI was found. Install one first, such as Claude Code or Codex.");
        }
        if let Some(limit) = self.legacy_budget.take() {
            self.save_standing();
            return self.say(
                Tone::Warn,
                format!("Your earlier ${limit:.2} spending limit is no longer enforced. Press Enter again to send without one."),
            );
        }
        let on_a_board = self.view != View::Camp && self.campaign.as_ref().is_some_and(|c| c.is_board);
        if !on_a_board && !self.standing.can_be_carried_out(&self.army) {
            let why = self.standing.held_back(&self.army).unwrap_or_default();
            return self.say(Tone::Warn, why);
        }

        let target = match (self.view, &self.campaign) {
            (View::Campaign | View::Agent, Some(c)) if c.is_board => {
                if matches!(c.phase, Phase::Halted | Phase::Dismissed) {
                    return self.say(Tone::Warn, "Nobody is listening. /advance calls everyone back.");
                }
                let mut handles = self.receivers().unwrap_or_default();
                if handles.iter().any(|h| h == "everyone") {
                    handles.clear();
                }
                Target::Board { id: c.id.clone(), handles }
            }
            (View::Campaign | View::Agent, Some(c)) if c.phase.is_open() => {
                self.queue.entry(c.id.clone()).or_default().push((text.clone(), self.standing.clone()));
                self.keep(&text);
                self.editor.take();
                return self.say(Tone::Quiet, "It goes out as soon as this order is done.");
            }
            (View::Campaign | View::Agent, Some(c)) => Target::FollowUp { mission: c.mission.clone() },
            _ => Target::New,
        };
        self.keep(&text);
        self.editor.take();
        self.log.go_to_end();
        if self.view == View::Agent && !matches!(target, Target::Board { .. }) {
            self.back();
        }
        self.held = false;
        if matches!(target, Target::New) {
            self.open_seq += 1;
            self.reloading = false;
            self.opening += 1;
        }
        let folder = matches!(target, Target::New).then(|| self.folder.display().to_string());
        self.sending = Some(text.clone());
        self.feed.send(text, self.standing.clone(), folder, target, self.open_seq);
    }

    /// Remember an order, to find it again with the arrows.
    fn keep(&mut self, order: &str) {
        self.recalled = None;
        self.history.retain(|h| h != order);
        self.history.push(order.to_string());
        let extra = self.history.len().saturating_sub(200);
        self.history.drain(..extra);
        if let Ok(json) = serde_json::to_string(&self.history) {
            self.feed.remember("orders", json);
        }
    }

    fn older(&mut self) {
        let at = match self.recalled {
            Some(0) => return,
            Some(at) => at - 1,
            None if self.history.is_empty() => return,
            None => {
                self.draft = self.editor.text().to_string();
                self.history.len() - 1
            }
        };
        self.recalled = Some(at);
        self.editor.set(self.history[at].clone());
    }

    fn newer(&mut self) {
        let Some(at) = self.recalled else { return };
        if at + 1 < self.history.len() {
            self.recalled = Some(at + 1);
            self.editor.set(self.history[at + 1].clone());
        } else {
            self.recalled = None;
            self.editor.set(std::mem::take(&mut self.draft));
        }
    }

    fn save_standing(&mut self) {
        if let Ok(json) = serde_json::to_string(&self.standing) {
            self.feed.remember("standing", json);
        }
    }

    pub fn change_formation(&mut self, formation: Formation) {
        let inside = self.view != View::Camp;
        if let Some(c) = self.campaign.as_ref().filter(|_| inside) {
            if c.is_board {
                return self.say(Tone::Quiet, "This campaign stays in open order. Start a new one from camp to change that.");
            }
            if formation == Formation::Open {
                // An open order cannot follow a mission, so go on to the next one.
                return self.change_formation(if self.standing.formation == Formation::Circle {
                    Formation::Legion
                } else {
                    Formation::Circle
                });
            }
        }
        self.standing.formation = formation;
        self.save_standing();
        self.legion.form(Shape::Formation(formation), self.now);
        self.named_again = Some(self.now);
    }

    fn toggle_cohort(&mut self, at: usize) {
        let Some(cohort) = self.army.cohorts.get(at) else { return };
        if !cohort.ready {
            let why = format!("{}: {}.", cohort.name, cohort.missing());
            return self.say(Tone::Warn, why);
        }
        let mut ids: Vec<String> =
            self.army.chosen(&self.standing.cohorts).iter().map(|c| c.id.clone()).collect();
        if let Some(i) = ids.iter().position(|id| *id == cohort.id) {
            if ids.len() == 1 {
                return self.say(Tone::Warn, "Somebody has to go.");
            }
            ids.remove(i);
        } else {
            ids.push(cohort.id.clone());
        }
        self.set_cohorts(ids);
    }

    fn set_cohorts(&mut self, ids: Vec<String>) {
        // Everybody who can go is the same as nobody in particular, and stays right when
        // another CLI is installed later.
        let everyone: Vec<&str> =
            self.army.cohorts.iter().filter(|c| c.ready && c.is_agent()).map(|c| c.id.as_str()).collect();
        let all = ids.len() == everyone.len() && everyone.iter().all(|e| ids.iter().any(|i| i == e));
        self.standing.cohorts = if all { Vec::new() } else { ids };
        self.save_standing();
    }

    fn recall(&mut self) {
        let Some(campaign) = &self.campaign else { return };
        if !campaign.is_busy() {
            return self.say(Tone::Quiet, "Nothing is running.");
        }
        let in_agent = self.view == View::Agent && campaign.is_board;
        match campaign.agents.get(self.agent) {
            Some(agent) if in_agent => self.feed.recall_agent(campaign.id.clone(), agent.key.clone()),
            _ => self.feed.recall(campaign),
        }
    }

    fn copy(&mut self) {
        let text = match (self.view, &self.campaign) {
            (View::Agent, _) => self.chosen_agent().and_then(|a| {
                a.steps.iter().rev().find_map(|s| match s {
                    Step::Said(text) => Some(text.clone()),
                    _ => None,
                })
            }),
            (_, Some(c)) => c.last_words().map(String::from),
            _ => None,
        };
        match text {
            Some(text) => {
                self.actions.push(Action::Copy(text));
                self.say(Tone::Good, "Copied.");
            }
            None => self.say(Tone::Quiet, "There is nothing to copy yet."),
        }
    }

    fn take_over(&mut self) {
        let Some(agent) = self.chosen_agent().filter(|_| self.view != View::Camp) else {
            return self.say(Tone::Quiet, "Open a campaign and choose an agent first.");
        };
        let name = agent.name.clone();
        if self.drill {
            return self.say(Tone::Quiet, "In a drill there is nobody to take over from.");
        }
        if agent.state.is_busy() {
            return self.say(Tone::Warn, format!("{name} is still working. Wait for it, or recall it first."));
        }
        let Some((provider, session)) = agent.session.clone() else {
            return self.say(Tone::Warn, format!("{name} has not started a session yet."));
        };
        let folder = agent.folder.clone().or_else(|| self.campaign.as_ref().and_then(|c| c.folder.clone()));
        match self.army.of(&provider).and_then(|c| c.take_over(&session)) {
            Some((program, args)) => self.actions.push(Action::TakeOver { name, program, args, folder }),
            None => self.say(Tone::Warn, format!("{name} did not run in a CLI that can be opened.")),
        }
    }

    fn run_command(&mut self, line: &str) {
        let (typed, argument) = line.split_once(' ').unwrap_or((line, ""));
        let argument = argument.trim();
        // The start of a name is enough.
        let found = self.commands().find(|c| c.name == typed).or_else(|| self.commands().find(|c| c.name.starts_with(typed)));
        let Some(command) = found else {
            return self.say(Tone::Warn, format!("There is no command /{typed} here."));
        };
        let on_off = |on: bool| if on { "on" } else { "off" };
        let board = self.campaign.as_ref().filter(|c| c.is_board).map(|c| c.id.clone());
        match command.name {
            "formation" => match Formation::find(argument) {
                Some(formation) => self.change_formation(formation),
                None => self.change_formation(self.standing.formation.next()),
            },
            "cohorts" => self.sheet = Some(Sheet::Cohorts(0)),
            "tribune" => {
                self.standing.tribune = !self.standing.tribune;
                self.save_standing();
                self.say(Tone::Quiet, format!("Tribune {}.", on_off(self.standing.tribune)));
            }
            "worktrees" => {
                self.standing.worktrees = !self.standing.worktrees;
                self.save_standing();
                match self.standing.held_back(&self.army) {
                    Some(note) => self.say(Tone::Warn, format!("Worktrees on. {note}")),
                    None => self.say(Tone::Quiet, format!("Worktrees {}.", on_off(self.standing.worktrees))),
                }
            }
            "march" if argument.is_empty() => self.say(Tone::Warn, "Name the file with the plan, such as /march plan.json"),
            "march" => {
                if let Some(limit) = self.legacy_budget.take() {
                    self.save_standing();
                    self.editor.set(format!("/march {argument}"));
                    return self.say(
                        Tone::Warn,
                        format!("Your earlier ${limit:.2} spending limit is no longer enforced. Press Enter again to march without one."),
                    );
                }
                let file = self.folder.join(argument);
                self.open_seq += 1;
                self.reloading = false;
                self.opening += 1;
                self.sending = Some(format!("/march {argument}"));
                self.feed.march(file, self.standing.clone(), Some(self.folder.display().to_string()), self.open_seq);
            }
            "recall" => self.recall(),
            "map" => self.toggle_map(),
            "takeover" => self.take_over(),
            "notes" => self.read_notes(),
            "copy" => self.copy(),
            "enlist" => {
                let mut words = argument.split_whitespace();
                let name = words.next().unwrap_or_default().to_string();
                let cohort = words.next().and_then(|id| self.army.find(id)).map(|c| c.provider.clone());
                let role = words.collect::<Vec<_>>().join(" ");
                match (board, cohort) {
                    (Some(board), Some(provider)) => {
                        let role = if role.is_empty() { "specialist".into() } else { role };
                        self.feed.enlist(board, name, provider, role);
                    }
                    _ => self.say(Tone::Warn, "Give a name and a cohort, such as /enlist tester codex"),
                }
            }
            "halt" | "advance" | "dismiss" => {
                if let Some(board) = board {
                    self.feed.board(board, match command.name {
                        "halt" => BoardChange::Halt,
                        "advance" => BoardChange::Advance,
                        _ => BoardChange::Dismiss,
                    });
                }
            }
            "camp" => self.go_to_camp(),
            "motion" => {
                self.motion = !self.motion;
                self.legion = Legion::new(self.now, !self.motion);
                self.feed.remember("motion", on_off(self.motion).into());
                self.say(Tone::Quiet, format!("Motion {}.", on_off(self.motion)));
            }
            "help" => self.sheet = Some(Sheet::Keys),
            "quit" => self.leave(),
            _ => {}
        }
    }

    fn read_notes(&mut self) {
        let Some(campaign) = &self.campaign else { return };
        let id = if campaign.is_board { campaign.id.clone() } else { campaign.mission.clone() };
        self.feed.notes(id);
    }

    // ---- Mouse -------------------------------------------------------------------------

    fn mouse(&mut self, mouse: MouseEvent) {
        if self.sheet.is_some() {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.last_input = self.now;
                self.sheet = None;
            }
            return;
        }
        if self.menu().is_some() {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.last_input = self.now;
                self.menu_closed = true;
            }
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        let hit = |app: &Self| {
            let inside = |r: &Rect| (r.x..r.right()).contains(&x) && (r.y..r.bottom()).contains(&y);
            app.places.rows.iter().rev().find(|(r, _)| inside(r)).map(|(_, h)| *h)
        };
        match mouse.kind {
            MouseEventKind::ScrollUp if self.view == View::Camp => self.roam(-1),
            MouseEventKind::ScrollDown if self.view == View::Camp => self.roam(1),
            MouseEventKind::ScrollUp if self.has_scroll() => self.scroll().by(3),
            MouseEventKind::ScrollDown if self.has_scroll() => self.scroll().by(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                self.last_input = self.now;
                match hit(self) {
                    Some(Hit::Campaign(i) | Hit::Idea(i)) => {
                        self.picked = Some(i);
                        self.open_picked();
                    }
                    Some(Hit::Agent(i)) => {
                        // Click once to choose, and once more to go in.
                        if self.agent == i && self.held {
                            self.open_agent();
                        } else {
                            self.agent = i;
                            self.held = true;
                            self.show_dispatch();
                        }
                    }
                    Some(Hit::Log) => {
                        use crate::tui::model::Entry;
                        let entry = self.log.block_at(y).and_then(|i| self.campaign.as_ref()?.log.get(i));
                        if let Some(Entry::Dispatch { agent, .. } | Entry::Report { agent, .. }) = entry.map(|l| &l.entry) {
                            self.agent = *agent;
                            self.open_agent();
                        }
                    }
                    Some(Hit::Transcript) => {
                        if let Some(at) = self.transcript.block_at(y) {
                            self.step = Some(at);
                            self.open_picked();
                        }
                    }
                    Some(Hit::Camp) => self.go_to_camp(),
                    Some(Hit::Title) => self.back(),
                    Some(Hit::Formation) => self.change_formation(self.standing.formation.next()),
                    Some(Hit::Cohorts) => self.sheet = Some(Sheet::Cohorts(0)),
                    None => {}
                }
            }
            _ => {}
        }
    }

    pub fn usage(&self) -> Option<UsageStats> {
        self.campaign.as_ref().filter(|_| self.view != View::Camp).map(Campaign::usage)
    }
}

const NOTICE: Duration = Duration::from_millis(4_500);
const ARMED: Duration = Duration::from_millis(2_500);
/// How long the soldiers hold a formation before they spell the name again.
const NAMED: Duration = Duration::from_millis(3_200);
const CAMP_PAUSE: Duration = Duration::from_millis(400);

pub fn is_running(campaign: &CampaignSummary) -> bool {
    if campaign.is_board {
        campaign.working > 0
    } else {
        !matches!(campaign.status.as_str(), "completed" | "partial" | "failed" | "cancelled")
    }
}

/// The next place in a list, starting over at the end.
fn step(at: Option<usize>, count: usize, down: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (at, down) {
        (None, true) => 0,
        (None, false) => count - 1,
        (Some(i), true) => (i + 1) % count,
        (Some(i), false) => (i + count - 1) % count,
    })
}
