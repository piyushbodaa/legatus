//! What you command: the formations agents work in, and the cohorts they come from.
//!
//! A cohort is an agent CLI on this machine. An order goes to a formation, which decides
//! how the chosen cohorts work together on it.

use crate::config::{LegatusConfig, ProviderKind};
use crate::models::{
    CreateBoardRequest, CreateMissionRequest, EnlistAgentRequest, Topology,
};
use crate::providers::ProviderStatus;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// How agents work together on an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Formation {
    /// One agent plans, the others each take a part
    #[default]
    Legion,
    /// Several agents take the same order, each from its own angle
    Wedge,
    /// Agents debate in rounds, then settle on an answer
    Circle,
    /// Agents stay, talk to each other, and wait to be named
    Open,
}

impl Formation {
    pub const ALL: [Self; 4] = [Self::Legion, Self::Wedge, Self::Circle, Self::Open];

    pub fn name(self) -> &'static str {
        match self {
            Self::Legion => "Legion",
            Self::Wedge => "Wedge",
            Self::Circle => "Circle",
            Self::Open => "Open order",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Legion => "one agent plans, the others each take a part",
            Self::Wedge => "several agents take the same order, each from its own angle",
            Self::Circle => "agents debate in rounds, then settle on an answer",
            Self::Open => "agents stay, talk to each other, and wait to be named",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    pub fn find(word: &str) -> Option<Self> {
        let word = word.trim().to_lowercase();
        Self::ALL
            .into_iter()
            .find(|f| !word.is_empty() && f.name().to_lowercase().starts_with(&word))
    }
}

/// The formation a mission was fought in. A march follows a plan written beforehand.
pub fn formation_name(topology: Option<Topology>) -> &'static str {
    match topology {
        Some(Topology::Legion) => Formation::Legion.name(),
        Some(Topology::Swarm) => Formation::Wedge.name(),
        Some(Topology::Council) => Formation::Circle.name(),
        Some(Topology::Dag) => "March",
        None => Formation::Open.name(),
    }
}

/// An agent CLI that can be sent into the field.
#[derive(Debug, Clone, PartialEq)]
pub struct Cohort {
    /// What you type: `claude`, `codex`.
    pub id: String,
    /// What it is called: `Claude Code`, `Codex`.
    pub name: String,
    /// Its entry in the configuration, which does the ordinary work.
    pub provider: String,
    /// A stronger entry for the same CLI. It plans, reviews and writes the report.
    pub senior: Option<String>,
    pub kind: ProviderKind,
    pub ready: bool,
    pub binary: Option<String>,
    pub model: Option<String>,
}

impl Cohort {
    /// Whether it can read files and run commands, not only answer.
    pub fn is_agent(&self) -> bool {
        self.kind.is_cli() || self.is_simulated()
    }

    /// Why it cannot take part.
    pub fn missing(&self) -> &'static str {
        "not installed"
    }

    pub fn is_simulated(&self) -> bool {
        matches!(self.kind, ProviderKind::Mock | ProviderKind::Drill)
    }

    fn senior(&self) -> &str {
        self.senior.as_deref().unwrap_or(&self.provider)
    }

    /// The command that opens a session of this cohort in its own interface.
    pub fn take_over(&self, session: &str) -> Option<(String, Vec<String>)> {
        let session = crate::providers::cli::valid_session_id(session).ok()?;
        let args: &[&str] = match self.kind {
            ProviderKind::ClaudeCli | ProviderKind::GrokCli | ProviderKind::HermesCli => &["--resume"],
            ProviderKind::CodexCli | ProviderKind::MuseCli => &["resume"],
            ProviderKind::AgyCli => &["--conversation"],
            ProviderKind::OpencodeCli => &["--session"],
            _ => return None,
        };
        let binary = self
            .binary
            .clone()
            .or_else(|| self.kind.default_binary().map(String::from))?;
        let args = args.iter().copied().chain([session]).map(String::from).collect();
        Some((binary, args))
    }
}

