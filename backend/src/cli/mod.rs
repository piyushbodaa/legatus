//! The command line. Without a command, Legatus opens its interface.

mod board;
mod follow;
mod print;

use crate::army::{Army, Formation, Standing};
use crate::config::{LegatusConfig, project_of};
use crate::models::{CreateMissionRequest, MissionStatus, SwarmEvent, SwarmEventKind, Topology};
use crate::orchestrator::{OrchestratorEngine, worktree};
use crate::providers::ProviderRegistry;
use crate::router::{ModelRouter, ProviderRuntimeStatus};
use crate::router::circuit_breaker::{CircuitSnapshot, CircuitState};
use crate::store::{CampaignSummary, Store, campaign_of};
use crate::tui::{self, Start};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

pub use board::BoardCommand;

#[derive(Debug, Parser)]
#[command(
    name = "legatus",
    version,
    about = "Command an army of AI agents: Claude Code, Codex, Grok Build, Antigravity, Muse Code and more.",
    after_help = "Without a command, Legatus opens its interface.\nTo look around with simulated agents, try `legatus drill`."
)]
pub struct Cli {
    /// Open the interface with this order written down. It goes out when you press Enter
    #[arg(value_parser = whole_order)]
    pub order: Option<String>,

    /// Carry out orders in this folder instead of the current one
    #[arg(short = 'C', long, global = true, value_name = "FOLDER")]
    pub dir: Option<PathBuf>,

