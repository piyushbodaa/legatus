//! Follow a campaign in the ordinary terminal. What happens is written line by line to
//! standard error, and the result to standard output, so it can be sent on to a file.

use super::print::{self, Pen};
use crate::army::Army;
use crate::board::BoardEngine;
use crate::models::{CreateMissionRequest, MissionStatus, SwarmEventKind};
use crate::orchestrator::OrchestratorEngine;
use crate::store::Store;
use crate::tui::feed::{self, Feed, Msg};
use crate::tui::model::{Campaign, Entry, Phase, Tone};
use crate::tui::{amount, duration, fit, log_entry, motion, theme};
use anyhow::Result;
use ratatui::text::{Line, Span};
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// There is a result, but some of the work was not done. 2 stands for a wrong command line.
const PARTLY: u8 = 3;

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
        return Ok(match detail.mission.status {
            MissionStatus::Completed => ExitCode::SUCCESS,
            MissionStatus::Partial => PARTLY.into(),
            _ => ExitCode::FAILURE,
        });
    }
    let (tx, rx) = channel();
    let feed = Feed::start(engine.clone(), army, tx, tokio::runtime::Handle::current());
    let (mission, handle) = engine.submit_mission(request)?;
    let follower = Follower::new(feed, rx, mission.id, false, false);
    let follow_task = tokio::task::spawn_blocking(move || follower.run());
    let _ = handle.await;
    let ended = follow_task.await??;
    Ok(match ended {
        Phase::Done => ExitCode::SUCCESS,
        Phase::Partial => PARTLY.into(),
        _ => ExitCode::FAILURE,
    })
}

/// How a board has ended: well, unless somebody could not finish.
fn verdict(campaign: &Campaign, told: usize) -> ExitCode {
    let news = || campaign.log.iter().skip(told);
    let failed = news().any(|l| matches!(l.entry, Entry::Note(Tone::Bad, _)));
    let answered = news().any(|l| matches!(l.entry, Entry::Dispatch { ok: true, .. }));
    match (failed, answered) {
        (false, _) => ExitCode::SUCCESS,
        (true, true) => PARTLY.into(),
        (true, false) => ExitCode::FAILURE,
    }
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
    // JSON callers only need the final settled board snapshot; wait directly on the
    // BoardEngine's idle Notify with zero Feed/Follower overhead or polling sleeps.
    if json {
        let read = |id: &str| feed::read_campaign_for_report(&engine.store, army.clone(), id, true);
        let told = before.map(read).transpose()?.map_or(0, |c| c.log.len());
        let id = wake(&engine.boards)?;
        engine.boards.wait_idle(&id).await;
        let _ = print::json(&engine.store.get_board_detail(&id)?)?;
        return Ok(verdict(&read(&id)?, told));
    }

    let (tx, rx) = channel();
    let feed = Feed::start(engine.clone(), army, tx, tokio::runtime::Handle::current());
    let told = before
        .map(|id| feed.read(id, true))
        .transpose()?
        .map_or(0, |c| c.log.len());
    let feed_again = feed.clone();
    let id = wake(&engine.boards)?;
    let current = feed.read(&id, true)?;
    let replied = current
        .log
        .iter()
        .skip(told)
        .any(|l| !matches!(l.entry, Entry::Order(_)));
    if !engine.boards.is_board_idle(&id) || replied {
        let mut follower = Follower::new(feed, rx, id.clone(), true, false);
        follower.printed = told;
        tokio::task::spawn_blocking(move || follower.run()).await??;
    } else {
        eprintln!("Nobody woke up. Name an agent with @, or everyone with @all.");
    }
    Ok(verdict(&feed_again.read(&id, true)?, told))
}

