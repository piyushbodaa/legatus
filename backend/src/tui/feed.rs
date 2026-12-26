//! Everything the screen has to wait for happens here, away from it: reading the
//! database, listening to the engine, and carrying out orders.

use crate::army::{Army, Formation, Standing, address};
use crate::models::{
    CreateMissionRequest, EnlistAgentRequest, PostBoardMessageRequest, SwarmEvent, SwarmEventKind,
    TaskNodeSpec, Topology,
};
use crate::orchestrator::OrchestratorEngine;
use crate::store::{CampaignSummary, Store};
use crate::tui::model::{Campaign, Extra, Tone, readable_error};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;

/// Something for the screen to react to.
pub enum Msg {
    Input(crossterm::event::Event),
    Event(Box<(SwarmEvent, Extra)>),
    /// Events went by too fast to follow. What is on screen has to be read again.
    Missed,
    /// Another process has changed the records.
    Elsewhere,
    Camp(Vec<CampaignSummary>),
    /// A campaign was read, or an order was accepted and this is its campaign.
    Opened(u64, Box<Campaign>),
    /// Blackboard notes fetched asynchronously for `/notes`.
    Notes(Vec<(String, String, String)>),
    /// An order went out to a campaign that is on screen already.
    Sent,
    Failed(Job, String),
    Notice(Tone, String),
    /// The version of a cohort's CLI.
    Version(String, String),
    Branch(PathBuf, Option<String>),
    /// The terminal was closed, or Legatus was told to stop.
    HangUp,
}

/// What did not work, which decides what has to be put right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    /// Reading a campaign to show it.
    Open,
    /// An order that starts a campaign.
    Start,
    /// An order to a campaign that is there.
    Send,
    Other,
}

/// Where an order goes.
#[derive(Debug, Clone)]
pub enum Target {
    New,
    /// The same campaign, once its latest mission is over.
    FollowUp { mission: String },
    Board { id: String, handles: Vec<String> },
}

#[derive(Clone)]
pub struct Feed {
    pub engine: OrchestratorEngine,
    pub army: Arc<Army>,
    pub tx: Sender<Msg>,
    runtime: Handle,
}

impl Feed {
    pub fn start(engine: OrchestratorEngine, army: Arc<Army>, tx: Sender<Msg>, runtime: Handle) -> Self {
        let feed = Self { engine, army, tx, runtime };
        let mut events = feed.engine.events.subscribe();
        let listener = feed.clone();
        feed.runtime.spawn(async move {
            loop {
                let msg = match events.recv().await {
                    // Only events that need a supplementary database row hop onto the blocking pool.
                    Ok(event) if !event.kind.needs_extra() => {
                        Msg::Event(Box::new((event, Extra::None)))
                    }
                    Ok(event) => {
                        let fetcher = listener.clone();
                        match tokio::task::spawn_blocking(move || {
                            let extra = fetcher.extra(&event);
                            (event, extra)
                        })
                        .await
                        {
                            Ok(pair) => Msg::Event(Box::new(pair)),
                            Err(_) => Msg::Missed,
                        }
                    }
                    Err(RecvError::Lagged(_)) => Msg::Missed,
                    Err(RecvError::Closed) => return,
                };
                if listener.tx.send(msg).is_err() {
                    return;
                }
            }
        });
        feed
    }

    /// Notice what is done in other terminals. Asking costs next to nothing.
    pub fn watch_records(&self) {
        let feed = self.clone();
        self.runtime.spawn(async move {
            let mut known = feed.engine.store.changes_elsewhere().ok();
            loop {
                tokio::time::sleep(crate::orchestrator::LOOK_AROUND).await;
                let now = feed.engine.store.changes_elsewhere().ok();
                if now != known && feed.tx.send(Msg::Elsewhere).is_err() {
                    return;
                }
                known = now;
            }
        });
    }

