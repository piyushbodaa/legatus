//! Campaigns in open order, for scripts: agents stay on a board, sleep until somebody
//! names them, and talk to each other. Agents work for as long as the command that woke
//! them runs, so every command that wakes one waits until all is quiet again.

use super::follow;
use super::print::{self, Pen};
use crate::army::Army;
use crate::board::normalize_handle;
use crate::config::LegatusConfig;
use crate::error::LegatusError;
use crate::models::{
    BoardAgent, BoardAgentState, BoardStatus, CreateBoardRequest, EnlistAgentRequest,
    PostBoardMessageRequest, SwarmBoard, SwarmEvent, SwarmEventKind, SwarmGraph, UsageStats,
};
use crate::orchestrator::OrchestratorEngine;
use crate::store::Store;
use crate::tui::theme;
use anyhow::{Result, bail};
use chrono::Utc;
use clap::Subcommand;
use ratatui::text::{Line, Span};
use serde_json::json;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub enum BoardCommand {
    /// Call agents together. With a first order, follow them until all is quiet
    Create {
        name: String,
        /// A label to sort boards by
        #[arg(short, long, default_value = "EPD")]
        department: String,
        /// What the agents are there for. All of them read it
        #[arg(short, long, default_value = "")]
        goal: String,
        /// Who takes part: `name:cohort` or `name:cohort:role`, separated by commas
        #[arg(short, long, value_name = "AGENTS")]
        agents: Option<String>,
        /// The first order. Name agents with @name, or everyone with @all
        #[arg(short, long)]
        message: Option<String>,
        /// Give each agent a git worktree of its own
        #[arg(long)]
        worktree: bool,
        /// How many agents may work at the same time
        #[arg(short = 'j', long, value_name = "N")]
        concurrency: Option<usize>,
        /// How often agents may wake each other before a person has to
        #[arg(long, default_value_t = 8, value_name = "N")]
        max_hops: u32,
        #[arg(long, hide = true)]
        wait: bool,
        /// Print nothing but the board, as JSON
        #[arg(long)]
        json: bool,
    },
    /// List boards
    List {
        /// How many
        #[arg(short, long, default_value_t = 30, value_name = "N")]
        limit: usize,
        /// Print them as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the agents and messages of a board
    Inspect {
        board_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Add an agent
    Enlist {
        board_id: String,
        handle: String,
        /// Its cohort, or a provider or route named in the settings
        #[arg(short, long, default_value = "cli-legion")]
        route: String,
        #[arg(long, default_value = "specialist")]
        role: String,
        /// Give it a git worktree of its own
        #[arg(long)]
        worktree: bool,
        /// Its first order
        #[arg(short, long)]
        brief: Option<String>,
    },
    /// Give an order. Every agent that is named wakes up, and is followed until all is quiet
    Post {
        board_id: String,
        content: String,
        #[arg(long, default_value = "human")]
        sender: String,
        #[arg(long, hide = true)]
        wait: bool,
        /// Print nothing but the board, as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show who has written to whom
    Graph {
        #[arg(long)]
        board: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Let nobody start anything new
    #[command(alias = "halt")]
    Pause { board_id: String },
    /// Carry on after a halt, or call everyone back
    #[command(alias = "advance")]
    Resume { board_id: String },
    /// Stop everyone at once
    #[command(alias = "dismiss")]
    Stop { board_id: String },
    /// Open the interface at a board
    Watch { board_id: String },
}

/// Whether this board subcommand can execute synchronously against `Store` without
/// initializing Tokio or provider backends.
pub fn is_sync(action: &BoardCommand) -> bool {
    match action {
        BoardCommand::List { .. }
        | BoardCommand::Inspect { .. }
        | BoardCommand::Graph { .. }
        | BoardCommand::Pause { .. }
        | BoardCommand::Resume { .. }
        | BoardCommand::Stop { .. } => true,
        BoardCommand::Create { message, .. } => {
            message.as_deref().is_none_or(|m| m.trim().is_empty())
        }
        BoardCommand::Enlist { brief, .. } => {
            brief.as_deref().is_none_or(|b| b.trim().is_empty())
        }
        BoardCommand::Post { .. } | BoardCommand::Watch { .. } => false,
    }
}

/// Fast synchronous execution for board commands that never wake agents.
pub fn run_sync(
    store: &Store,
    config: &LegatusConfig,
    action: BoardCommand,
    folder: Option<String>,
    here: &Path,
) -> Result<ExitCode> {
    match action {
        BoardCommand::Create {
            name,
            department,
            goal,
            agents,
            message: _,
            worktree,
            concurrency,
            max_hops,
            wait: _,
            json,
        } => {
            if name.trim().is_empty() {
                return Err(LegatusError::Validation("board `name` cannot be empty".into()).into());
            }
            let now = Utc::now();
            let board = SwarmBoard {
                id: Uuid::new_v4().to_string(),
                name: name.trim().to_string(),
                department: if department.trim().is_empty() {
                    "EPD".to_string()
                } else {
                    department.trim().to_string()
                },
                goal: goal.trim().to_string(),
                working_dir: folder.clone().or_else(|| Some(here.display().to_string())),
                status: BoardStatus::Active,
                max_concurrency: concurrency
                    .unwrap_or(config.orchestrator.default_mission_concurrency)
                    .clamp(1, config.orchestrator.max_global_concurrency.max(1)),
                max_messages: 500,
                max_hops: max_hops.clamp(1, 64),
                message_count: 0,
                usage: UsageStats::default(),
                created_at: now,
                updated_at: now,
            };
            let army = Army::from_config_only(config);
            let specs = roster(config, &army, agents.as_deref(), folder.as_deref(), worktree)?;
            let mut seen = std::collections::HashSet::with_capacity(specs.len());
            let mut enlisted = Vec::with_capacity(specs.len());
            let mut batch_events = Vec::with_capacity(1 + specs.len());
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
            for req in specs {
                let handle = normalize_handle(&req.handle)?;
                if !seen.insert(handle.clone()) {
                    return Err(LegatusError::Validation(format!(
                        "agent '@{handle}' is already enlisted on board '{}'",
                        board.name
                    ))
                    .into());
                }
                let agent = BoardAgent {
                    id: Uuid::new_v4().to_string(),
                    board_id: board.id.clone(),
                    handle,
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
                    use_worktree: req.use_worktree,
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
                enlisted.push(agent);
            }
            store.create_board_batch(&board, &enlisted, &batch_events)?;
            if json {
                let detail = crate::models::BoardDetail {
                    board,
                    agents: enlisted,
                    messages: Vec::new(),
                };
                return print::json(&detail);
            }
            print::line(&board.id);
        }
        BoardCommand::List { limit, json } => {
            if json {
                return print::json(&store.list_boards(limit, 0)?);
            }
            print::campaigns(&store.list_board_campaigns(limit)?, here);
        }
        BoardCommand::Inspect { board_id, json } => {
            let id = find_board(store, &board_id, here)?;
            if json {
                return print::json(&store.get_board_detail(&id)?);
            }
            let army = Arc::new(Army::from_config_only(config));
            return follow::report_sync(store, army, &id, true, true);
        }
        BoardCommand::Enlist { board_id, handle, route, role, worktree, brief: _ } => {
            let id = find_board(store, &board_id, here)?;
            let board = store.get_board(&id)?;
            let existing = store.list_board_agents(&id)?;
            let agent = enlist_sync(
                store,
                &board,
                EnlistAgentRequest {
                    handle,
                    role,
                    department: None,
                    route: who(config, &Army::from_config_only(config), &route)?,
                    model_override: None,
                    system_prompt: None,
                    working_dir: folder,
                    use_worktree: worktree.then_some(true),
                    initial_brief: None,
                },
                &existing,
            )?;
            print::line(format!("{} joined as {}, through {}.", agent.handle, agent.role, agent.route));
        }
        BoardCommand::Graph { board, json } => {
            let board = board.map(|b| find_board(store, &b, here)).transpose()?;
            let graph = store.build_swarm_graph(board.as_deref())?;
            if json {
                return print::json(&graph);
            }
            print_graph(&graph);
        }
        BoardCommand::Pause { board_id } => {
            let id = find_board(store, &board_id, here)?;
            let _ = store.get_board(&id)?;
            store.update_board_status(&id, BoardStatus::Paused)?;
            store.insert_event(&SwarmEvent::new(
                &id,
                SwarmEventKind::BoardStatusChanged,
                "Board paused — agents will not wake on new @mentions until resumed",
            ))?;
            let board = store.get_board(&id)?;
            print::line(format!("{} is halted.", board.name));
        }
        BoardCommand::Resume { board_id } => {
            let id = find_board(store, &board_id, here)?;
            let was = store.get_board(&id)?.status;
            store.update_board_status(&id, BoardStatus::Active)?;
            if was == BoardStatus::Stopped {
                for agent in store.list_board_agents(&id)? {
                    if agent.state == BoardAgentState::Stopped {
                        store.update_board_agent_state(&id, &agent.handle, BoardAgentState::Waiting)?;
                        store.insert_event(
                            &SwarmEvent::new(
                                &id,
                                SwarmEventKind::BoardAgentStateChanged,
                                format!("@{} is waiting", agent.handle),
                            )
                            .with_agent(&agent.handle)
                            .with_data(json!({ "board_id": id, "handle": agent.handle, "state": "waiting" })),
                        )?;
                    }
                }
            }
            let board = store.get_board(&id)?;
            store.insert_event(&SwarmEvent::new(
                &id,
                SwarmEventKind::BoardStatusChanged,
                "Board resumed — agents are listening for @mentions",
            ))?;
            print::line(format!("{} is ready again.", board.name));
        }
        BoardCommand::Stop { board_id } => {
            let id = find_board(store, &board_id, here)?;
            let ev = SwarmEvent::new(
                &id,
                SwarmEventKind::BoardStatusChanged,
                "Board stopped and all running CLI agents terminated",
            );
            let board = store.stop_board_tx(&id, Some(&ev))?;
            print::line(format!("{} is dismissed.", board.name));
        }
        BoardCommand::Post { .. } | BoardCommand::Watch { .. } => {
            unreachable!("waking board commands run on the async path")
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn enlist_sync(
    store: &Store,
    board: &SwarmBoard,
    req: EnlistAgentRequest,
    existing: &[BoardAgent],
) -> Result<BoardAgent> {
    let handle = normalize_handle(&req.handle)?;
    if existing.iter().any(|a| a.handle == handle) {
        return Err(LegatusError::Validation(format!(
            "agent '@{handle}' is already enlisted on board '{}'",
            board.name
        ))
        .into());
    }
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
        use_worktree: req.use_worktree,
        state: BoardAgentState::Waiting,
        session_id: None,
        last_provider: None,
        last_model: None,
        last_seen_seq: 0,
        messages_sent: 0,
        messages_received: 0,
        usage: UsageStats::default(),
        created_at: Utc::now(),
        last_active_at: None,
    };
    store.upsert_board_agent(&agent)?;
    store.insert_event(
        &SwarmEvent::new(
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
    )?;
    Ok(agent)
}

pub async fn run(
    engine: &OrchestratorEngine,
    army: Arc<Army>,
    action: BoardCommand,
    folder: Option<String>,
    here: &Path,
) -> Result<ExitCode> {
    let store = &engine.store;
    let boards = &engine.boards;
    match action {
        BoardCommand::Create {
            name,
            department,
            goal,
            agents,
            message,
            worktree,
            concurrency,
            max_hops,
            wait: _,
            json,
        } => {
            let request = CreateBoardRequest {
                name,
                department,
                goal,
                working_dir: folder.clone().or_else(|| Some(here.display().to_string())),
                max_concurrency: concurrency,
                max_messages: None,
                max_hops: Some(max_hops),
                agents: roster(&engine.config, &army, agents.as_deref(), folder.as_deref(), worktree)?,
                initial_message: message,
            };
            if request.initial_message.as_deref().is_some_and(|m| !m.trim().is_empty()) {
                return follow::board(engine, army, json, None, |b| Ok(b.create_board(request)?.board.id)).await;
            }
            let detail = boards.create_board(request)?;
            if json {
                return print::json(&detail);
            }
            print::line(detail.board.id);
        }
        BoardCommand::List { limit, json } => {
            if json {
                return print::json(&store.list_boards(limit, 0)?);
            }
            print::campaigns(&store.list_board_campaigns(limit)?, here);
        }
        BoardCommand::Inspect { board_id, json } => {
            let id = find_board(store, &board_id, here)?;
            if json {
                return print::json(&store.get_board_detail(&id)?);
            }
            return follow::report(engine, army, &id, true, true).await;
        }
        BoardCommand::Enlist { board_id, handle, route, role, worktree, brief } => {
            let id = find_board(store, &board_id, here)?;
            let request = EnlistAgentRequest {
                handle,
                role,
                department: None,
                route: who(&engine.config, &army, &route)?,
                model_override: None,
                system_prompt: None,
                working_dir: folder,
                use_worktree: worktree.then_some(true),
                initial_brief: brief,
            };
            if request.initial_brief.as_deref().is_some_and(|b| !b.trim().is_empty()) {
                return follow::board(engine, army, false, Some(&id), |b| b.enlist_agent(&id, request).map(|_| id.clone())).await;
            }
            let agent = boards.enlist_agent(&id, request)?;
            print::line(format!("{} joined as {}, through {}.", agent.handle, agent.role, agent.route));
        }
        BoardCommand::Post { board_id, content, sender, wait: _, json } => {
            let id = find_board(store, &board_id, here)?;
            let message = PostBoardMessageRequest { sender, sender_kind: "human".into(), content };
            return follow::board(engine, army, json, Some(&id), |b| b.post_message(&id, message).map(|_| id.clone())).await;
        }
        BoardCommand::Graph { board, json } => {
            let board = board.map(|b| find_board(store, &b, here)).transpose()?;
            let graph = boards.graph(board.as_deref())?;
            if json {
                return print::json(&graph);
            }
            print_graph(&graph);
        }
        BoardCommand::Pause { board_id } => {
            let board = boards.pause_board(&find_board(store, &board_id, here)?)?;
            print::line(format!("{} is halted.", board.name));
        }
        BoardCommand::Resume { board_id } => {
            let board = boards.resume_board(&find_board(store, &board_id, here)?)?;
            print::line(format!("{} is ready again.", board.name));
        }
        BoardCommand::Stop { board_id } => {
            let board = boards.stop_board(&find_board(store, &board_id, here)?)?;
            print::line(format!("{} is dismissed.", board.name));
        }
        BoardCommand::Watch { .. } => unreachable!("the interface is opened before this"),
    }
    Ok(ExitCode::SUCCESS)
}

/// Find a board by the beginning of its id, or the latest one of the project a folder is in.
pub fn find_board(store: &Store, id: &str, folder: &Path) -> Result<String> {
    if id != "last" {
        return Ok(store.resolve_board(id)?);
    }
    let all = store.list_board_campaigns(usize::MAX)?;
    match super::latest_here(&all, folder) {
        Some(board) => Ok(board.id.clone()),
        None if all.is_empty() => bail!("there are no boards yet"),
        None => bail!("there are no boards in this project yet. `legatus board list` lists those from elsewhere"),
    }
}

/// The provider or route behind a name: that of a cohort, as `--with` takes it, or one from
/// the settings.
fn who(config: &LegatusConfig, army: &Army, name: &str) -> Result<String> {
    if config.routes.contains_key(name)
        || name.split(['>', ',']).all(|part| config.providers.get(part.trim()).is_some_and(|p| p.enabled))
    {
        return Ok(name.to_string());
    }
    if let Some(cohort) = army.find(name) {
        return Ok(cohort.provider.clone());
    }
    let known: Vec<&str> = army.cohorts.iter().map(|c| c.id.as_str()).collect();
    bail!("there is no cohort {name}. There are: {}", known.join(", "))
}

/// `architect:antigravity:architect,backend:codex`
fn roster(
    config: &LegatusConfig,
    army: &Army,
    agents: Option<&str>,
    folder: Option<&str>,
    worktree: bool,
) -> Result<Vec<EnlistAgentRequest>> {
    let entries = agents.unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty());
    entries
        .map(|entry| {
            let mut parts = entry.splitn(3, ':').map(str::trim);
            let handle = parts.next().unwrap_or_default();
            let route = parts.next().filter(|p| !p.is_empty()).unwrap_or("cli-legion");
            let role = parts.next().filter(|p| !p.is_empty()).unwrap_or(handle);
            Ok(EnlistAgentRequest {
                handle: handle.to_string(),
                role: role.to_string(),
                department: None,
                route: who(config, army, route)?,
                model_override: None,
                system_prompt: None,
                working_dir: folder.map(String::from),
                use_worktree: worktree.then_some(true),
                initial_brief: None,
            })
        })
        .collect()
}

fn print_graph(graph: &SwarmGraph) {
    let pen = Pen::stdout();
    let mut out = BufWriter::new(std::io::stdout().lock());
    let totals = &graph.totals;
    let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let summary = format!(
        "{}, {}, {} at work, {}",
        count(totals.total_boards as u64, "board"),
        count(totals.total_agents as u64, "agent"),
        totals.working_agents,
        count(totals.total_messages, "message")
    );
    let _ = writeln!(out, "{}", pen.write(&Line::from(Span::styled(summary, theme::fg(theme::DIM)))));
    let mut edges: Vec<_> = graph.edges.iter().collect();
    edges.sort_by_key(|e| std::cmp::Reverse(e.weight));
    for edge in edges.iter().take(40) {
        let _ = writeln!(out, "{:>5}  {} → {}", edge.weight, edge.source, edge.target);
    }
    let _ = out.flush();
}
