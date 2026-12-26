//! The interface in the terminal.
//!
//! One thread waits for keys, one draws, and everything that takes time happens on the
//! runtime. The thread that draws sleeps until there is a reason to draw.

mod app;
mod draw;
mod editor;
pub(crate) mod feed;
mod legion;
pub(crate) mod model;
pub(crate) mod motion;
mod scroll;
mod terminal;
#[cfg(test)]
mod tests;
mod text;
pub(crate) mod theme;

pub(crate) use app::is_running;
pub(crate) use draw::{log_entry, short_path};
pub(crate) use model::readable_error;
pub(crate) use motion::{age, amount, duration};
pub(crate) use text::{fit, markdown, width, without_directives};
pub(crate) use theme::cohort as cohort_color;

use crate::army::Army;
use crate::orchestrator::OrchestratorEngine;
use app::{Action, App};
use feed::{Feed, Msg};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use terminal::{Gate, Screen};

/// How to start.
pub struct Start {
    /// Where orders are carried out.
    pub folder: PathBuf,
    /// A campaign to open at once, and whether it is a board.
    pub open: Option<(String, bool)>,
    /// An order to begin with. It waits in the order box.
    pub order: Option<String>,
    /// Agents are simulated.
    pub drill: bool,
}

/// Show the interface until you leave it. Afterwards nothing is running any more.
pub async fn run(engine: OrchestratorEngine, start: Start) -> anyhow::Result<()> {
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        anyhow::bail!("this needs a terminal. In a script, use `legatus order \"…\"` instead");
    }
    let (tx, rx) = mpsc::channel();
    let statuses: Vec<_> = engine.router.provider_statuses().into_iter().map(|s| s.status).collect();
    let army = Arc::new(Army::muster(&engine.config, &statuses));
    let feed = Feed::start(engine.clone(), army, tx.clone(), tokio::runtime::Handle::current());
    feed.watch_records();
    let gate = Gate::default();
    listen_for_the_end(tx.clone(), gate.clone());

    let done = tokio::task::spawn_blocking(move || {
        let mut app = App::new(feed, start.folder, start.order, start.drill);
        if let Some((id, is_board)) = start.open {
            app.open(id, is_board);
        }
        show(app, rx, tx, gate)
    });
    let result = done.await;
    engine.shutdown().await;
    result?
}

/// Closing the window, or being told to stop, ends Legatus as quitting does.
fn listen_for_the_end(tx: Sender<Msg>, gate: Gate) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        for kind in [SignalKind::terminate(), SignalKind::hangup(), SignalKind::interrupt()] {
            let (tx, gate) = (tx.clone(), gate.clone());
            let Ok(mut signals) = signal(kind) else { continue };
            tokio::spawn(async move {
                while signals.recv().await.is_some() {
                    // While another program has the terminal, Ctrl+C is meant for that one.
                    if (kind != SignalKind::interrupt() || !gate.suppresses_interrupt()) && tx.send(Msg::HangUp).is_err() {
                        return;
                    }
                }
            });
        }
    }
    #[cfg(not(unix))]
    let _ = (tx, gate);
}

/// The least time between two frames when a lot is happening at once.
const REST: Duration = Duration::from_millis(16);

fn show(mut app: App, rx: Receiver<Msg>, tx: Sender<Msg>, gate: Gate) -> anyhow::Result<()> {
    struct CloseGate(Gate);
    impl Drop for CloseGate {
        fn drop(&mut self) {
            self.0.close();
        }
    }
    let _close = CloseGate(gate.clone());
    let mut screen = Screen::open()?;
    terminal::listen(tx, gate.clone());
    loop {
        app.tick(Instant::now());
        screen.draw(&mut app)?;
        let drawn = Instant::now();

        let first = match app.next_frame() {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            },
            None => match rx.recv() {
                Ok(msg) => msg,
                Err(_) => return Ok(()),
            },
        };
        // Keys are answered at once. News from agents can share a frame.
        let mut hurry = matches!(first, Msg::Input(_));
        app.handle(first);
        while drawn.elapsed() < REST * 3 {
            let wait = if hurry { Duration::ZERO } else { REST.saturating_sub(drawn.elapsed()) };
            let Ok(msg) = rx.recv_timeout(wait) else { break };
            hurry |= matches!(msg, Msg::Input(_));
            app.handle(msg);
        }

        for action in std::mem::take(&mut app.actions) {
            match action {
                Action::Quit => return Ok(()),
                Action::Copy(text) => screen.copy(&text)?,
                Action::Notify(text) => screen.notify(&text)?,
                Action::Suspend => {
                    screen.lend(&gate, terminal::suspend)?;
                    app.returned(None);
                }
                Action::TakeOver { name, program, args, folder } => {
                    let failed = screen.lend(&gate, || terminal::hand_over(&program, &args, folder.as_deref()))?;
                    app.returned(Some((name, failed)));
                }
            }
        }
    }
}