    fn extra(&self, event: &SwarmEvent) -> Extra {
        use SwarmEventKind as Kind;
        let store = &self.engine.store;
        let id = event.mission_id.as_str();
        let found = match event.kind {
            Kind::MissionCreated | Kind::MissionCompleted | Kind::MissionFailed | Kind::MissionCancelled => {
                store.get_mission(id).map(|m| Extra::Mission(Box::new(m)))
            }
            Kind::TaskQueued | Kind::TaskSpawned | Kind::TaskCompleted | Kind::TaskFailed => {
                store.get_task(event.task_id.as_deref().unwrap_or_default()).map(|t| Extra::Task(Box::new(t)))
            }
            Kind::BoardMessagePosted => {
                let seq = event.data["seq"].as_u64().unwrap_or(1);
                store.list_board_messages(id, seq.saturating_sub(1), 1).map(|mut found| match found.pop() {
                    Some(message) => Extra::Message(Box::new(message)),
                    None => Extra::None,
                })
            }
            Kind::BoardAgentEnlisted | Kind::BoardAgentStateChanged => {
                let handle = event.data["handle"].as_str().unwrap_or_default();
                store.get_board_agent(id, handle).map(|a| Extra::Member(Box::new(a)))
            }
            Kind::BoardStatusChanged => store.get_board(id).map(|b| Extra::Board(Box::new(b))),
            _ => Ok(Extra::None),
        };
        found.unwrap_or_default()
    }

    /// Do something slow, and send what comes of it.
    fn work(&self, kind: Job, job: impl FnOnce(&Self) -> crate::error::Result<Option<Msg>> + Send + 'static) {
        let feed = self.clone();
        self.runtime.spawn_blocking(move || {
            // The engine starts agents on the runtime this thread belongs to.
            let _here = feed.runtime.enter();
            let msg = job(&feed).unwrap_or_else(|e| Some(Msg::Failed(kind, readable_error(&e.to_string()))));
            if let Some(msg) = msg {
                let _ = feed.tx.send(msg);
            }
        });
    }

    pub fn refresh_camp(&self) {
        self.work(Job::Other, |feed| Ok(Some(Msg::Camp(feed.engine.store.list_campaigns(200)?))));
    }

    pub fn open(&self, id: String, is_board: bool, seq: u64) {
        self.work(Job::Open, move |feed| feed.opened(&id, is_board, seq));
    }

    pub fn notes(&self, id: String) {
        self.work(Job::Other, move |feed| {
            let notes = feed
                .engine
                .store
                .list_blackboard(&id)?
                .into_iter()
                .map(|n| (n.key, n.author, n.value.as_str().map_or_else(|| n.value.to_string(), String::from)))
                .collect();
            Ok(Some(Msg::Notes(notes)))
        });
    }

    fn opened(&self, id: &str, is_board: bool, seq: u64) -> crate::error::Result<Option<Msg>> {
        Ok(Some(Msg::Opened(seq, Box::new(self.read(id, is_board)?))))
    }

    pub fn read(&self, id: &str, is_board: bool) -> crate::error::Result<Campaign> {
        read_campaign(&self.engine.store, self.army.clone(), id, is_board)
    }

    /// Carry out an order.
    pub fn send(&self, order: String, standing: Standing, folder: Option<String>, target: Target, seq: u64) {
        let kind = if matches!(target, Target::New) { Job::Start } else { Job::Send };
        self.work(kind, move |feed| {
            let engine = &feed.engine;
            match target {
                Target::Board { id, handles } => {
                    let handles: Vec<&str> = handles.iter().map(String::as_str).collect();
                    let content = address(&order, &handles);
                    engine.boards.post_message(
                        &id,
                        PostBoardMessageRequest { sender: "human".into(), sender_kind: "human".into(), content },
                    )?;
                    Ok(Some(Msg::Sent))
                }
                Target::New if standing.formation == Formation::Open => {
                    let request = standing.board(&feed.army, &order, folder);
                    feed.opened(&engine.boards.create_board(request)?.board.id, true, seq)
                }
                Target::New => {
                    let request = standing.mission(&feed.army, &order, folder);
                    feed.opened(&engine.submit_mission(request)?.0.id, false, seq)
                }
                Target::FollowUp { mission } => {
                    let request = standing.mission(&feed.army, &order, folder);
                    engine.submit_mission(engine.follow_up(&mission, request)?)?;
                    // The campaign is already on screen, and hears about it like everyone else.
                    Ok(Some(Msg::Sent))
                }
            }
        });
    }

    /// Send agents on a march: a plan that somebody wrote down beforehand.
    pub fn march(&self, file: PathBuf, standing: Standing, folder: Option<String>, seq: u64) {
        self.work(Job::Start, move |feed| {
            let request = march_request(&feed.army, &standing, &file, folder)?;
            feed.opened(&feed.engine.submit_mission(request)?.0.id, false, seq)
        });
    }