    /// Settings to use [default: the project's legatus.toml, then ~/.config/legatus/legatus.toml]
    #[arg(short, long, global = true, env = "LEGATUS_CONFIG", value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Where campaigns are recorded
    #[arg(long, global = true, env = "LEGATUS_DB_PATH", value_name = "FILE")]
    pub db: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// A single word is far more likely to be a mistyped command than an order.
fn whole_order(text: &str) -> Result<String, String> {
    if text.trim().contains(char::is_whitespace) {
        return Ok(text.trim().to_string());
    }
    let near = <Cli as clap::CommandFactory>::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(|c| (distance(text.trim(), c.get_name()), c.get_name().to_string()))
        .min();
    Err(match near.filter(|(far, name)| *far <= 2 && *far < name.len() / 2 + 1) {
        Some((_, name)) => format!("there is no such command. Did you mean `legatus {name}`?"),
        None => "there is no such command. An order has more than one word, and goes in quotes".into(),
    })
}

/// How many letters have to be added, left out, changed or swapped to get from one word to
/// the other.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.to_lowercase().chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let changed = d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
                changed.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1)
            };
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Give an order and follow it here, without the full screen
    Order {
        /// What to do, in quotes
        order: String,
        /// How the agents work together
        #[arg(short, long, value_enum, default_value_t)]
        formation: Formation,
        /// Go on from an earlier campaign: its id, or `last` for the latest of this project
        #[arg(long, value_name = "CAMPAIGN")]
        after: Option<String>,
        /// How many agents a wedge has [default: one for each cohort, but at least 3]
        #[arg(long, value_name = "N")]
        size: Option<usize>,
        /// How many rounds a circle debates [default: 2]
        #[arg(long, value_name = "N")]
        rounds: Option<usize>,
        #[command(flatten)]
        how: How,
    },
    /// Carry out a plan that is written in a file
    #[command(alias = "dag")]
    March {
        /// JSON: a list of tasks, or a whole request with `objective` and `tasks`
        file: PathBuf,
        #[command(flatten)]
        how: How,
        #[arg(long, hide = true)]
        commander: Option<String>,
        #[arg(short = 'j', long, hide = true)]
        concurrency: Option<usize>,
    },
    /// Open the interface at a campaign
    Open {
        /// The beginning of its id is enough
        #[arg(default_value = "last")]
        campaign: String,
    },
    /// List campaigns, the latest first
    Campaigns {
        /// How many
        #[arg(short, long, default_value_t = 20, value_name = "N")]
        limit: usize,
        /// Print them as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the report of a campaign
    Report {
        /// The beginning of its id is enough
        #[arg(default_value = "last")]
        campaign: String,
        /// Everything that happened, not only the report
        #[arg(short, long)]
        full: bool,
    },
    /// Stop a campaign that is running
    #[command(alias = "cancel")]
    Recall {
        /// Not needed when only one is running
        campaign: Option<String>,
    },
    /// Show which agent CLIs are ready
    #[command(alias = "doctor")]
    Muster {
        /// Print everything about them, as JSON
        #[arg(long)]
        json: bool,
    },
    /// Try everything with simulated agents. Nothing is read or changed
    Drill {
        /// What to try [default: an example]
        order: Option<String>,
    },
    /// Script campaigns in open order, where agents stay and talk to each other
    Board {
        #[command(subcommand)]
        action: BoardCommand,
    },
    /// Write a settings file to start from
    #[command(alias = "init-config")]
    Init {
        /// Where to write it
        #[arg(short, long, default_value = "legatus.toml", value_name = "FILE")]
        output: PathBuf,
        /// Replace the file if there is one
        #[arg(long)]
        force: bool,
    },

    // Names from before 0.2. They keep working.
    #[command(hide = true, alias = "tui")]
    Ui {
        #[arg(short, long)]
        board: Option<String>,
        #[arg(long)]
        demo: bool,
    },
    #[command(hide = true)]
    Run {
        objective: String,
        #[command(flatten)]
        with: Routes,
        #[arg(long)]
        critic_route: Option<String>,
        #[arg(long)]
        dynamic_spawn: bool,
    },
    #[command(hide = true)]
    Swarm {
        objective: String,
        #[arg(short = 'n', long, default_value_t = 4)]
        size: usize,
        #[command(flatten)]
        with: Routes,
    },
    #[command(hide = true)]
    Council {
        objective: String,
        #[arg(short = 'r', long, default_value_t = 2)]
        rounds: usize,
        #[command(flatten)]
        with: Routes,
    },
    #[command(hide = true)]
    Missions {
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    #[command(hide = true)]
    Inspect {
        mission_id: String,
        #[arg(long)]
        json: bool,
    },
}

/// The terms an order is carried out on.
#[derive(Debug, Args)]
pub struct How {
    /// Which cohorts take part, such as `claude,codex` [default: every agent CLI that is ready]
    #[arg(short, long, value_name = "COHORTS", value_delimiter = ',')]
    pub with: Vec<String>,
    /// Have a second agent check each piece of work, and send it back if it falls short
    #[arg(short, long, alias = "critic")]
    pub tribune: bool,
    /// Give each agent a git worktree of its own
    #[arg(long, alias = "worktree")]
    pub worktrees: bool,
    /// Stop an agent that gives no sign of life for this long [default: 30]
    #[arg(long, value_name = "MINUTES", value_parser = clap::value_parser!(u64).range(1..=10_080))]
    pub timeout: Option<u64>,
    /// Print nothing but the whole result, as JSON
    #[arg(long)]
    pub json: bool,
}

/// Routes and providers by the names they have in the settings.
#[derive(Debug, Args)]
pub struct Routes {
    #[arg(long)]
    pub commander: Option<String>,
    #[arg(long)]
    pub worker: Option<String>,
    #[arg(long)]
    pub critic: bool,
    #[arg(short = 'j', long)]
    pub concurrency: Option<usize>,
    #[arg(long)]
    pub worktree: bool,
    #[arg(long)]
    pub json: bool,
}

impl Routes {
    fn request(self, objective: String, topology: Topology, dir: Option<String>) -> CreateMissionRequest {
        CreateMissionRequest {
            objective,
            title: None,
            topology,
            working_dir: dir,
            commander_route: self.commander,
            worker_route: self.worker,
            critic_route: None,
            max_concurrency: self.concurrency,
            swarm_size: None,
            council_rounds: None,
            enable_critic: self.critic,
            max_revisions: None,
            task_timeout_secs: None,
            use_worktree: self.worktree.then_some(true),
            allow_dynamic_spawning: false,
            max_dynamic_tasks: None,
            agents: Vec::new(),
            tasks: Vec::new(),
            initial_blackboard: HashMap::new(),
            metadata: HashMap::new(),
        }
    }
}

impl Cli {
    /// Whether the whole screen belongs to Legatus, so that nothing else may write on it.
    pub fn is_interface(&self) -> bool {
        matches!(
            &self.command,
            None | Some(Command::Open { .. } | Command::Drill { .. } | Command::Ui { .. })
                | Some(Command::Board { action: BoardCommand::Watch { .. } })
        )
    }
}

/// What went wrong, without the words that only help whoever wrote the program.
pub fn why(error: &anyhow::Error) -> String {
    crate::tui::readable_error(&format!("{error:#}"))
}

/// Fast synchronous CLI entry point. Runs pure read/control commands directly without
/// spinning up a Tokio runtime or provider engine, building a runtime lazily only for
/// interactive TUI and active agent-execution commands.
pub fn run_cli_sync(cli: Cli) -> Result<ExitCode> {
    if let Some(Command::Init { output, force }) = &cli.command {
        return init(&cli.dir.clone().unwrap_or_default().join(output), *force);
    }
    let is_sync_cmd = match &cli.command {
        Some(
            Command::Campaigns { .. }
            | Command::Report { .. }
            | Command::Recall { .. }
            | Command::Muster { .. }
            | Command::Missions { .. }
            | Command::Inspect { .. },
        ) => true,
        Some(Command::Board { action }) => board::is_sync(action),
        _ => false,
    };
    if is_sync_cmd {
        return run_sync_command(cli);
    }
    let rt = if cli.is_interface() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("failed starting async runtime")?
    } else {
        // Non-TUI orchestration commands are I/O-bound (CLI subprocesses + SQLite); a
        // single-threaded reactor starts in ~40µs and avoids cross-thread SQLite mutex contention.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed starting async runtime")?
    };
    rt.block_on(run_cli(cli))
}