/// Short and full name for the CLIs Legatus knows.
fn known(kind: ProviderKind) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        ProviderKind::ClaudeCli => ("claude", "Claude Code"),
        ProviderKind::CodexCli => ("codex", "Codex"),
        ProviderKind::GrokCli => ("grok", "Grok Build"),
        ProviderKind::AgyCli => ("antigravity", "Antigravity"),
        ProviderKind::MuseCli => ("muse", "Muse Code"),
        ProviderKind::HermesCli => ("hermes", "Hermes"),
        ProviderKind::OpencodeCli => ("opencode", "OpenCode"),
        _ => return None,
    })
}

/// Every cohort in the configuration.
#[derive(Debug, Clone, Default)]
pub struct Army {
    pub cohorts: Vec<Cohort>,
    by_provider: HashMap<String, usize>,
}

impl Army {
    /// Build an `Army` purely from configuration metadata (names and colors) without probing `$PATH`.
    pub fn from_config_only(config: &LegatusConfig) -> Self {
        Self::muster(config, &[])
    }

    pub fn muster(config: &LegatusConfig, statuses: &[ProviderStatus]) -> Self {
        let ready: HashMap<&str, bool> = statuses
            .iter()
            .map(|s| (s.name.as_str(), s.enabled && s.ready))
            .collect();
        let mut army = Self::default();

        // Shortest name first, so `claude-cli` is there before `claude-cli-opus` joins it.
        let mut entries: Vec<_> = config.providers.iter().filter(|(_, p)| p.enabled).collect();
        entries.sort_by_key(|(name, _)| (name.len(), name.as_str()));
        for (name, entry) in entries {
            let base = army.cohorts.iter().position(|c| {
                c.kind == entry.kind && name.strip_prefix(&c.provider).is_some_and(|rest| rest.starts_with('-'))
            });
            if let Some(i) = base {
                if ready.get(name.as_str()).copied().unwrap_or(false) {
                    army.cohorts[i].senior.get_or_insert_with(|| name.clone());
                }
                army.by_provider.insert(name.clone(), i);
                continue;
            }
            // In a drill the simulated cohorts carry the names of the real ones.
            let kind = match entry.kind {
                ProviderKind::Drill => stands_in_for(name).unwrap_or(entry.kind),
                kind => kind,
            };
            let taken = |id: &str| army.cohorts.iter().any(|c| c.id == id);
            let (id, label) = match known(kind) {
                Some((id, label)) if !taken(id) => (id.to_string(), label.to_string()),
                _ => (name.clone(), name.clone()),
            };
            army.by_provider.insert(name.clone(), army.cohorts.len());
            army.cohorts.push(Cohort {
                id,
                name: label,
                provider: name.clone(),
                senior: None,
                kind: entry.kind,
                ready: ready.get(name.as_str()).copied().unwrap_or(false),
                binary: entry.binary.clone().or_else(|| entry.kind.default_binary().map(String::from)),
                model: entry.model.clone(),
            });
        }

        // The simulator is for tests and drills. It is only listed when there is nothing else.
        if army.cohorts.iter().any(|c| c.kind != ProviderKind::Mock) {
            army.cohorts.retain(|c| c.kind != ProviderKind::Mock);
        }
        let rank = |c: &Cohort| {
            const ORDER: [&str; 7] = ["claude", "codex", "grok", "antigravity", "muse", "hermes", "opencode"];
            ORDER.iter().position(|id| *id == c.id).unwrap_or(ORDER.len())
        };
        army.cohorts.sort_by_key(|c| (rank(c), !c.is_agent(), c.id.clone()));
        army.by_provider.clear();
        for (i, cohort) in army.cohorts.iter().enumerate() {
            army.by_provider.insert(cohort.provider.clone(), i);
        }
        for (name, entry) in &config.providers {
            let base = army.cohorts.iter().position(|c| {
                c.kind == entry.kind
                    && (name == &c.provider
                        || name.strip_prefix(&c.provider).is_some_and(|rest| rest.starts_with('-')))
            });
            if let Some(i) = base {
                army.by_provider.entry(name.clone()).or_insert(i);
            }
        }
        army
    }