    pub fn recall(&self, campaign: &Campaign) {
        let (id, is_board) = (campaign.id.clone(), campaign.is_board);
        let mission = campaign.mission.clone();
        self.work(Job::Other, move |feed| {
            if is_board {
                feed.engine.boards.interrupt(&id, None);
            } else {
                feed.engine.cancel_mission(&mission)?;
            }
            Ok(Some(Msg::Notice(Tone::Quiet, "Recalled.".into())))
        });
    }

    pub fn recall_agent(&self, board: String, handle: String) {
        self.work(Job::Other, move |feed| {
            feed.engine.boards.interrupt(&board, Some(&handle));
            Ok(Some(Msg::Notice(Tone::Quiet, format!("{handle} was stopped."))))
        });
    }

    pub fn board(&self, id: String, change: BoardChange) {
        self.work(Job::Other, move |feed| {
            let boards = &feed.engine.boards;
            let said = match change {
                BoardChange::Halt => {
                    boards.pause_board(&id)?;
                    "Halted. Nobody starts anything new until you say /advance."
                }
                BoardChange::Advance => {
                    boards.resume_board(&id)?;
                    "Ready again."
                }
                BoardChange::Dismiss => {
                    boards.stop_board(&id)?;
                    "Dismissed. /advance calls everyone back."
                }
            };
            Ok(Some(Msg::Notice(Tone::Quiet, said.into())))
        });
    }

    pub fn enlist(&self, board: String, handle: String, provider: String, role: String) {
        self.work(Job::Other, move |feed| {
            feed.engine.boards.enlist_agent(
                &board,
                EnlistAgentRequest {
                    handle,
                    role,
                    department: None,
                    route: provider,
                    model_override: None,
                    system_prompt: None,
                    working_dir: None,
                    use_worktree: None,
                    initial_brief: None,
                },
            )?;
            Ok(None)
        });
    }

    pub fn remember(&self, key: &'static str, value: String) {
        self.work(Job::Other, move |feed| {
            feed.engine.store.set_preference(key, &value)?;
            Ok(None)
        });
    }

    /// Ask each CLI for its version, using cached binary fingerprints where fresh and
    /// probing only uncached or changed binaries concurrently.
    pub fn ask_versions(&self) {
        let mut cache = load_version_cache(&self.engine.store);
        let mut stale = Vec::new();
        for cohort in self
            .army
            .cohorts
            .iter()
            .filter(|c| c.ready && !c.is_simulated() && c.kind != crate::config::ProviderKind::CustomCli)
        {
            let (Some(binary), id) = (cohort.binary.clone(), cohort.id.clone()) else {
                continue;
            };
            if binary.contains('/') || binary.contains('\\') {
                continue;
            }
            if let Some(hit) = cached_version(&cache, &binary) {
                if !hit.is_empty() {
                    let _ = self.tx.send(Msg::Version(id, hit));
                }
            } else {
                stale.push((id, binary));
            }
        }
        if stale.is_empty() {
            return;
        }
        let store = self.engine.store.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let mut tasks = Vec::with_capacity(stale.len());
            for (id, binary) in stale {
                tasks.push(tokio::spawn(async move {
                    let ver = version(&binary).await;
                    (id, binary, ver)
                }));
            }
            let mut updated = false;
            for handle in tasks {
                if let Ok((id, binary, Some(ver))) = handle.await {
                    let _ = tx.send(Msg::Version(id, ver.clone()));
                    if record_cached_version(&mut cache, &binary, ver) {
                        updated = true;
                    }
                }
            }
            if updated {
                save_version_cache(&store, &cache);
            }
        });
    }

    pub fn ask_branch(&self, folder: PathBuf) {
        self.work(Job::Other, move |_| {
            let branch = branch(&folder);
            Ok(Some(Msg::Branch(folder, branch)))
        });
    }
}

#[derive(Debug, Clone, Copy)]
pub enum BoardChange {
    Halt,
    Advance,
    Dismiss,
}