fn load_config_and_folder(cli: &Cli, drill: bool) -> Result<(LegatusConfig, PathBuf)> {
    let folder = match &cli.dir {
        Some(dir) => dir
            .canonicalize()
            .with_context(|| format!("there is no folder {}", dir.display()))?,
        None => std::env::current_dir().context("the current folder is gone")?,
    };
    let mut config =
        if drill { LegatusConfig::drill() } else { LegatusConfig::load(cli.config.as_deref(), &folder)? };
    if let Some(db) = cli.db.clone().filter(|_| !drill) {
        config.storage.database_path = db;
    }
    Ok((config, folder))
}

fn run_sync_command(cli: Cli) -> Result<ExitCode> {
    let (config, folder) = load_config_and_folder(&cli, false)?;
    let store = Store::open(&config.storage.database_path)
        .with_context(|| "Legatus could not open its records")?;
    let named_folder = cli.dir.is_some().then(|| folder.display().to_string());
    let Some(command) = cli.command else {
        unreachable!("handled before sync dispatch");
    };
    match command {
        Command::Campaigns { limit, json } => {
            let campaigns = store.list_campaigns(limit)?;
            if json {
                return print::json(&campaigns);
            }
            print::campaigns(&campaigns, &folder);
            Ok(ExitCode::SUCCESS)
        }
        Command::Report { campaign, full } => {
            let (id, is_board) = find_on(&store, &campaign, &folder)?;
            let army = Arc::new(Army::from_config_only(&config));
            follow::report_sync(&store, army, &id, is_board, full)
        }
        Command::Recall { campaign } => recall_on(&store, &config, campaign.as_deref(), &folder),
        Command::Muster { json: true } => {
            let registry = ProviderRegistry::from_config(&config);
            let statuses = registry.statuses();
            let router_routes = ModelRouter::route_summaries_from_config(&config, &statuses);
            let statuses_seen = statuses.clone();
            let runtime_statuses: Vec<ProviderRuntimeStatus> = statuses
                .into_iter()
                .map(|status| ProviderRuntimeStatus {
                    status,
                    in_flight: 0,
                    circuit: CircuitSnapshot {
                        state: CircuitState::Closed,
                        consecutive_failures: 0,
                        total_successes: 0,
                        total_failures: 0,
                    },
                })
                .collect();
            let signed_in = print::sign_ins_sync(&Army::muster(&config, &statuses_seen))?;
            print::json(&serde_json::json!({
                "signed_in": signed_in,
                "database": config.storage.database_path,
                "providers": runtime_statuses,
                "routes": router_routes,
                "stats": store.get_system_stats()?,
            }))
        }
        Command::Muster { json: false } => {
            let registry = ProviderRegistry::from_config(&config);
            let statuses = registry.statuses();
            let army = Army::muster(&config, &statuses);
            print::muster_sync(&store, &config, &army, &statuses, cli.config.as_deref(), &folder)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Board { action } => board::run_sync(&store, &config, action, named_folder, &folder),
        Command::Missions { limit, json: true } => print::json(&store.list_missions(limit, 0)?),
        Command::Missions { limit, json: false } => {
            print::campaigns(&store.list_campaigns(limit)?, &folder);
            Ok(ExitCode::SUCCESS)
        }
        Command::Inspect { mission_id, json } => {
            if json {
                let id = store.resolve_mission(&mission_id)?;
                return print::json(&store.get_mission_detail(&id)?);
            }
            let (_, campaign) = store.resolve_mission_and_campaign(&mission_id)?;
            let army = Arc::new(Army::from_config_only(&config));
            follow::report_sync(&store, army, &campaign, false, true)
        }
        _ => unreachable!("non-sync command dispatched to sync path"),
    }
}

pub async fn run_cli(cli: Cli) -> Result<ExitCode> {
    if let Some(Command::Init { output, force }) = &cli.command {
        return init(&cli.dir.clone().unwrap_or_default().join(output), *force);
    }
    let drill = matches!(&cli.command, Some(Command::Drill { .. } | Command::Ui { demo: true, .. }));
    let (config, folder) = load_config_and_folder(&cli, drill)?;
    let engine = OrchestratorEngine::new(config)
        .with_context(|| "Legatus could not open its records")?;

    // Agents run in sessions of their own, so Ctrl+C has to be passed on to them. The
    // interface listens for itself.
    let command = Session { engine: engine.clone(), folder, given: cli.dir.is_some() };
    if cli.is_interface() {
        return command.interface(cli, drill).await;
    }
    tokio::select! {
        code = command.run(cli) => {
            engine.shutdown().await;
            code
        }
        () = told_to_stop() => {
            print::clear_status();
            if engine.running_missions() + engine.boards.working_agents() > 0 {
                eprintln!("Recalling the agents…");
            }
            engine.shutdown().await;
            // Whatever is still waiting for input or printing must not keep us here.
            std::process::exit(130)
        }
    }
}

async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut end), Ok(mut hangup)) = (signal(SignalKind::terminate()), signal(SignalKind::hangup())) else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = end.recv() => {}
            _ = hangup.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

