use crate::api;
use crate::config::LegatusConfig;
use crate::models::{
    CreateBoardRequest, CreateMissionRequest, EnlistAgentRequest, PostBoardMessageRequest,
    SwarmEventKind, TaskNodeSpec, Topology,
};
use crate::orchestrator::OrchestratorEngine;
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "legatus",
    version,
    about = "LEGATUS — Rust Model & AI Agent Swarm Orchestrator (Claude Code CLI, Codex CLI & Universal LLMs)"
)]
pub struct Cli {
    /// Path to TOML configuration file (defaults to ./legatus.toml if present)
    #[arg(short, long, global = true, env = "LEGATUS_CONFIG")]
    pub config: Option<PathBuf>,

    /// Override SQLite database path
    #[arg(long, global = true, env = "LEGATUS_DB_PATH")]
    pub db: Option<String>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Open the full-screen Terminal Mission Control TUI (default when running `legatus` with no args)
    #[command(alias = "tui")]
    Ui {
        /// Focus a specific board ID on startup
        #[arg(short, long)]
        board: Option<String>,
        /// Auto-launch a 3-department offline Demo Legion to preview the live Braille graph
        #[arg(long)]
        demo: bool,
    },

    /// Start the Axum REST + WebSocket + SSE Mission Control server
    Serve {
        #[arg(long)]
        host: Option<String>,
        #[arg(short, long)]
        port: Option<u16>,
    },

    /// Inspect installed AI CLIs (claude, codex), API keys, providers, and active routes
    Doctor {
        #[arg(long)]
        json: bool,
    },

    /// Launch a Hierarchical Legion mission (Commander plans DAG -> Parallel Cohorts -> Synthesis)
    Run {
        /// Mission objective prompt
        objective: String,
        /// Route or provider for Commander planning & synthesis (e.g. "commander", "claude-cli-opus", "codex-cli-high", "mock")
        #[arg(long)]
        commander: Option<String>,
        /// Route or comma-separated provider pool for worker legionnaires (e.g. "legionnaire", "claude-cli,codex-cli", "codex-cli", "mock")
        #[arg(long)]
        worker: Option<String>,
        /// Enable Tribune/Critic verification & revision loop
        #[arg(long)]
        critic: bool,
        /// Critic route or provider (e.g. "critic", "codex-cli-high", "claude-cli")
        #[arg(long)]
        critic_route: Option<String>,
        /// Maximum concurrent agents
        #[arg(short = 'j', long)]
        concurrency: Option<usize>,
        /// Working directory passed to CLI agents (claude, codex)
        #[arg(short = 'C', long)]
        dir: Option<String>,
        /// Run CLI workers inside isolated git worktrees
        #[arg(long)]
        worktree: bool,
        /// Allow workers to dynamically spawn follow-up sub-tasks
        #[arg(long)]
        dynamic_spawn: bool,
        /// Maximum mission USD budget cap (0 = unlimited)
        #[arg(long)]
        budget: Option<f64>,
        /// Output raw JSON MissionDetail instead of formatted report
        #[arg(long)]
        json: bool,
    },

    /// Launch a Parallel Swarm of N agents concurrently across Claude CLI, Codex CLI, or API models
    Swarm {
        /// Mission objective prompt
        objective: String,
        /// Number of parallel agents to spawn
        #[arg(short = 'n', long, default_value_t = 4)]
        size: usize,
        /// Route or comma-separated provider pool (e.g. "claude-cli,codex-cli", "legionnaire", "mock")
        #[arg(long)]
        worker: Option<String>,
        /// Route or provider for final synthesis
        #[arg(long)]
        commander: Option<String>,
        /// Maximum concurrent agents running simultaneously
        #[arg(short = 'j', long)]
        concurrency: Option<usize>,
        /// Working directory for CLI agents
        #[arg(short = 'C', long)]
        dir: Option<String>,
        /// Run CLI workers inside isolated git worktrees
        #[arg(long)]
        worktree: bool,
        /// Enable Tribune/Critic verification on each swarm agent
        #[arg(long)]
        critic: bool,
        /// Output raw JSON MissionDetail
        #[arg(long)]
        json: bool,
    },