/// The request for a march, from a file with a whole request or only a list of tasks.
pub fn march_request(
    army: &Army,
    standing: &Standing,
    file: &Path,
    folder: Option<String>,
) -> crate::error::Result<CreateMissionRequest> {
    let shown = file.display();
    let raw = std::fs::read_to_string(file)
        .map_err(|e| crate::error::LegatusError::Validation(format!("cannot read {shown}: {e}")))?;
    let name = file.file_stem().map_or("plan".into(), |s| s.to_string_lossy());
    let unclear = |e| crate::error::LegatusError::Validation(format!("{shown} is not a plan Legatus can read: {e}"));
    let mut request = if raw.trim_start().starts_with('[') {
        let tasks: Vec<TaskNodeSpec> = serde_json::from_str(&raw).map_err(unclear)?;
        let mut request = standing.mission(army, &format!("Carry out the plan in {name}"), None);
        request.tasks = tasks;
        request
    } else {
        serde_json::from_str::<CreateMissionRequest>(&raw).map_err(unclear)?
    };
    request.topology = Topology::Dag;
    if request.working_dir.is_none() {
        request.working_dir = folder;
    }
    Ok(request)
}

/// Read a campaign synchronously without starting a live `Feed` or Tokio runtime.
pub fn read_campaign(
    store: &Store,
    army: Arc<Army>,
    id: &str,
    is_board: bool,
) -> crate::error::Result<Campaign> {
    read_campaign_impl(store, army, id, is_board, false)
}

/// Read only the campaign-log events (skipping per-tool step telemetry) for `legatus report --full`.
pub fn read_campaign_for_report(
    store: &Store,
    army: Arc<Army>,
    id: &str,
    is_board: bool,
) -> crate::error::Result<Campaign> {
    read_campaign_impl(store, army, id, is_board, true)
}

fn read_campaign_impl(
    store: &Store,
    army: Arc<Army>,
    id: &str,
    is_board: bool,
    log_only: bool,
) -> crate::error::Result<Campaign> {
    /// Far more than any agent does, and a guard against a runaway one.
    const EVENTS: usize = 40_000;
    if is_board {
        let (detail, events) = store.load_board_campaign_snapshot(id, EVENTS, log_only)?;
        return Ok(Campaign::of_board(army, &detail, &events));
    }
    let missions = store.load_campaign_missions_snapshot(id, EVENTS, log_only)?;
    if missions.is_empty() {
        return Err(crate::error::LegatusError::NotFound(
            "this campaign is no longer there".into(),
        ));
    }
    Ok(Campaign::of_missions(army, &missions))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedVersion {
    pub version: String,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub checked_at: u64,
}

const VERSION_CACHE_KEY: &str = "cli_versions_v1";
const VERSION_TTL_SECS: u64 = 600;

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn binary_fingerprint(binary: &str) -> Option<(String, u64, i64, u32)> {
    let (ready, detail) = crate::providers::cli::presence(binary);
    if !ready {
        return None;
    }
    let path = Path::new(&detail);
    // Not where a link leads: mise, volta and others link every program to the same launcher.
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    let (sec, nsec) = match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => (-(e.duration().as_secs() as i64), e.duration().subsec_nanos()),
    };
    Some((detail.clone(), meta.len(), sec, nsec))
}

