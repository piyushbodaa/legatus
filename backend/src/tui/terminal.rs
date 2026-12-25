//! The terminal itself: taking it over, giving it back, and lending it to other programs.

use crate::tui::app::App;
use crate::tui::draw;
use crate::tui::feed::Msg;
use crate::tui::theme::Depth;
use crossterm::cursor::Show;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, Event,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::style::Print;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use parking_lot::{Condvar, Mutex};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::{self, BufWriter, Stdout, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// Presses and the wheel. Reports of every movement would only keep Legatus awake.
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1000l";
/// Remember the title of the window, and put it back.
const TITLE_KEEP: &str = "\x1b[22;2t";
const TITLE_BACK: &str = "\x1b[23;2t";

pub struct Screen {
    terminal: Terminal<CrosstermBackend<BufWriter<Stdout>>>,
    depth: Depth,
    title: String,
    active: Arc<AtomicBool>,
}

impl Screen {
    pub fn open() -> io::Result<Self> {
        let active = Arc::new(AtomicBool::new(true));
        // Whatever goes wrong on this thread while the screen is open, the terminal is usable when it is reported.
        let (before, thread, flag) = (std::panic::take_hook(), std::thread::current().id(), active.clone());
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == thread && flag.load(Ordering::Relaxed) {
                let _ = give_back();
            }
            before(info);
        }));
        let out = BufWriter::with_capacity(1 << 16, io::stdout());
        let screen = Self {
            terminal: Terminal::new(CrosstermBackend::new(out))?,
            depth: Depth::detect(),
            title: String::new(),
            active,
        };
        if let Err(err) = take() {
            screen.active.store(false, Ordering::Relaxed);
            return Err(err);
        }
        Ok(screen)
    }

    pub fn draw(&mut self, app: &mut App) -> io::Result<()> {
        queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        let title = app.window_title();
        if title != self.title {
            let safe: String = title.chars().filter(|c| !c.is_control()).collect();
            queue!(self.terminal.backend_mut(), Print(format!("\x1b]2;{safe}\x07")))?;
            self.title = title;
        }
        let depth = self.depth;
        self.terminal.draw(|frame| {
            let cursor = draw::draw(app, frame.area(), frame.buffer_mut());
            depth.settle(frame.buffer_mut());
            if let Some(place) = cursor {
                frame.set_cursor_position(place);
            }
        })?;
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)
    }

    /// Put text on the clipboard, also through SSH.
    pub fn copy(&mut self, text: &str) -> io::Result<()> {
        self.send(&format!("\x1b]52;c;{}\x07", base64(text.as_bytes())))
    }

    /// Call you back to this window.
    pub fn notify(&mut self, text: &str) -> io::Result<()> {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.send(&format!("\x1b]9;Legatus: {text}\x07\x07"))
    }

    fn send(&mut self, codes: &str) -> io::Result<()> {
        let out = self.terminal.backend_mut();
        out.write_all(codes.as_bytes())?;
        Write::flush(out)
    }

    /// Let something else use the terminal for a while.
    pub fn lend<T>(&mut self, gate: &Gate, use_it: impl FnOnce() -> T) -> io::Result<T> {
        struct Reopen<'a>(&'a Gate);
        impl Drop for Reopen<'_> {
            fn drop(&mut self) {
                self.0.open();
            }
        }
        gate.shut();
        let _reopen = Reopen(gate);
        give_back()?;
        let result = use_it();
        take()?;
        self.title.clear();
        self.terminal.clear()?;
        Ok(result)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
        let _ = give_back();
    }
}

fn take() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(
        io::stdout(),
        Print(TITLE_KEEP),
        EnterAlternateScreen,
        Print(MOUSE_ON),
        EnableBracketedPaste,
        EnableFocusChange,
        // Tells Shift+Enter from Enter. Terminals that do not know it ignore it.
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )
}

fn give_back() -> io::Result<()> {
    let res = execute!(
        io::stdout(),
        EndSynchronizedUpdate,
        PopKeyboardEnhancementFlags,
        DisableFocusChange,
        DisableBracketedPaste,
        Print(MOUSE_OFF),
        LeaveAlternateScreen,
        Print(TITLE_BACK),
        Show
    );
    let raw = disable_raw_mode();
    res.and(raw)
}