    /// Convene a multi-round Adversarial Council / Debate across heterogeneous agents
    Council {
        /// Topic or architecture/code question to debate
        objective: String,
        /// Number of debate rounds (1-6)
        #[arg(short = 'r', long, default_value_t = 2)]
        rounds: usize,
        /// Route or comma-separated provider pool (e.g. "claude-cli,codex-cli", "mock")
        #[arg(long)]
        worker: Option<String>,
        /// Route or provider for final consensus synthesis
        #[arg(long)]
        commander: Option<String>,
        /// Working directory for CLI agents
        #[arg(short = 'C', long)]
        dir: Option<String>,
        /// Output raw JSON MissionDetail
        #[arg(long)]
        json: bool,
    },

    /// Execute an explicit DAG plan from a JSON file
    Dag {
        /// Path to JSON file containing `{ "objective": "...", "tasks": [...] }` or array of TaskNodeSpec
        file: PathBuf,
        #[arg(long)]
        commander: Option<String>,
        #[arg(short = 'j', long)]
        concurrency: Option<usize>,
        #[arg(short = 'C', long)]
        dir: Option<String>,
        #[arg(long)]
        critic: bool,
        #[arg(long)]
        json: bool,
    },

    /// List past and running missions
    Missions {
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },

    /// Inspect full mission tasks, agent runs, blackboard, and final report
    Inspect {
        mission_id: String,
        #[arg(long)]
        json: bool,
    },

    /// Cancel an active mission
    Cancel { mission_id: String },

    /// Generate a starter legatus.toml configuration file
    InitConfig {
        #[arg(short, long, default_value = "legatus.toml")]
        output: PathBuf,
    },

    /// Command persistent Agent Swarm x Message Boards (agents wake on @mention across Codex, Claude, Agy, Muse, Hermes)
    Board {
        #[command(subcommand)]
        action: BoardCommands,
    },
}

#[derive(Debug, Subcommand)]
pub enum BoardCommands {
    /// Create a swarm message board, enlist agents, and optionally post an opening @mention message
    Create {
        /// Board / chat room name
        name: String,
        /// Department tag for graph visualization (e.g. EPD, Security, Product, Ops)
        #[arg(short, long, default_value = "EPD")]
        department: String,
        /// Mission goal for this board
        #[arg(short, long, default_value = "")]
        goal: String,
        /// Comma-separated roster entries `handle:route` or `handle:route:role`
        /// Example: "architect:agy-cli:architect,backend:codex-cli:engineer,frontend:claude-cli:engineer,review:muse-cli:reviewer,ops:hermes-cli:ops"
        #[arg(short, long)]
        agents: Option<String>,
        /// Opening message posted to the board (mention agents with @handle or @all)
        #[arg(short, long)]
        message: Option<String>,
        /// Working directory passed to CLI agents
        #[arg(short = 'C', long)]
        dir: Option<String>,
        /// Run CLI workers in isolated git worktrees
        #[arg(long)]
        worktree: bool,
        /// Max concurrent working agents on this board
        #[arg(short = 'j', long)]
        concurrency: Option<usize>,
        /// Loop safety cap on chained agent-to-agent @mention hops
        #[arg(long, default_value_t = 8)]
        max_hops: u32,
        /// Wait and stream live board traffic until all agents return to waiting
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        json: bool,
    },