pub fn load_version_cache(store: &Store) -> HashMap<String, CachedVersion> {
    store
        .preference(VERSION_CACHE_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_version_cache(store: &Store, cache: &HashMap<String, CachedVersion>) {
    if let Ok(raw) = serde_json::to_string(cache) {
        let _ = store.set_preference(VERSION_CACHE_KEY, &raw);
    }
}

pub fn cached_version(cache: &HashMap<String, CachedVersion>, binary: &str) -> Option<String> {
    let (key, size, mtime_sec, mtime_nsec) = binary_fingerprint(binary)?;
    let entry = cache.get(&key)?;
    let age = now_epoch_secs().saturating_sub(entry.checked_at);
    if entry.size == size
        && entry.mtime_sec == mtime_sec
        && entry.mtime_nsec == mtime_nsec
        && age < VERSION_TTL_SECS
    {
        Some(entry.version.clone())
    } else {
        None
    }
}

pub fn record_cached_version(
    cache: &mut HashMap<String, CachedVersion>,
    binary: &str,
    version: String,
) -> bool {
    let Some((key, size, mtime_sec, mtime_nsec)) = binary_fingerprint(binary) else {
        return false;
    };
    cache.insert(
        key,
        CachedVersion {
            version,
            size,
            mtime_sec,
            mtime_nsec,
            checked_at: now_epoch_secs(),
        },
    );
    true
}

/// The version a CLI reports about itself, without the words around it.
pub async fn version(binary: &str) -> Option<String> {
    let mut command = tokio::process::Command::new(binary);
    command.arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output()).await.ok()?.ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.split_whitespace()
        .map(|w| w.trim_start_matches('v').trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        // What follows a plus sign only tells which build it is.
        .map(|w| w.split('+').next().unwrap_or(w).to_string())
}

/// The branch checked out in a folder. Reading the file is much faster than asking git.
pub fn branch(folder: &Path) -> Option<String> {
    let git = folder.ancestors().map(|d| d.join(".git")).find(|p| p.exists())?;
    let git = if git.is_file() {
        let link = std::fs::read_to_string(&git).ok()?;
        git.parent()?.join(link.strip_prefix("gitdir:")?.trim())
    } else {
        git
    };
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    Some(head.strip_prefix("ref: refs/heads/").map_or_else(|| head.chars().take(7).collect(), String::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_is_a_list_of_tasks_or_a_whole_request() {
        let folder = tempfile::tempdir().unwrap();
        let read = |plan: &str| {
            let file = folder.path().join("plan.json");
            std::fs::write(&file, plan).unwrap();
            march_request(&Army::default(), &Standing::default(), &file, Some("/work".into()))
        };
        let task = r#"{"key": "a", "title": "A", "description": "Do it."}"#;
        let list = read(&format!(" [{task}]")).unwrap();
        assert_eq!((list.objective.as_str(), list.tasks.len()), ("Carry out the plan in plan", 1));
        assert_eq!(list.working_dir.as_deref(), Some("/work"));
        let whole = read(&format!(r#"{{"objective": "Ship it", "working_dir": "/else", "tasks": [{task}]}}"#)).unwrap();
        assert_eq!((whole.objective.as_str(), whole.working_dir.as_deref()), ("Ship it", Some("/else")));

        let wrong = |plan: &str| read(plan).unwrap_err().to_string();
        assert!(wrong(r#"[{"key": "a"}]"#).contains("missing field `title`"));
        assert!(wrong(r#"{"tasks": []}"#).contains("missing field `objective`"));

        // Legacy plan files with non-zero spending limits must fail closed instead of running uncapped.
        for capped in [
            format!(r#"{{"objective": "Ship it", "max_budget_usd": 4, "tasks": [{task}]}}"#),
            format!(r#"{{"objective": "Ship it", "max_budget_usd": 4.0, "tasks": [{task}]}}"#),
            format!(r#"{{"objective": "Ship it", "max_budget_usd": -2.0, "tasks": [{task}]}}"#),
        ] {
            let err = wrong(&capped);
            assert!(err.contains("max_budget_usd") && err.contains("no longer supported"), "{err}");
        }
        // Zero or null meant "no limit" and remains accepted.
        for uncapped in [
            format!(r#"{{"objective": "Ship it", "max_budget_usd": 0, "tasks": [{task}]}}"#),
            format!(r#"{{"objective": "Ship it", "max_budget_usd": 0.0, "tasks": [{task}]}}"#),
            format!(r#"{{"objective": "Ship it", "max_budget_usd": null, "tasks": [{task}]}}"#),
        ] {
            read(&uncapped).expect(&uncapped);
        }
    }

    #[cfg(unix)]
    #[test]
    fn programs_behind_one_launcher_keep_their_own_versions() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("mise");
        std::fs::write(&launcher, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&launcher, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let [claude, codex] = ["claude", "codex"].map(|name| {
            let link = dir.path().join(name);
            std::os::unix::fs::symlink(&launcher, &link).unwrap();
            link.display().to_string()
        });
        let mut cache = HashMap::new();
        assert!(record_cached_version(&mut cache, &claude, "1.1.1".into()));
        assert!(record_cached_version(&mut cache, &codex, "2.2.2".into()));
        assert_eq!(cached_version(&cache, &claude).as_deref(), Some("1.1.1"));
        assert_eq!(cached_version(&cache, &codex).as_deref(), Some("2.2.2"));
    }
}