fn init(output: &Path, force: bool) -> Result<ExitCode> {
    if let Some(folder) = output.parent()
        && !folder.as_os_str().is_empty()
    {
        std::fs::create_dir_all(folder).with_context(|| format!("cannot create {}", folder.display()))?;
    }
    let contents = include_str!("../../legatus.example.toml");
    if force {
        std::fs::write(output, contents)
            .with_context(|| format!("cannot write {}", output.display()))?;
    } else {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    anyhow!("{} is there already. Use --force to replace it", output.display())
                } else {
                    anyhow!("cannot write {}: {e}", output.display())
                }
            })?;
        file.write_all(contents.as_bytes())
            .with_context(|| format!("cannot write {}", output.display()))?;
    }
    print::line(format!("Wrote {}. Everything in it is optional.", output.display()));
    Ok(ExitCode::SUCCESS)
}

struct Session {
    engine: OrchestratorEngine,
    folder: PathBuf,
    /// The folder was named, and is not only where Legatus happens to be.
    given: bool,
}

impl Session {
    fn army(&self) -> Arc<Army> {
        let statuses: Vec<_> = self.engine.router.provider_statuses().into_iter().map(|s| s.status).collect();
        Arc::new(Army::muster(&self.engine.config, &statuses))
    }

    fn folder(&self) -> String {
        self.folder.display().to_string()
    }

    /// The folder as the names from before 0.2 take it: only if there is one.
    fn named_folder(&self) -> Option<String> {
        self.given.then(|| self.folder())
    }