    /// List all swarm message boards
    List {
        #[arg(short, long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },

    /// Inspect a board's roster, states, and message transcript
    Inspect {
        board_id: String,
        #[arg(long)]
        json: bool,
    },

    /// Enlist a new agent onto an existing message board
    Enlist {
        board_id: String,
        handle: String,
        /// CLI provider or route (codex-cli, claude-cli, agy-cli, muse-cli, hermes-cli, mock)
        #[arg(short, long, default_value = "cli-legion")]
        route: String,
        #[arg(long, default_value = "specialist")]
        role: String,
        #[arg(short = 'C', long)]
        dir: Option<String>,
        #[arg(long)]
        worktree: bool,
        /// Optional opening brief automatically posted as `@handle <brief>`
        #[arg(short, long)]
        brief: Option<String>,
    },

    /// Post a message to a board (wakes every @mentioned agent)
    Post {
        board_id: String,
        content: String,
        #[arg(long, default_value = "human")]
        sender: String,
        /// Wait and stream live replies until the board settles back to idle
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        json: bool,
    },

    /// Inspect the Replit-style communication graph across all boards or one board
    Graph {
        #[arg(long)]
        board: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Pause a board (prevents new @mention wakeups)
    Pause { board_id: String },

    /// Resume a paused board
    Resume { board_id: String },

    /// Emergency stop a board and kill all running CLI agents
    Stop { board_id: String },

    /// Open the full-screen interactive TUI focused on a specific board
    Watch { board_id: String },
}

pub async fn run_cli(cli: Cli) -> Result<()> {
    let command = cli.command.unwrap_or(Commands::Ui {
        board: None,
        demo: false,
    });

    if let Commands::InitConfig { output } = &command {
        let template = include_str!("../legatus.example.toml");
        std::fs::write(output, template)
            .with_context(|| format!("failed writing {}", output.display()))?;
        println!("Wrote Legatus starter configuration to {}", output.display());
        return Ok(());
    }

    let mut cfg = LegatusConfig::load(cli.config.as_deref())?;
    if let Some(db) = cli.db {
        cfg.storage.database_path = db;
    }

    let engine = OrchestratorEngine::new(cfg.clone())?;

    match command {
        Commands::InitConfig { .. } => unreachable!(),

        Commands::Ui { board, demo } => {
            crate::tui::run_tui(engine, board.as_deref(), demo).await?;
        }

        Commands::Doctor { json } => {
            let providers = engine.router.provider_statuses();
            let routes = engine.router.route_summaries();
            let stats = engine.store.get_system_stats()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "database": cfg.storage.database_path,
                        "providers": providers,
                        "routes": routes,
                        "stats": stats,
                    }))?
                );
                return Ok(());
            }

            println!("=== LEGATUS ORCHESTRATOR DOCTOR ===");
            println!("Database : {}", cfg.storage.database_path);
            println!(
                "Global Concurrency Cap : {}",
                cfg.orchestrator.max_global_concurrency
            );
            println!("\nProviders:");
            println!(
                "{:<18} {:<12} {:<8} {:<7} {:<6} DETAIL",
                "NAME", "KIND", "TYPE", "READY", "CONC"
            );
            println!("{}", "-".repeat(92));
            for p in &providers {
                let ptype = if p.status.is_cli_agent { "CLI" } else { "API" };
                let ready = if p.status.enabled && p.status.ready {
                    "YES"
                } else {
                    "no"
                };
                println!(
                    "{:<18} {:<12} {:<8} {:<7} {:<6} {}",
                    p.status.name,
                    format!("{:?}", p.status.kind),
                    ptype,
                    ready,
                    p.status.max_concurrency,
                    p.status.detail
                );
            }

            println!("\nRoutes:");
            for r in &routes {
                println!(
                    "  - {:<14} ({:?}) ready=[{}]  all=[{}]",
                    r.name,
                    r.load_balance,
                    r.ready_targets.join(", "),
                    r.targets.join(", ")
                );
            }
            println!(
                "\nHistory: {} missions ({} completed, {} failed), {} agent runs, ${:.4} total cost",
                stats.total_missions,
                stats.completed_missions,
                stats.failed_missions,
                stats.total_agent_runs,
                stats.total_cost_usd
            );
        }

        Commands::Serve { host, port } => {
            let bind_host = host.unwrap_or(cfg.server.host.clone());
            let bind_port = port.unwrap_or(cfg.server.port);
            let addr: SocketAddr = format!("{bind_host}:{bind_port}")
                .parse()
                .context("invalid bind address")?;

            let ready_clis: Vec<String> = engine
                .router
                .provider_statuses()
                .into_iter()
                .filter(|p| p.status.is_cli_agent && p.status.enabled && p.status.ready)
                .map(|p| p.status.name)
                .collect();

            println!("====================================================");
            println!("  LEGATUS SWARM ORCHESTRATOR API SERVER");
            println!("  HTTP / REST : http://{addr}");
            println!("  WebSocket   : ws://{addr}/api/v1/ws");
            println!("  Ready CLIs  : {}", if ready_clis.is_empty() { "none".to_string() } else { ready_clis.join(", ") });
            println!("  Database    : {}", cfg.storage.database_path);
            println!("====================================================");

            let app = api::build_router(engine);
            let listener = TcpListener::bind(addr).await?;
            axum::serve(listener, app).await?;
        }

        Commands::Run {
            objective,
            commander,
            worker,
            critic,
            critic_route,
            concurrency,
            dir,
            worktree,
            dynamic_spawn,
            budget,
            json,
        } => {
            let req = CreateMissionRequest {
                objective,
                title: None,
                topology: Topology::Legion,
                working_dir: dir,
                commander_route: commander,
                worker_route: worker,
                critic_route,
                max_concurrency: concurrency,
                swarm_size: None,
                council_rounds: None,
                enable_critic: critic,
                max_revisions: None,
                max_budget_usd: budget,
                task_timeout_secs: None,
                use_worktree: worktree.then_some(true),
                allow_dynamic_spawning: dynamic_spawn,
                max_dynamic_tasks: None,
                agents: Vec::new(),
                tasks: Vec::new(),
                initial_blackboard: HashMap::new(),
                metadata: HashMap::new(),
            };
            execute_and_stream(&engine, req, json).await?;
        }

        Commands::Swarm {
            objective,
            size,
            worker,
            commander,
            concurrency,
            dir,
            worktree,
            critic,
            json,
        } => {
            let req = CreateMissionRequest {
                objective,
                title: None,
                topology: Topology::Swarm,
                working_dir: dir,
                commander_route: commander,
                worker_route: worker,
                critic_route: None,
                max_concurrency: concurrency.or(Some(size.min(cfg.orchestrator.max_global_concurrency))),
                swarm_size: Some(size),
                council_rounds: None,
                enable_critic: critic,
                max_revisions: None,
                max_budget_usd: None,
                task_timeout_secs: None,
                use_worktree: worktree.then_some(true),
                allow_dynamic_spawning: false,
                max_dynamic_tasks: None,
                agents: Vec::new(),
                tasks: Vec::new(),
                initial_blackboard: HashMap::new(),
                metadata: HashMap::new(),
            };
            execute_and_stream(&engine, req, json).await?;
        }

        Commands::Council {
            objective,
            rounds,
            worker,
            commander,
            dir,
            json,
        } => {
            let req = CreateMissionRequest {
                objective,
                title: None,
                topology: Topology::Council,
                working_dir: dir,
                commander_route: commander,
                worker_route: worker,
                critic_route: None,
                max_concurrency: Some(6),
                swarm_size: None,
                council_rounds: Some(rounds),
                enable_critic: false,
                max_revisions: None,
                max_budget_usd: None,
                task_timeout_secs: None,
                use_worktree: Some(false),
                allow_dynamic_spawning: false,
                max_dynamic_tasks: None,
                agents: Vec::new(),
                tasks: Vec::new(),
                initial_blackboard: HashMap::new(),
                metadata: HashMap::new(),
            };
            execute_and_stream(&engine, req, json).await?;
        }

        Commands::Dag {
            file,
            commander,
            concurrency,
            dir,
            critic,
            json,
        } => {
            let raw = std::fs::read_to_string(&file)
                .with_context(|| format!("failed reading DAG file {}", file.display()))?;
            let val: serde_json::Value = serde_json::from_str(&raw)?;
            let mut req: CreateMissionRequest = if val.is_array() {
                let tasks: Vec<TaskNodeSpec> = serde_json::from_value(val)?;
                CreateMissionRequest {
                    objective: format!("Execute explicit DAG from {}", file.display()),
                    title: Some(format!("DAG: {}", file.display())),
                    topology: Topology::Dag,
                    working_dir: dir,
                    commander_route: commander,
                    worker_route: None,
                    critic_route: None,
                    max_concurrency: concurrency,
                    swarm_size: None,
                    council_rounds: None,
                    enable_critic: critic,
                    max_revisions: None,
                    max_budget_usd: None,
                    task_timeout_secs: None,
                    use_worktree: None,
                    allow_dynamic_spawning: false,
                    max_dynamic_tasks: None,
                    agents: Vec::new(),
                    tasks,
                    initial_blackboard: HashMap::new(),
                    metadata: HashMap::new(),
                }
            } else {
                let mut r: CreateMissionRequest = serde_json::from_value(val)?;
                r.topology = Topology::Dag;
                if commander.is_some() {
                    r.commander_route = commander;
                }
                if concurrency.is_some() {
                    r.max_concurrency = concurrency;
                }
                if dir.is_some() {
                    r.working_dir = dir;
                }
                if critic {
                    r.enable_critic = true;
                }
                r
            };
            if req.objective.trim().is_empty() {
                req.objective = format!("Execute explicit DAG from {}", file.display());
            }
            execute_and_stream(&engine, req, json).await?;
        }

        Commands::Missions { limit, json } => {
            let missions = engine.store.list_missions(limit, 0)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&missions)?);
                return Ok(());
            }
            println!(
                "{:<38} {:<10} {:<12} {:<10} TITLE",
                "MISSION ID", "TOPOLOGY", "STATUS", "COST($)"
            );
            println!("{}", "-".repeat(100));
            for m in missions {
                println!(
                    "{:<38} {:<10} {:<12} {:<10.4} {}",
                    m.id,
                    format!("{:?}", m.topology),
                    m.status.as_str(),
                    m.usage.cost_usd,
                    m.title
                );
            }
        }

        Commands::Inspect { mission_id, json } => {
            let detail = engine.store.get_mission_detail(&mission_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&detail)?);
                return Ok(());
            }
            print_mission_report(&detail);
        }

        Commands::Cancel { mission_id } => {
            let m = engine.cancel_mission(&mission_id)?;
            println!("Mission {} status: {}", m.id, m.status.as_str());
        }

        Commands::Board { action } => {
            handle_board_cli(&engine, action).await?;
        }
    }

    Ok(())
}