    /// The cohort behind an entry in the configuration.
    pub fn of(&self, provider: &str) -> Option<&Cohort> {
        self.by_provider.get(provider).map(|i| &self.cohorts[*i])
    }

    pub fn name_of<'a>(&'a self, provider: &'a str) -> &'a str {
        self.of(provider).map_or(provider, |c| &c.name)
    }

    pub fn find(&self, id: &str) -> Option<&Cohort> {
        let id = id.trim().trim_start_matches('@').to_lowercase();
        self.cohorts
            .iter()
            .find(|c| c.id == id || c.provider == id || c.name.to_lowercase() == id)
    }

    /// The cohorts an order goes to: the ones named, or else every agent CLI that is ready.
    pub fn chosen(&self, ids: &[String]) -> Vec<&Cohort> {
        // Selection order decides who leads, including the first @mention on a board.
        let mut named: Vec<&Cohort> = Vec::new();
        for id in ids {
            if !named.iter().any(|c| c.id == *id)
                && let Some(cohort) = self.cohorts.iter().find(|c| c.ready && c.id == *id)
            {
                named.push(cohort);
            }
        }
        if !named.is_empty() {
            return named;
        }
        self.cohorts.iter().filter(|c| c.ready && c.is_agent()).collect()
    }
}

fn stands_in_for(provider: &str) -> Option<ProviderKind> {
    Some(match provider {
        "grok-cli" => ProviderKind::GrokCli,
        "claude-cli" | "claude-cli-opus" => ProviderKind::ClaudeCli,
        "codex-cli" | "codex-cli-high" => ProviderKind::CodexCli,
        "agy-cli" => ProviderKind::AgyCli,
        "muse-cli" | "muse-cli-echo" => ProviderKind::MuseCli,
        "hermes-cli" => ProviderKind::HermesCli,
        "opencode-cli" => ProviderKind::OpencodeCli,
        "mock" => ProviderKind::Mock,
        _ => return None,
    })
}

/// How orders are carried out until you say otherwise.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Standing {
    pub formation: Formation,
    /// Cohort ids. Empty means every agent CLI that is ready.
    pub cohorts: Vec<String>,
    /// A second agent checks each piece of work, and sends it back if it falls short.
    pub tribune: bool,
    /// Each agent works in a git worktree of its own.
    pub worktrees: bool,
}