    async fn interface(self, cli: Cli, drill: bool) -> Result<ExitCode> {
        let mut order = cli.order;
        let open = match cli.command {
            Some(Command::Open { campaign }) => Some(self.find(&campaign)?),
            Some(Command::Ui { board: Some(board), .. } | Command::Board { action: BoardCommand::Watch { board_id: board } }) => {
                Some((board::find_board(&self.engine.store, &board, &self.folder)?, true))
            }
            Some(Command::Drill { order: given }) => {
                order = given;
                None
            }
            _ => None,
        };
        tui::run(self.engine, Start { folder: self.folder, open, order, drill }).await?;
        Ok(ExitCode::SUCCESS)
    }

    async fn run(self, cli: Cli) -> Result<ExitCode> {
        let Some(command) = cli.command else { unreachable!("without a command the interface opens") };
        match command {
            Command::Order { order, formation, after, size, rounds, how } => {
                let army = self.army();
                let (json, timeout) = (how.json, how.timeout);
                let standing = terms(&army, formation, how, true)?;
                if formation == Formation::Open {
                    if timeout.is_some() {
                        bail!("open order takes its limit from the settings: `default_task_timeout_secs`");
                    }
                    if after.is_some() {
                        bail!("a campaign in open order goes on with `legatus board post`");
                    }
                    let request = standing.board(&army, &order, Some(self.folder()));
                    return follow::board(&self.engine, army, json, None, |boards| {
                        Ok(boards.create_board(request)?.board.id)
                    })
                    .await;
                }
                let mut request = standing.mission(&army, &order, Some(self.folder()));
                request.swarm_size = size.or(request.swarm_size);
                request.council_rounds = rounds;
                request.task_timeout_secs = timeout.map(|m| m * 60);
                if let Some(earlier) = after {
                    let (id, is_board) = self.find(&earlier)?;
                    if is_board {
                        bail!("that campaign is in open order. It goes on with `legatus board post`");
                    }
                    let latest = self.engine.store.latest_campaign_mission_id(&id)?;
                    request.working_dir = self.named_folder();
                    request = self.engine.follow_up(&latest, request)?;
                    let place = request.working_dir.as_deref().map(Path::new);
                    if let Some(place) = place.filter(|p| !json && project_of(p) != project_of(&self.folder)) {
                        eprintln!("This goes on where that campaign was, in {}. `-C .` keeps it here.", place.display());
                    }
                }
                follow::mission(&self.engine, army, request, json).await
            }
            Command::March { file, how, commander, concurrency } => {
                let army = self.army();
                let json = how.json;
                let has_with = !how.with.is_empty();
                let (tribune, worktrees, timeout) = (how.tribune, how.worktrees, how.timeout);
                let mut standing = terms(&army, Formation::Legion, how, has_with)?;
                let mut request = tui::feed::march_request(&army, &standing, &file, None)?;
                // When `--with` is given on an object-format plan file, apply the chosen cohort routes.
                if has_with {
                    standing.tribune |= request.enable_critic;
                    let chosen = standing.mission(&army, &request.objective, None);
                    request.worker_route = chosen.worker_route.or(request.worker_route);
                    request.commander_route = chosen.commander_route.or(request.commander_route);
                    request.critic_route = chosen.critic_route.or(request.critic_route);
                }
                request.working_dir = self.named_folder().or(request.working_dir).or_else(|| Some(self.folder()));
                request.commander_route = commander.or(request.commander_route);
                request.max_concurrency = concurrency.or(request.max_concurrency);
                request.enable_critic |= tribune;
                request.task_timeout_secs = timeout.map(|m| m * 60).or(request.task_timeout_secs);
                request.use_worktree = worktrees.then_some(true).or(request.use_worktree);
                follow::mission(&self.engine, army, request, json).await
            }
            Command::Campaigns { limit, json } => {
                let campaigns = self.engine.store.list_campaigns(limit)?;
                if json {
                    return print::json(&campaigns);
                }
                print::campaigns(&campaigns, &self.folder);
                Ok(ExitCode::SUCCESS)
            }
            Command::Report { campaign, full } => {
                let (id, is_board) = self.find(&campaign)?;
                follow::report(&self.engine, self.army(), &id, is_board, full).await
            }
            Command::Recall { campaign } => self.recall(campaign.as_deref()),
            Command::Muster { json: true } => {
                let provider_statuses = self.engine.router.provider_statuses();
                let raw_statuses: Vec<_> =
                    provider_statuses.iter().map(|s| s.status.clone()).collect();
                print::json(&serde_json::json!({
                    "signed_in": print::sign_ins(&self.army()).await,
                    "database": self.engine.config.storage.database_path,
                    "providers": provider_statuses,
                    "routes": self.engine.router.route_summaries_from_statuses(&raw_statuses),
                    "stats": self.engine.store.get_system_stats()?,
                }))
            }
            Command::Muster { json: false } => {
                print::muster(&self.engine, &self.army(), cli.config.as_deref(), &self.folder).await?;
                Ok(ExitCode::SUCCESS)
            }
            Command::Board { action } => {
                let army = self.army();
                board::run(&self.engine, army, action, self.named_folder(), &self.folder).await
            }

            Command::Run { objective, with, critic_route, dynamic_spawn } => {
                let json = with.json;
                let mut request = with.request(objective, Topology::Legion, Some(self.folder()));
                request.critic_route = critic_route;
                request.allow_dynamic_spawning = dynamic_spawn;
                follow::mission(&self.engine, self.army(), request, json).await
            }
            Command::Swarm { objective, size, with } => {
                let json = with.json;
                let mut request = with.request(objective, Topology::Swarm, Some(self.folder()));
                let most = self.engine.config.orchestrator.max_global_concurrency;
                request.max_concurrency = request.max_concurrency.or(Some(size.min(most)));
                request.swarm_size = Some(size);
                follow::mission(&self.engine, self.army(), request, json).await
            }
            Command::Council { objective, rounds, with } => {
                let json = with.json;
                let mut request = with.request(objective, Topology::Council, Some(self.folder()));
                request.max_concurrency = request.max_concurrency.or(Some(6));
                request.council_rounds = Some(rounds);
                follow::mission(&self.engine, self.army(), request, json).await
            }
            Command::Missions { limit, json: true } => print::json(&self.engine.store.list_missions(limit, 0)?),
            Command::Missions { limit, json: false } => {
                print::campaigns(&self.engine.store.list_campaigns(limit)?, &self.folder);
                Ok(ExitCode::SUCCESS)
            }
            Command::Inspect { mission_id, json } => {
                let id = self.engine.store.resolve_mission(&mission_id)?;
                if json {
                    return print::json(&self.engine.store.get_mission_detail(&id)?);
                }
                let campaign = campaign_of(&self.engine.store.get_mission(&id)?).to_string();
                follow::report(&self.engine, self.army(), &campaign, false, true).await
            }
            Command::Init { .. } | Command::Open { .. } | Command::Drill { .. } | Command::Ui { .. } => {
                unreachable!("handled before the engine is asked")
            }
        }
    }