async fn handle_board_cli(engine: &OrchestratorEngine, action: BoardCommands) -> Result<()> {
    match action {
        BoardCommands::Create {
            name,
            department,
            goal,
            agents,
            message,
            dir,
            worktree,
            concurrency,
            max_hops,
            wait,
            json,
        } => {
            let parsed_agents = parse_roster_arg(agents.as_deref(), dir.as_deref(), worktree)?;
            let mut rx = engine.events.subscribe();
            let detail = engine.boards.create_board(CreateBoardRequest {
                name,
                department,
                goal,
                working_dir: dir,
                max_concurrency: concurrency,
                max_messages: None,
                max_hops: Some(max_hops),
                max_budget_usd: None,
                agents: parsed_agents,
                initial_message: message,
            })?;

            let final_detail = if wait {
                let bid = detail.board.id.clone();
                let printer = tokio::spawn(async move {
                    if json {
                        return;
                    }
                    while let Ok(ev) = rx.recv().await {
                        if ev.mission_id != bid || matches!(ev.kind, SwarmEventKind::AgentChunk) {
                            continue;
                        }
                        let ts = ev.timestamp.format("%H:%M:%S");
                        let agent = ev.agent.as_deref().unwrap_or("board");
                        eprintln!("[{ts}] [{:?}] (@{agent}) {}", ev.kind, ev.message);
                    }
                });
                let settled = engine
                    .boards
                    .wait_until_idle(&detail.board.id, Duration::from_secs(600))
                    .await?;
                printer.abort();
                settled
            } else {
                detail
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&final_detail)?);
            } else {
                print_board_detail(&final_detail);
            }
        }

        BoardCommands::List { limit, json } => {
            let boards = engine.store.list_boards(limit, 0)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&boards)?);
                return Ok(());
            }
            println!(
                "{:<38} {:<14} {:<10} {:<8} {:<9} NAME",
                "BOARD ID", "DEPARTMENT", "STATUS", "MSGS", "COST($)"
            );
            println!("{}", "-".repeat(100));
            for b in boards {
                println!(
                    "{:<38} {:<14} {:<10} {:<8} {:<9.4} {}",
                    b.id,
                    b.department,
                    b.status.as_str(),
                    b.message_count,
                    b.usage.cost_usd,
                    b.name
                );
            }
        }

        BoardCommands::Inspect { board_id, json } => {
            let detail = engine.store.get_board_detail(&board_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&detail)?);
            } else {
                print_board_detail(&detail);
            }
        }

        BoardCommands::Enlist {
            board_id,
            handle,
            route,
            role,
            dir,
            worktree,
            brief,
        } => {
            let agent = engine.boards.enlist_agent(
                &board_id,
                EnlistAgentRequest {
                    handle,
                    role,
                    department: None,
                    route,
                    model_override: None,
                    system_prompt: None,
                    working_dir: dir,
                    use_worktree: worktree.then_some(true),
                    initial_brief: brief,
                },
            )?;
            println!(
                "Enlisted @{} (role: {}, route: {}, state: {}) on board {}",
                agent.handle,
                agent.role,
                agent.route,
                agent.state.as_str(),
                board_id
            );
        }

        BoardCommands::Post {
            board_id,
            content,
            sender,
            wait,
            json,
        } => {
            let mut rx = engine.events.subscribe();
            let msg = engine.boards.post_message(
                &board_id,
                PostBoardMessageRequest {
                    sender,
                    sender_kind: "human".to_string(),
                    content,
                },
            )?;
            if wait {
                let bid = board_id.clone();
                let printer = tokio::spawn(async move {
                    if json {
                        return;
                    }
                    while let Ok(ev) = rx.recv().await {
                        if ev.mission_id != bid || matches!(ev.kind, SwarmEventKind::AgentChunk) {
                            continue;
                        }
                        let ts = ev.timestamp.format("%H:%M:%S");
                        let agent = ev.agent.as_deref().unwrap_or("board");
                        eprintln!("[{ts}] [{:?}] (@{agent}) {}", ev.kind, ev.message);
                    }
                });
                let detail = engine
                    .boards
                    .wait_until_idle(&board_id, Duration::from_secs(600))
                    .await?;
                printer.abort();
                if json {
                    println!("{}", serde_json::to_string_pretty(&detail)?);
                } else {
                    print_board_detail(&detail);
                }
            } else if json {
                println!("{}", serde_json::to_string_pretty(&msg)?);
            } else {
                println!(
                    "Posted #{} from @{} (mentions: {:?})",
                    msg.seq, msg.sender, msg.mentions
                );
            }
        }

        BoardCommands::Graph { board, json } => {
            let graph = engine.boards.graph(board.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&graph)?);
                return Ok(());
            }
            println!("=== LEGATUS SWARM COMMUNICATION GRAPH ===");
            println!(
                "Boards: {} | Agents: {} ({} working, {} waiting) | Messages: {} | Edges: {} | Cost: ${:.4}",
                graph.totals.total_boards,
                graph.totals.total_agents,
                graph.totals.working_agents,
                graph.totals.waiting_agents,
                graph.totals.total_messages,
                graph.totals.total_edges,
                graph.totals.total_cost_usd
            );
            if !graph.departments.is_empty() {
                println!("\nDepartments:");
                for d in &graph.departments {
                    println!(
                        "  - {:<18} boards={} agents={} messages={}",
                        d.department, d.board_count, d.agent_count, d.message_count
                    );
                }
            }
            if !graph.edges.is_empty() {
                println!("\nTop Agent Message Edges:");
                let mut edges = graph.edges.clone();
                edges.sort_by_key(|a| std::cmp::Reverse(a.weight));
                for e in edges.iter().take(25) {
                    println!("  - @{} -> @{} ({} msgs)", e.source, e.target, e.weight);
                }
            }
        }

        BoardCommands::Pause { board_id } => {
            let b = engine.boards.pause_board(&board_id)?;
            println!("Board {} status: {}", b.id, b.status.as_str());
        }
        BoardCommands::Resume { board_id } => {
            let b = engine.boards.resume_board(&board_id)?;
            println!("Board {} status: {}", b.id, b.status.as_str());
        }
        BoardCommands::Stop { board_id } => {
            let b = engine.boards.stop_board(&board_id)?;
            println!("Board {} status: {}", b.id, b.status.as_str());
        }
        BoardCommands::Watch { board_id } => {
            crate::tui::run_tui(engine.clone(), Some(&board_id), false).await?;
        }
    }
    Ok(())
}