/// Print a campaign that is over, or how far it has come (synchronous fast path).
pub fn report_sync(
    store: &Store,
    army: Arc<Army>,
    id: &str,
    is_board: bool,
    full: bool,
) -> Result<ExitCode> {
    let pen = Pen::stdout();
    let cols = print::columns();
    let (title, busy, result) = if full || is_board {
        let campaign = feed::read_campaign_for_report(store, army.clone(), id, is_board)?;
        if full {
            let mut out = BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
            for entry in 0..campaign.log.len() {
                write_block(&campaign, &army, entry, pen, cols, &mut out)?;
            }
            out.flush()?;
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
        let latest_id = store.latest_campaign_mission_id(id)?;
        let latest = store.get_mission(&latest_id)?;
        let report = latest
            .final_output
            .filter(|_| matches!(latest.status, MissionStatus::Completed | MissionStatus::Partial))
            .map(|text| crate::tui::without_directives(&text));
        if latest.status == MissionStatus::Partial {
            eprintln!("Partly done. {}", latest.error.unwrap_or_default());
        }
        (latest.title, !latest.status.is_terminal(), report)
    };
    match result {
        Some(text) => write_result(&text, pen, cols)?,
        None if busy => print::line(format!("{title} is still running.")),
        None => print::line(format!(
            "{title} has no report. `legatus report {} --full` shows what happened.",
            print::short_id(id)
        )),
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
    report_sync(&engine.store, army, id, is_board, full)
}

/// Markdown stays Markdown for a file. In a terminal it is laid out.
fn write_result(text: &str, pen: Pen, cols: usize) -> std::io::Result<()> {
    let mut out = BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
    if !pen.is_terminal() {
        writeln!(out, "{}", text.trim_end())?;
        return out.flush();
    }
    for line in crate::tui::markdown(text, cols, theme::fg(theme::TEXT)) {
        writeln!(out, "{}", pen.write(&line))?;
    }
    out.flush()
}

fn write_block(
    campaign: &Campaign,
    army: &Army,
    entry: usize,
    pen: Pen,
    cols: usize,
    out: &mut impl Write,
) -> std::io::Result<()> {
    for line in log_entry(campaign, army, entry, cols) {
        writeln!(out, "{}", pen.write(&line))?;
    }
    Ok(())
}

struct Follower {
    feed: Feed,
    rx: Receiver<Msg>,
    id: String,
    is_board: bool,
    quiet: bool,
    pen: Pen,
    out_pen: Pen,
    started: Instant,
    last_status: Instant,
    printed: usize,
}

impl Follower {
    fn new(feed: Feed, rx: Receiver<Msg>, id: String, is_board: bool, quiet: bool) -> Self {
        let now = Instant::now();
        Self {
            feed,
            rx,
            id,
            is_board,
            quiet,
            pen: Pen::stderr(),
            out_pen: Pen::stdout(),
            started: now,
            last_status: now - Duration::from_secs(1),
            printed: 0,
        }
    }

    fn run(mut self) -> Result<Phase> {
        let mut campaign = self.feed.read(&self.id, self.is_board)?;
        self.print(&campaign)?;
        while !self.is_over(&campaign) {
            // The line at the end keeps moving, so nobody wonders whether it hangs.
            let wait = if self.pen.is_terminal() && !self.quiet {
                90
            } else if self.is_board {
                50
            } else {
                250
            };
            match self.rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(first) => {
                    let mut should_print = false;
                    let mut handle_msg = |msg: Msg, campaign: &mut Campaign| -> Result<()> {
                        match msg {
                            Msg::Event(event) => {
                                let (event, extra) = *event;
                                if campaign.covers(&event) && !campaign.knows(&event) {
                                    campaign.apply(&event, &extra);
                                }
                                if event.kind != SwarmEventKind::AgentChunk {
                                    should_print = true;
                                }
                            }
                            Msg::Missed => {
                                *campaign = self.feed.read(&self.id, self.is_board)?;
                                should_print = true;
                            }
                            _ => {}
                        }
                        Ok(())
                    };
                    handle_msg(first, &mut campaign)?;
                    // Drain any already-queued events before formatting/flushing output.
                    while let Ok(more) = self.rx.try_recv() {
                        handle_msg(more, &mut campaign)?;
                    }
                    if should_print {
                        self.print(&campaign)?;
                    }
                }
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
        let out_pen = self.out_pen;
        // Asked each time, because the window can change its size.
        let cols = print::columns();
        let mut stderr = BufWriter::new(std::io::stderr().lock());
        let mut wrote_stderr = false;
        for entry in self.printed..campaign.log.len() {
            let result = match &campaign.log[entry].entry {
                Entry::Report { text, .. } => Some(text),
                Entry::Dispatch { text, .. } if self.is_board => Some(text),
                _ => None,
            };
            match result {
                // Both outputs go to the same place, so it reads as one.
                Some(_) if out_pen.is_terminal() => {
                    if wrote_stderr {
                        stderr.flush()?;
                        wrote_stderr = false;
                    }
                    let mut stdout = BufWriter::new(std::io::stdout().lock());
                    write_block(campaign, &self.feed.army, entry, out_pen, cols, &mut stdout)?;
                    stdout.flush()?;
                }
                Some(text) => {
                    if wrote_stderr {
                        stderr.flush()?;
                        wrote_stderr = false;
                    }
                    write_result(text, out_pen, cols)?;
                }
                None => {
                    write_block(campaign, &self.feed.army, entry, self.pen, cols, &mut stderr)?;
                    wrote_stderr = true;
                }
            }
        }
        if wrote_stderr {
            stderr.flush()?;
        }
        self.printed = campaign.log.len();
        Ok(())
    }

    /// One line that is written over again and again, throttled so token bursts do not
    /// trigger redundant terminal ioctls or flushes.
    fn status(&mut self, campaign: &Campaign) {
        if self.quiet || !self.pen.is_terminal() {
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.last_status) < Duration::from_millis(80) {
            return;
        }
        self.last_status = now;
        let clock = self.started.elapsed();
        let names: Vec<&str> = campaign
            .agents
            .iter()
            .filter(|a| a.state.is_busy() && !a.commands)
            .map(|a| a.name.as_str())
            .collect();
        let doing = match campaign.phase {
            Phase::Planning => "planning".to_string(),
            Phase::Reporting => "writing the report".to_string(),
            _ if names.is_empty() => "waiting".to_string(),
            _ => names.join(", "),
        };
        let time = duration(clock.as_secs());
        let line = Line::from(vec![
            Span::styled(
                format!("{} ", motion::tent(clock.as_secs_f32(), 0)),
                theme::fg(theme::RED),
            ),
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
        // Nobody has to be listening any more.
        let _ = writeln!(std::io::stderr(), "{}", self.pen.write(&line));
    }
}