impl Standing {
    /// The cohorts that do the work. With worktrees on, one that has none stays out of it,
    /// unless there is nobody else. Then the order fails, and says why.
    fn workers<'a>(&self, army: &'a Army) -> Vec<&'a Cohort> {
        let mut workers = army.chosen(&self.cohorts);
        if workers.iter().any(|c| c.kind.works_apart()) {
            workers.retain(|c| !self.worktrees || c.kind.works_apart());
        }
        workers
    }

    /// Whether somebody is left to do the work when each agent needs a worktree of its own.
    pub fn can_be_carried_out(&self, army: &Army) -> bool {
        !self.worktrees || self.workers(army).iter().any(|c| c.kind.works_apart())
    }

    /// Who was chosen, but cannot work in a worktree.
    pub fn held_back(&self, army: &Army) -> Option<String> {
        let mut chosen = army.chosen(&self.cohorts);
        chosen.retain(|c| self.worktrees && !c.kind.works_apart());
        let names: Vec<&str> = chosen.iter().map(|c| c.name.as_str()).collect();
        let rest = if self.can_be_carried_out(army) { "The others do the work" } else { "Choose somebody else, or turn worktrees off" };
        (!names.is_empty()).then(|| format!("{} cannot work in a worktree. {rest}.", names.join(" and ")))
    }

    /// The request that sends an order to a legion, wedge or circle.
    pub fn mission(&self, army: &Army, order: &str, folder: Option<String>) -> CreateMissionRequest {
        let chosen = army.chosen(&self.cohorts);
        let workers: Vec<&str> = self.workers(army).iter().map(|c| c.provider.as_str()).collect();
        let seniors: Vec<&str> = chosen.iter().map(|c| c.senior()).collect();
        // Whoever planned the work is the last one asked to judge it.
        let mut judges = seniors.clone();
        judges.rotate_left(1.min(seniors.len().saturating_sub(1)));
        let route = |names: &[&str], join: &str| (!names.is_empty()).then(|| names.join(join));

        CreateMissionRequest {
            objective: order.trim().to_string(),
            topology: match self.formation {
                Formation::Wedge => Topology::Swarm,
                Formation::Circle => Topology::Council,
                Formation::Legion | Formation::Open => Topology::Legion,
            },
            title: None,
            working_dir: folder,
            commander_route: route(&seniors, ">"),
            worker_route: route(&workers, ","),
            critic_route: self.tribune.then(|| route(&judges, ">")).flatten(),
            max_concurrency: None,
            swarm_size: Some(workers.len().clamp(3, 8)),
            council_rounds: None,
            enable_critic: self.tribune,
            max_revisions: None,
            task_timeout_secs: None,
            use_worktree: self.worktrees.then_some(true),
            allow_dynamic_spawning: false,
            max_dynamic_tasks: None,
            agents: Vec::new(),
            tasks: Vec::new(),
            initial_blackboard: HashMap::new(),
            metadata: HashMap::new(),
        }
    }

    /// The request that calls the chosen cohorts together in open order. Each one is an
    /// agent that goes by the name of its cohort.
    pub fn board(&self, army: &Army, order: &str, folder: Option<String>) -> CreateBoardRequest {
        let agents: Vec<EnlistAgentRequest> = self
            .workers(army)
            .into_iter()
            .map(|c| EnlistAgentRequest {
                handle: c.id.clone(),
                role: "generalist".into(),
                department: None,
                route: c.provider.clone(),
                model_override: None,
                system_prompt: None,
                working_dir: None,
                use_worktree: self.worktrees.then_some(true),
                initial_brief: None,
            })
            .collect();
        let handles: Vec<&str> = agents.iter().map(|a| a.handle.as_str()).collect();
        let message = address(order, &handles);
        CreateBoardRequest {
            name: crate::orchestrator::derive_title(order),
            department: "legion".into(),
            goal: String::new(),
            working_dir: folder,
            max_concurrency: None,
            max_messages: None,
            max_hops: None,
            agents,
            initial_message: Some(message),
        }
    }
}