fn parse_roster_arg(
    raw: Option<&str>,
    dir: Option<&str>,
    worktree: bool,
) -> Result<Vec<EnlistAgentRequest>> {
    let Some(spec_str) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in spec_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let pieces: Vec<&str> = part.split(':').map(str::trim).collect();
        let handle = pieces.first().copied().unwrap_or("").to_string();
        let route = pieces
            .get(1)
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or("cli-legion")
            .to_string();
        let role = pieces
            .get(2)
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or(&handle)
            .to_string();
        out.push(EnlistAgentRequest {
            handle,
            role,
            department: None,
            route,
            model_override: None,
            system_prompt: None,
            working_dir: dir.map(String::from),
            use_worktree: worktree.then_some(true),
            initial_brief: None,
        });
    }
    Ok(out)
}

fn print_board_detail(detail: &crate::models::BoardDetail) {
    let b = &detail.board;
    println!("\n============================================================");
    println!("SWARM MESSAGE BOARD: {} [{}]", b.name, b.department);
    println!(
        "ID: {} | Status: {} | Messages: {} | Cost: ${:.4}",
        b.id,
        b.status.as_str(),
        b.message_count,
        b.usage.cost_usd
    );
    if !b.goal.is_empty() {
        println!("Goal: {}", b.goal);
    }
    println!("============================================================");
    println!("\nAgents ({}):", detail.agents.len());
    for a in &detail.agents {
        println!(
            "  - @{:<16} role={:<14} route={:<14} state={:<8} sent={} recv={} session={}",
            a.handle,
            a.role,
            a.route,
            a.state.as_str(),
            a.messages_sent,
            a.messages_received,
            a.session_id.as_deref().unwrap_or("-")
        );
    }
    println!("\nMessages ({}):", detail.messages.len());
    for m in &detail.messages {
        let prov = m
            .provider
            .as_deref()
            .map(|p| format!(" via {p}"))
            .unwrap_or_default();
        println!(
            "  [#{} | @{} ({}){} | hop={}]\n    {}\n",
            m.seq,
            m.sender,
            m.sender_kind,
            prov,
            m.hop_depth,
            m.content.replace('\n', "\n    ")
        );
    }
}