/// Run another program in this terminal until it ends. Returns what went wrong.
pub fn hand_over(program: &str, args: &[String], folder: Option<&str>) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    if let Some(folder) = folder.filter(|f| std::path::Path::new(f).is_dir()) {
        command.current_dir(folder);
    }
    match command.status() {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("exited with {status}")),
        Err(e) => Some(e.to_string()),
    }
}

/// Ctrl+Z: back to the shell, until `fg`.
pub fn suspend() {
    #[cfg(unix)]
    // SAFETY: raising a signal has no memory effects. The process stops here, and goes on
    // from here when the shell continues it.
    unsafe {
        libc::raise(libc::SIGTSTP);
    }
}

/// Keeps the thread that reads keys from taking those meant for another program.
#[derive(Clone, Default)]
pub struct Gate(Arc<(Mutex<GateState>, Condvar)>);

#[derive(Default)]
struct GateState {
    shut: bool,
    waiting: bool,
    closed: bool,
    /// Brief grace period after reopening so a Ctrl+C meant for the child does not quit Legatus.
    suppress_until: Option<Instant>,
}

impl Gate {
    pub fn is_shut(&self) -> bool {
        self.0.0.lock().shut
    }

    pub fn is_closed(&self) -> bool {
        self.0.0.lock().closed
    }

    pub fn suppresses_interrupt(&self) -> bool {
        let state = self.0.0.lock();
        state.shut || state.suppress_until.is_some_and(|until| Instant::now() < until)
    }

    /// Returns when nobody is reading any more.
    fn shut(&self) {
        let mut state = self.0.0.lock();
        state.shut = true;
        let deadline = Instant::now() + Duration::from_millis(600);
        while !state.waiting && !state.closed {
            // The reader sleeps until something happens. A change of size counts as something.
            #[cfg(unix)]
            // SAFETY: as above, and the handler for this signal is installed by crossterm.
            unsafe {
                libc::raise(libc::SIGWINCH);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            self.0.1.wait_for(&mut state, remaining.min(Duration::from_millis(150)));
        }
    }

    fn open(&self) {
        let mut state = self.0.0.lock();
        state.shut = false;
        state.suppress_until = Some(Instant::now() + Duration::from_millis(250));
        self.0.1.notify_all();
    }

    /// Signal the input reader thread to stop before shutdown.
    pub fn close(&self) {
        {
            let mut state = self.0.0.lock();
            state.closed = true;
            state.shut = false;
            self.0.1.notify_all();
        }
        #[cfg(unix)]
        // SAFETY: wakes crossterm::event::read() so the reader thread exits promptly.
        unsafe {
            libc::raise(libc::SIGWINCH);
        }
    }

    /// Wait here while the gate is shut. Returns false once the gate has been closed.
    fn pass(&self) -> bool {
        let mut state = self.0.0.lock();
        while state.shut && !state.closed {
            state.waiting = true;
            self.0.1.notify_all();
            self.0.1.wait(&mut state);
        }
        state.waiting = false;
        !state.closed
    }
}

/// Read keys, and send them on.
pub fn listen(tx: Sender<Msg>, gate: Gate) {
    std::thread::spawn(move || {
        while gate.pass() {
            match next_event() {
                Ok(_) if gate.is_closed() => return,
                Ok(Some(_)) if gate.is_shut() => {}
                Ok(Some(event)) => {
                    if tx.send(Msg::Input(event)).is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    if !gate.is_closed() {
                        let _ = tx.send(Msg::HangUp);
                    }
                    return;
                }
            }
        }
    });
}

#[cfg(unix)]
fn next_event() -> io::Result<Option<Event>> {
    crossterm::event::read().map(Some)
}

/// Without signals to wake it, the reader has to look up from time to time.
#[cfg(not(unix))]
fn next_event() -> io::Result<Option<Event>> {
    match crossterm::event::poll(Duration::from_millis(150))? {
        true => crossterm::event::read().map(Some),
        false => Ok(None),
    }
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let n = three.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - three.len()));
        for i in 0..4 {
            let letter = LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char;
            out.push(if i <= three.len() { letter } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_packed_for_the_clipboard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"L"), "TA==");
        assert_eq!(base64(b"Le"), "TGU=");
        assert_eq!(base64(b"Leg"), "TGVn");
        assert_eq!(base64("über".as_bytes()), "w7xiZXI=");
    }
}
