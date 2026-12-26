//! Follow a campaign in the ordinary terminal. What happens is written line by line to
//! standard error, and the result to standard output, so it can be sent on to a file.

use super::print::{self, Pen};
use crate::army::Army;
use crate::board::BoardEngine;
use crate::models::{CreateMissionRequest, MissionStatus, SwarmEventKind};
use crate::orchestrator::OrchestratorEngine;
use crate::tui::feed::{Feed, Msg};
use crate::tui::model::{Campaign, Entry, Phase};
use crate::tui::{amount, duration, fit, log_entry, motion, theme};
use anyhow::Result;
use ratatui::text::{Line, Span};
use std::io::Write;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Send out an order, and follow it to its end.
pub async fn mission(
    engine: &OrchestratorEngine,
    army: Arc<Army>,
    request: CreateMissionRequest,
    json: bool,
) -> Result<ExitCode> {
    // Scripts only need the final snapshot. Following the live log also reads back
    // all tasks and events twice and queues work for every streamed token.
    if json {
        let detail = engine.run_mission_blocking(request).await?;
        let _ = print::json(&detail)?;
        return Ok(if detail.mission.status == MissionStatus::Completed {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    let (tx, rx) = channel();
    let feed = Feed::start(engine.clone(), army, tx, tokio::runtime::Handle::current());
    let (mission, handle) = engine.submit_mission(request)?;
    let follower = Follower::new(feed, rx, mission.id, false, false);
    let follow_task = tokio::task::spawn_blocking(move || follower.run());
    let _ = handle.await;
    let ended = follow_task.await??;
    Ok(if ended == Phase::Done { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Do something on a board that wakes agents, and follow them until all is quiet. What was
/// said on it `before` is not told again.
pub async fn board(
    engine: &OrchestratorEngine,
    army: Arc<Army>,
    json: bool,
    before: Option<&str>,
    wake: impl FnOnce(&BoardEngine) -> crate::error::Result<String>,
) -> Result<ExitCode> {
    let (tx, rx) = channel();
    let feed = Feed::start(engine.clone(), army, tx, tokio::runtime::Handle::current());
    let told = before.map(|id| feed.read(id, true)).transpose()?.map_or(0, |c| c.log.len());
    let id = wake(&engine.boards)?;
    let current = feed.read(&id, true)?;
    let replied = current.log.iter().skip(told).any(|l| !matches!(l.entry, Entry::Order(_)));
    if !engine.boards.is_board_idle(&id) || replied {
        let mut follower = Follower::new(feed, rx, id.clone(), true, json);
        follower.printed = told;
        tokio::task::spawn_blocking(move || follower.run()).await??;
    } else if !json {
        eprintln!("Nobody woke up. Name an agent with @, or everyone with @all.");
    }
    if json {
        let _ = print::json(&engine.store.get_board_detail(&id)?)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Print a campaign that is over, or how far it has come.
pub async fn report(
    engine: &OrchestratorEngine,
    army: Arc<Army>,
    id: &str,
    is_board: bool,
    full: bool,
) -> Result<ExitCode> {
    let pen = Pen::stdout();
    let (title, busy, result) = if full || is_board {
        let (tx, _rx) = channel();
        let feed = Feed::start(engine.clone(), army.clone(), tx, tokio::runtime::Handle::current());
        let campaign = feed.read(id, is_board)?;
        if full {
            for entry in 0..campaign.log.len() {
                write_block(&campaign, &army, entry, pen, &mut std::io::stdout())?;
            }
            return Ok(ExitCode::SUCCESS);
        }
        let busy = campaign.is_busy();
        let reply = campaign.log.into_iter().rev().find_map(|l| match l.entry {
            Entry::Dispatch { text, ok: true, .. } => Some(text),
            _ => None,
        });
        (campaign.title, busy, reply)
    } else {
        // A failed, recalled or unfinished follow-up has no report of its own.
        // Searching the entire log would return an earlier order's answer.
        let latest_id = engine.store.latest_campaign_mission_id(id)?;
        let latest = engine.store.get_mission(&latest_id)?;
        let report = latest.final_output
            .filter(|_| latest.status == MissionStatus::Completed)
            .map(|text| crate::tui::without_directives(&text));
        (latest.title, !latest.status.is_terminal(), report)
    };
    match result {
        Some(text) => write_result(&text, pen)?,
        None if busy => println!("{title} is still running."),
        None => println!("{title} has no report. `legatus report {} --full` shows what happened.", print::short_id(id)),
    }
    Ok(ExitCode::SUCCESS)
}

/// Markdown stays Markdown for a file. In a terminal it is laid out.
fn write_result(text: &str, pen: Pen) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    if !pen.is_terminal() {
        return writeln!(out, "{}", text.trim_end());
    }
    for line in crate::tui::markdown(text, print::columns(), theme::fg(theme::TEXT)) {
        writeln!(out, "{}", pen.write(&line))?;
    }
    Ok(())
}

fn write_block(campaign: &Campaign, army: &Army, entry: usize, pen: Pen, out: &mut impl Write) -> std::io::Result<()> {
    for line in log_entry(campaign, army, entry, print::columns()) {
        writeln!(out, "{}", pen.write(&line))?;
    }
    out.flush()
}

struct Follower {
    feed: Feed,
    rx: Receiver<Msg>,
    id: String,
    is_board: bool,
    quiet: bool,
    pen: Pen,
    started: Instant,
    printed: usize,
}

impl Follower {
    fn new(feed: Feed, rx: Receiver<Msg>, id: String, is_board: bool, quiet: bool) -> Self {
        Self { feed, rx, id, is_board, quiet, pen: Pen::stderr(), started: Instant::now(), printed: 0 }
    }

    fn run(mut self) -> Result<Phase> {
        let mut campaign = self.feed.read(&self.id, self.is_board)?;
        self.print(&campaign)?;
        while !self.is_over(&campaign) {
            // The line at the end keeps moving, so nobody wonders whether it hangs.
            let wait = if self.pen.is_terminal() && !self.quiet { 90 } else { 1_000 };
            match self.rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(Msg::Event(event)) => {
                    let (event, extra) = *event;
                    if campaign.covers(&event) && !campaign.knows(&event) {
                        campaign.apply(&event, &extra);
                    }
                    if event.kind != SwarmEventKind::AgentChunk {
                        self.print(&campaign)?;
                    }
                }
                Ok(Msg::Missed) => campaign = self.feed.read(&self.id, self.is_board)?,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.status(&campaign);
        }
        // Read it once more: the last words may have come in while we were leaving.
        campaign = self.feed.read(&self.id, self.is_board)?;
        self.print(&campaign)?;
        self.farewell(&campaign);
        Ok(campaign.phase)
    }

    fn is_over(&self, campaign: &Campaign) -> bool {
        if self.is_board {
            return self.feed.engine.boards.is_board_idle(&self.id);
        }
        !campaign.phase.is_open()
    }

    fn print(&mut self, campaign: &Campaign) -> std::io::Result<()> {
        if self.quiet || self.printed >= campaign.log.len() {
            return Ok(());
        }
        print::clear_status();
        for entry in self.printed..campaign.log.len() {
            let result = match &campaign.log[entry].entry {
                Entry::Report { text, .. } => Some(text),
                Entry::Dispatch { text, .. } if self.is_board => Some(text),
                _ => None,
            };
            let out = Pen::stdout();
            match result {
                // Both outputs go to the same place, so it reads as one.
                Some(_) if out.is_terminal() => {
                    write_block(campaign, &self.feed.army, entry, out, &mut std::io::stdout())?;
                }
                Some(text) => write_result(text, out)?,
                None => write_block(campaign, &self.feed.army, entry, self.pen, &mut std::io::stderr())?,
            }
        }
        self.printed = campaign.log.len();
        Ok(())
    }

    /// One line that is written over again and again.
    fn status(&self, campaign: &Campaign) {
        if self.quiet || !self.pen.is_terminal() {
            return;
        }
        let clock = self.started.elapsed();
        let names: Vec<&str> =
            campaign.agents.iter().filter(|a| a.state.is_busy() && !a.commands).map(|a| a.name.as_str()).collect();
        let doing = match campaign.phase {
            Phase::Planning => "planning".to_string(),
            Phase::Reporting => "writing the report".to_string(),
            _ if names.is_empty() => "waiting".to_string(),
            _ => names.join(", "),
        };
        let time = duration(clock.as_secs());
        let line = Line::from(vec![
            Span::styled(format!("{} ", motion::tent(clock.as_secs_f32(), 0)), theme::fg(theme::RED)),
            Span::raw(fit(&doing, print::columns().saturating_sub(12))),
            Span::styled(format!("  {time}"), theme::fg(theme::DIM)),
        ]);
        eprint!("\r\x1b[2K{}", self.pen.write(&line));
        let _ = std::io::stderr().flush();
    }

    fn farewell(&self, campaign: &Campaign) {
        if self.quiet {
            return;
        }
        print::clear_status();
        let usage = campaign.usage();
        let mut facts = vec![duration(self.started.elapsed().as_secs())];
        let tokens = usage.input_tokens + usage.output_tokens;
        if tokens > 0 {
            facts.push(format!("{} tokens", amount(tokens)));
        }
        facts.push(format!("legatus open {}", print::short_id(&campaign.id)));
        let line = Line::from(Span::styled(facts.join(" · "), theme::fg(theme::DIM)));
        eprintln!("{}", self.pen.write(&line));
    }
}