async fn execute_and_stream(
    engine: &OrchestratorEngine,
    req: CreateMissionRequest,
    json_output: bool,
) -> Result<()> {
    let mut rx = engine.events.subscribe();
    let (mission, handle) = engine.submit_mission(req)?;
    let mid = mission.id.clone();

    if !json_output {
        eprintln!(
            "[LEGATUS] Mission {} launched ({:?}, max_concurrency={})",
            mission.id, mission.topology, mission.max_concurrency
        );
    }

    let log_task = tokio::spawn(async move {
        if json_output {
            return;
        }
        while let Ok(ev) = rx.recv().await {
            if ev.mission_id != mid {
                continue;
            }
            if matches!(ev.kind, SwarmEventKind::AgentChunk) {
                continue;
            }
            let ts = ev.timestamp.format("%H:%M:%S");
            let agent = ev.agent.as_deref().unwrap_or("legatus");
            eprintln!("[{ts}] [{:?}] ({agent}) {}", ev.kind, ev.message);
            if matches!(
                ev.kind,
                SwarmEventKind::MissionCompleted
                    | SwarmEventKind::MissionFailed
                    | SwarmEventKind::MissionCancelled
            ) {
                break;
            }
        }
    });

    let _ = handle.await;
    let _ = tokio::time::timeout(std::time::Duration::from_millis(250), log_task).await;

    let detail = engine.store.get_mission_detail(&mission.id)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&detail)?);
    } else {
        print_mission_report(&detail);
    }
    Ok(())
}

