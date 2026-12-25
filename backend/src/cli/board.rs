//! Campaigns in open order, for scripts: agents stay on a board, sleep until somebody
//! names them, and talk to each other. Agents work for as long as the command that woke
//! them runs, so every command that wakes one waits until all is quiet again.

use super::follow;
use super::print::{self, Pen};
use crate::army::Army;
use crate::models::{CreateBoardRequest, EnlistAgentRequest, PostBoardMessageRequest, SwarmGraph};
use crate::orchestrator::OrchestratorEngine;
use crate::tui::theme;
use anyhow::Result;
use clap::Subcommand;
use ratatui::text::{Line, Span};
use std::process::ExitCode;
use std::sync::Arc;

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
        /// Who takes part: `name:provider` or `name:provider:role`, separated by commas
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
        /// Its provider or route, as named in the settings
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

pub async fn run(
    engine: &OrchestratorEngine,
    army: Arc<Army>,
    action: BoardCommand,
    folder: Option<String>,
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
                working_dir: folder.clone(),
                max_concurrency: concurrency,
                max_messages: None,
                max_hops: Some(max_hops),
                max_budget_usd: None,
                agents: roster(agents.as_deref(), folder.as_deref(), worktree),
                initial_message: message,
            };
            if request.initial_message.is_some() {
                return follow::board(engine, army, json, None, |b| Ok(b.create_board(request)?.board.id)).await;
            }
            let detail = boards.create_board(request)?;
            if json {
                return print::json(&detail);
            }
            println!("{}", detail.board.id);
        }
        BoardCommand::List { limit, json } => {
            if json {
                return print::json(&store.list_boards(limit, 0)?);
            }
            let all = store.list_campaigns(10_000)?;
            print::campaigns(&all.into_iter().filter(|c| c.is_board).take(limit).collect::<Vec<_>>());
        }
        BoardCommand::Inspect { board_id, json } => {
            let id = store.resolve_board(&board_id)?;
            if json {
                return print::json(&store.get_board_detail(&id)?);
            }
            return follow::report(engine, army, &id, true, true).await;
        }
        BoardCommand::Enlist { board_id, handle, route, role, worktree, brief } => {
            let id = store.resolve_board(&board_id)?;
            let request = EnlistAgentRequest {
                handle,
                role,
                department: None,
                route,
                model_override: None,
                system_prompt: None,
                working_dir: folder,
                use_worktree: worktree.then_some(true),
                initial_brief: brief,
            };
            if request.initial_brief.is_some() {
                return follow::board(engine, army, false, Some(&id), |b| b.enlist_agent(&id, request).map(|_| id.clone())).await;
            }
            let agent = boards.enlist_agent(&id, request)?;
            println!("{} joined as {}, through {}.", agent.handle, agent.role, agent.route);
        }
        BoardCommand::Post { board_id, content, sender, wait: _, json } => {
            let id = store.resolve_board(&board_id)?;
            let message = PostBoardMessageRequest { sender, sender_kind: "human".into(), content };
            return follow::board(engine, army, json, Some(&id), |b| b.post_message(&id, message).map(|_| id.clone())).await;
        }
        BoardCommand::Graph { board, json } => {
            let board = board.map(|b| store.resolve_board(&b)).transpose()?;
            let graph = boards.graph(board.as_deref())?;
            if json {
                return print::json(&graph);
            }
            print_graph(&graph);
        }
        BoardCommand::Pause { board_id } => {
            let board = boards.pause_board(&store.resolve_board(&board_id)?)?;
            println!("{} is halted.", board.name);
        }
        BoardCommand::Resume { board_id } => {
            let board = boards.resume_board(&store.resolve_board(&board_id)?)?;
            println!("{} is ready again.", board.name);
        }
        BoardCommand::Stop { board_id } => {
            let board = boards.stop_board(&store.resolve_board(&board_id)?)?;
            println!("{} is dismissed.", board.name);
        }
        BoardCommand::Watch { .. } => unreachable!("the interface is opened before this"),
    }
    Ok(ExitCode::SUCCESS)
}

/// `architect:agy-cli:architect,backend:codex-cli`
fn roster(agents: Option<&str>, folder: Option<&str>, worktree: bool) -> Vec<EnlistAgentRequest> {
    let entries = agents.unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty());
    entries
        .map(|entry| {
            let mut parts = entry.splitn(3, ':').map(str::trim);
            let handle = parts.next().unwrap_or_default();
            let route = parts.next().filter(|p| !p.is_empty()).unwrap_or("cli-legion");
            let role = parts.next().filter(|p| !p.is_empty()).unwrap_or(handle);
            EnlistAgentRequest {
                handle: handle.to_string(),
                role: role.to_string(),
                department: None,
                route: route.to_string(),
                model_override: None,
                system_prompt: None,
                working_dir: folder.map(String::from),
                use_worktree: worktree.then_some(true),
                initial_brief: None,
            }
        })
        .collect()
}

fn print_graph(graph: &SwarmGraph) {
    let pen = Pen::stdout();
    let totals = &graph.totals;
    let quiet = |text: String| println!("{}", pen.write(&Line::from(Span::styled(text, theme::fg(theme::DIM)))));
    let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    quiet(format!(
        "{}, {}, {} at work, {}",
        count(totals.total_boards as u64, "board"),
        count(totals.total_agents as u64, "agent"),
        totals.working_agents,
        count(totals.total_messages, "message")
    ));
    let mut edges: Vec<_> = graph.edges.iter().collect();
    edges.sort_by_key(|e| std::cmp::Reverse(e.weight));
    for edge in edges.iter().take(40) {
        println!("{:>5}  {} → {}", edge.weight, edge.source, edge.target);
    }
}