    /// Find a campaign by the beginning of its id, or the latest one of this project.
    fn find(&self, id: &str) -> Result<(String, bool)> {
        find_on(&self.engine.store, id, &self.folder)
    }

    fn recall(&self, id: Option<&str>) -> Result<ExitCode> {
        let store = &self.engine.store;
        let running = store.running_campaigns()?;
        let campaign = if let Some(id) = id {
            let (resolved, is_board) = self.find(id)?;
            let Some(active) = running.iter().find(|c| c.id == resolved && c.is_board == is_board) else {
                let title = if is_board {
                    store.get_board(&resolved)?.name
                } else {
                    store.get_mission(&resolved)?.title
                };
                print::line(format!("{title} is not running."));
                return Ok(ExitCode::SUCCESS);
            };
            active
        } else {
            match running.as_slice() {
                [] => {
                    print::line("Nothing is running.");
                    return Ok(ExitCode::SUCCESS);
                }
                [one] => one,
                several => {
                    print::campaigns(several, &self.folder);
                    bail!("more than one campaign is running. Say which one to recall");
                }
            }
        };
        if campaign.is_board {
            self.engine.boards.stop_board(&campaign.id)?;
        } else {
            self.engine.cancel_mission(&campaign.latest)?;
        }
        print::line(format!("Recalled {}.", campaign.title));
        if !campaign.is_board {
            say_what_is_left(store, &self.engine.config, &campaign.latest)?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

/// Find a campaign by the beginning of its id, or the latest one of the project a folder is in.
fn find_on(store: &Store, id: &str, folder: &Path) -> Result<(String, bool)> {
    if id == "last" {
        let all = store.list_campaigns(usize::MAX)?;
        return match latest_here(&all, folder) {
            Some(c) => Ok((c.id.clone(), c.is_board)),
            None if all.is_empty() => bail!("there are no campaigns yet"),
            None => bail!("there are no campaigns in this project yet. `legatus campaigns` lists those from elsewhere"),
        };
    }
    let mission_res = store.resolve_mission_and_campaign(id);
    let board_res = store.resolve_board(id);
    match (mission_res, board_res) {
        (Err(e @ crate::error::LegatusError::Validation(_)), _)
        | (_, Err(e @ crate::error::LegatusError::Validation(_))) => Err(e.into()),
        (Ok(_), Ok(_)) => bail!("more than one campaign starts with '{id}'"),
        (Ok((_, campaign)), Err(_)) => Ok((campaign, false)),
        (Err(_), Ok(board)) => Ok((board, true)),
        (Err(_), Err(_)) => bail!("there is no campaign {id}. `legatus campaigns` lists them"),
    }
}

/// The latest campaign of the project a folder is in, or else one that has no folder.
fn latest_here<'a>(all: &'a [CampaignSummary], folder: &Path) -> Option<&'a CampaignSummary> {
    let project = project_of(folder);
    let ours = |c: &&CampaignSummary| c.working_dir.as_deref().is_some_and(|f| project_of(Path::new(f)) == project);
    all.iter().find(ours).or_else(|| all.iter().find(|c| c.working_dir.is_none()))
}

/// Say where the work is that was done before a campaign was recalled.
fn say_what_is_left(store: &Store, config: &LegatusConfig, mission: &str) -> Result<()> {
    let home = worktree::home(&config.storage.database_path);
    let left = worktree::where_it_is(&home, &store.get_mission(mission)?, &store.list_tasks(mission)?);
    if !left.is_empty() {
        print::line(left);
    }
    Ok(())
}

fn recall_on(store: &Store, config: &LegatusConfig, id: Option<&str>, folder: &Path) -> Result<ExitCode> {
    let running = store.running_campaigns()?;
    let campaign = if let Some(id) = id {
        let (resolved, is_board) = find_on(store, id, folder)?;
        let Some(active) = running
            .iter()
            .find(|c| c.id == resolved && c.is_board == is_board)
        else {
            let title = if is_board {
                store.get_board(&resolved)?.name
            } else {
                store.get_mission(&resolved)?.title
            };
            print::line(format!("{title} is not running."));
            return Ok(ExitCode::SUCCESS);
        };
        active
    } else {
        match running.as_slice() {
            [] => {
                print::line("Nothing is running.");
                return Ok(ExitCode::SUCCESS);
            }
            [one] => one,
            several => {
                print::campaigns(several, folder);
                bail!("more than one campaign is running. Say which one to recall");
            }
        }
    };
    if campaign.is_board {
        let ev = SwarmEvent::new(
            &campaign.id,
            SwarmEventKind::BoardStatusChanged,
            "Board stopped and all running CLI agents terminated",
        );
        store.stop_board_tx(&campaign.id, Some(&ev))?;
    } else {
        store.update_mission_status(
            &campaign.latest,
            MissionStatus::Cancelled,
            None,
            Some("cancelled by operator"),
        )?;
    }
    print::line(format!("Recalled {}.", campaign.title));
    if !campaign.is_board {
        say_what_is_left(store, config, &campaign.latest)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Check the terms of an order before anybody is sent anywhere.
fn terms(army: &Army, formation: Formation, how: How, require_agent: bool) -> Result<Standing> {
    let mut cohorts = Vec::new();
    for name in how.with.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let cohort = army.find(name).ok_or_else(|| {
            let known: Vec<&str> = army.cohorts.iter().map(|c| c.id.as_str()).collect();
            anyhow!("there is no cohort {name}. There are: {}", known.join(", "))
        })?;
        if !cohort.ready {
            bail!("{} is not ready. `legatus muster` shows who is", cohort.name);
        }
        cohorts.push(cohort.id.clone());
    }
    if !how.with.is_empty() && cohorts.is_empty() {
        bail!("--with needs at least one cohort");
    }
    if require_agent && army.chosen(&cohorts).is_empty() {
        bail!("no agent CLI was found. Install one first, such as Claude Code or Codex");
    }
    let standing = Standing {
        formation,
        cohorts,
        tribune: how.tribune,
        worktrees: how.worktrees,
    };
    match standing.held_back(army) {
        Some(why) if !standing.can_be_carried_out(army) => bail!(why),
        Some(note) => eprintln!("{note}"),
        None => {}
    }
    Ok(standing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(line: &str) -> std::result::Result<Cli, clap::Error> {
        // Words in quotes stay together.
        let parts = line.split('"').enumerate();
        let words = parts.flat_map(|(i, part)| match i % 2 {
            1 => vec![part],
            _ => part.split_whitespace().collect(),
        });
        Cli::try_parse_from(words)
    }

    #[test]
    fn the_command_line_holds_together() {
        Cli::command().debug_assert();
    }

    #[test]
    fn an_order_has_more_than_one_word() {
        assert_eq!(parse("legatus \"fix the login\"").unwrap().order.as_deref(), Some("fix the login"));
        assert!(parse("legatus refactor").unwrap_err().to_string().contains("there is no such command. An order"));
        assert!(parse("legatus campaings").unwrap_err().to_string().contains("Did you mean `legatus campaigns`?"));
        assert!(parse("legatus opne").unwrap_err().to_string().contains("Did you mean `legatus open`?"));
        assert!(parse("legatus").unwrap().is_interface());
        assert!(!parse("legatus campaigns").unwrap().is_interface());
    }

    #[test]
    fn an_order_can_be_given_with_its_terms() {
        let cli = parse("legatus order \"fix it\" -f wedge -w claude,codex --tribune --worktrees -C /tmp").unwrap();
        assert_eq!(cli.dir.as_deref(), Some(Path::new("/tmp")));
        let Some(Command::Order { formation, how, .. }) = cli.command else { panic!("not an order") };
        assert_eq!(formation, Formation::Wedge);
        assert_eq!(how.with, ["claude", "codex"]);
        assert!(how.tribune && how.worktrees);
    }

    /// Scripts that were written for earlier versions go on working.
    #[test]
    fn names_from_before_still_work() {
        for line in [
            "legatus ui --board abc",
            "legatus tui --demo",
            "legatus doctor --json",
            "legatus run \"do it\" --commander a --worker b --critic --critic-route c -j 3 -C . --worktree --dynamic-spawn --json",
            "legatus swarm \"do it\" -n 8 --worker a --commander b -j 4 -C . --worktree --critic --json",
            "legatus council \"do it\" -r 3 --worker a --commander b -C . --json",
            "legatus dag plan.json --commander a -j 4 -C . --critic --json",
            "legatus missions -l 5 --json",
            "legatus inspect abc --json",
            "legatus cancel abc",
            "legatus init-config -o other.toml",
            "legatus board create name -d EPD -g goal -a a:codex-cli -m \"@a go\" -C . --worktree -j 2 --max-hops 3 --wait --json",
            "legatus board list -l 5 --json",
            "legatus board inspect abc --json",
            "legatus board enlist abc name -r codex-cli --role tester -C . --worktree -b \"begin here\"",
            "legatus board post abc \"@a go on\" --sender me --wait --json",
            "legatus board graph --board abc --json",
            "legatus board pause abc",
            "legatus board resume abc",
            "legatus board stop abc",
            "legatus board watch abc",
            "legatus --config x.toml --db y.db missions",
        ] {
            if let Err(e) = parse(line) {
                panic!("{line}\n{e}");
            }
        }
    }
}