fn print_mission_report(detail: &crate::models::MissionDetail) {
    let m = &detail.mission;
    println!("\n============================================================");
    println!("LEGATUS MISSION REPORT: {}", m.title);
    println!("ID       : {}", m.id);
    println!("Topology : {:?} | Status: {}", m.topology, m.status.as_str());
    println!(
        "Usage    : {} in / {} out tokens | ${:.4} USD | {} agent runs",
        m.usage.input_tokens,
        m.usage.output_tokens,
        m.usage.cost_usd,
        detail.runs.len()
    );
    println!("============================================================");

    if !detail.tasks.is_empty() {
        println!("\nTasks ({}):", detail.tasks.len());
        for t in &detail.tasks {
            println!(
                "  - [{}] {:<26} status={:<10} provider={:<14} model={}",
                t.role,
                t.key,
                t.status.as_str(),
                t.assigned_provider.as_deref().unwrap_or("-"),
                t.assigned_model.as_deref().unwrap_or("-")
            );
        }
    }

    if !detail.blackboard.is_empty() {
        println!("\nShared Blackboard ({} keys):", detail.blackboard.len());
        for b in &detail.blackboard {
            println!("  - {} (v{}, by {})", b.key, b.version, b.author);
        }
    }

    if let Some(err) = &m.error {
        println!("\nERROR:\n{err}");
    }

    if let Some(out) = &m.final_output {
        println!("\n--- FINAL OUTPUT ---\n{out}");
    }
}