/// Make sure somebody is named. Without a name an order goes to the first agent.
pub fn address(order: &str, handles: &[&str]) -> String {
    let order = order.trim();
    let named = crate::board::extract_mentions(order, "human");
    let known = |m: &String| m == "all" || handles.contains(&m.as_str());
    match handles.first() {
        Some(lead) if !named.iter().any(known) => format!("@{lead} {order}"),
        _ => order.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn army(ready: &[&str]) -> Army {
        let config = LegatusConfig::default();
        let statuses: Vec<ProviderStatus> = config
            .providers
            .iter()
            .map(|(name, p)| ProviderStatus {
                name: name.clone(),
                kind: p.kind,
                enabled: p.enabled,
                ready: ready.iter().any(|r| name.starts_with(r)),
                default_model: None,
                max_concurrency: 1,
                is_cli_agent: true,
                detail: String::new(),
            })
            .collect();
        Army::muster(&config, &statuses)
    }

    #[test]
    fn one_cohort_per_cli_however_many_settings_it_has() {
        let army = army(&["claude", "codex"]);
        let ids: Vec<&str> = army.cohorts.iter().take(7).map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["claude", "codex", "grok", "antigravity", "muse", "hermes", "opencode"]);
        assert_eq!(army.name_of("claude-cli-opus"), "Claude Code");
        assert_eq!(army.name_of("codex-cli-high"), "Codex");
        assert_eq!(army.name_of("something-else"), "something-else");
        assert!(army.cohorts.iter().all(|c| c.kind != ProviderKind::Mock));
    }

    #[test]
    fn an_order_goes_to_the_chosen_cohorts_only() {
        let army = army(&["claude", "codex", "grok"]);
        let mut standing = Standing { tribune: true, ..Default::default() };
        let all = standing.mission(&army, "Fix the build", None);
        assert_eq!(all.worker_route.as_deref(), Some("claude-cli,codex-cli,grok-cli"));
        assert_eq!(all.commander_route.as_deref(), Some("claude-cli-opus>codex-cli-high>grok-cli"));
        assert_eq!(all.critic_route.as_deref(), Some("codex-cli-high>grok-cli>claude-cli-opus"));

        standing.cohorts = vec!["codex".into(), "claude".into(), "codex".into()];
        let chosen = standing.mission(&army, "Fix the build", None);
        assert_eq!(chosen.commander_route.as_deref(), Some("codex-cli-high>claude-cli-opus"));
        assert_eq!(chosen.critic_route.as_deref(), Some("claude-cli-opus>codex-cli-high"));
        let board = standing.board(&army, "Fix the build", None);
        assert_eq!(board.initial_message.as_deref(), Some("@codex Fix the build"));
        assert_eq!(board.agents.len(), 2);

        standing.cohorts = vec!["codex".into()];
        let one = standing.mission(&army, "Fix the build", None);
        assert_eq!(one.worker_route.as_deref(), Some("codex-cli"));
        assert_eq!(one.critic_route.as_deref(), Some("codex-cli-high"));

        // A cohort that is no longer installed does not leave the order without anyone.
        standing.cohorts = vec!["muse".into()];
        assert!(standing.mission(&army, "Fix the build", None).worker_route.is_some());
    }

    #[test]
    fn nobody_works_in_your_folder_when_you_asked_for_worktrees() {
        let army = army(&["claude", "agy"]);
        let mut standing = Standing { worktrees: true, tribune: true, ..Default::default() };
        let order = standing.mission(&army, "Fix the build", None);
        assert_eq!(order.worker_route.as_deref(), Some("claude-cli"));
        assert_eq!(order.commander_route.as_deref(), Some("claude-cli-opus>agy-cli"), "it can still plan");
        assert_eq!(standing.board(&army, "Fix the build", None).agents.len(), 1);
        let said = standing.held_back(&army).unwrap();
        assert_eq!(said, "Antigravity cannot work in a worktree. The others do the work.");

        standing.cohorts = vec!["antigravity".into()];
        assert!(!standing.can_be_carried_out(&army));
        assert_eq!(standing.held_back(&army).unwrap(), "Antigravity cannot work in a worktree. Choose somebody else, or turn worktrees off.");

        standing.worktrees = false;
        assert!(standing.can_be_carried_out(&army) && standing.held_back(&army).is_none());
    }

    #[test]
    fn an_open_order_always_names_someone() {
        assert_eq!(address("fix it", &["claude", "codex"]), "@claude fix it");
        assert_eq!(address("@codex fix it", &["claude", "codex"]), "@codex fix it");
        assert_eq!(address("@all report", &["claude"]), "@all report");
        assert_eq!(address("mail bob@codex.com", &["claude"]), "@claude mail bob@codex.com");
    }

    #[test]
    fn take_over_uses_default_binary_and_rejects_flag_session() {
        let mut cohort = Cohort {
            id: "claude".into(),
            name: "Claude Code".into(),
            kind: ProviderKind::ClaudeCli,
            provider: "claude-cli".into(),
            senior: Some("claude-cli-opus".into()),
            binary: None,
            ready: true,
            model: None,
        };
        let (bin, args) = cohort.take_over("sess_123").expect("default binary fallback");
        assert_eq!(bin, "claude");
        assert_eq!(args, vec!["--resume", "sess_123"]);
        assert!(cohort.take_over("--evil-flag").is_none());
        cohort.binary = Some("my-claude".into());
        assert_eq!(cohort.take_over("sess_123").unwrap().0, "my-claude");
    }
}
