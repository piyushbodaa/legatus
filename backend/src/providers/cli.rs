//! One way to run an agent CLI.
//!
//! Each CLI prints its own kind of JSON while it works. A driver turns one line
//! of it into a [`CliEvent`]. Everything after that happens here, once: live
//! text, tool calls, cancelling, and errors a person can read.

use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::tool::{clip, seen_from};
use crate::providers::{BackendRequest, BackendResponse, StreamSignal};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

/// Text from an agent, and whether it is a piece or the whole message.
#[derive(Debug, Clone, PartialEq)]
pub enum Text {
    /// The next few words.
    Part(String),
    /// A finished message. It may repeat the parts already sent.
    Whole(String),
    /// A part, unless it repeats all that was said since the last tool. Then it is the whole.
    PartOrWhole(String),
}

/// A tool call that started, or one that ended (`done`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolEvent {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub done: Option<ToolDone>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolDone {
    pub ok: bool,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Usage {
    /// Everything used so far.
    Total(UsageStats),
    /// Used by the latest step only.
    Step(UsageStats),
}

/// One line of a CLI's output, in the same shape for every CLI.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CliEvent {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub text: Option<Text>,
    /// Reasoning, when the CLI shares it. Empty means "thinking", with no words.
    pub thinking: Option<String>,
    pub tools: Vec<ToolEvent>,
    pub final_text: Option<String>,
    pub error: Option<String>,
    pub usage: Option<Usage>,
}

impl CliEvent {
    /// The text of this event, whether it is a piece or a whole message.
    pub fn words(&self) -> Option<&str> {
        self.text.as_ref().map(|t| match t {
            Text::Part(s) | Text::Whole(s) | Text::PartOrWhole(s) => s.as_str(),
        })
    }
}

/// Maximum bytes kept for stderr diagnostics, plain stdout, and a single JSONL line.
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_PLAIN_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// A CLI ready to be started.
pub struct CliJob<'a> {
    /// Name in the configuration, such as `claude-cli`.
    pub provider: &'a str,
    /// Name people use, such as `Claude Code`.
    pub label: &'static str,
    pub command: Command,
    /// Sent to the CLI's standard input. `None` closes it.
    pub stdin: Option<String>,
    pub parse: fn(&str) -> Option<CliEvent>,
    pub model: Option<String>,
    /// A file the CLI writes its last message to.
    pub answer_file: Option<PathBuf>,
    /// Use the last whole message as the answer, not the CLI's own summary field.
    pub prefer_last_message: bool,
    /// Temporary files that must remain on disk until the CLI process has finished.
    pub temp_files: Vec<tempfile::TempPath>,
}

/// Validates a session/conversation/thread ID before passing it as a CLI flag or argument.
pub fn valid_session_id(id: &str) -> Result<&str> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(LegatusError::Validation(format!(
            "invalid session id '{id}'"
        )));
    }
    Ok(trimmed)
}

impl CliJob<'_> {
    pub async fn run(mut self, req: &BackendRequest) -> Result<BackendResponse> {
        let started = Instant::now();
        let fail = |message: String, retry: bool| {
            LegatusError::provider_err(self.provider, message, retry)
        };

        self.command
            .stdin(if self.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        detach(&mut self.command);

        let mut child = self
            .command
            .spawn()
            .map_err(|e| fail(format!("could not start {}: {e}", self.label), true))?;

        if let (Some(mut pipe), Some(prompt)) = (child.stdin.take(), self.stdin.take()) {
            tokio::spawn(async move {
                let _ = pipe.write_all(prompt.as_bytes()).await;
                let _ = pipe.shutdown().await;
            });
        }
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(fail(format!("could not read from {}", self.label), false));
        };
        // Keep only a bounded tail of stderr so noisy subprocesses cannot OOM Legatus.
        let errors = tokio::spawn(async move {
            let mut tail = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        append_bounded(&mut tail, &chunk[..n], MAX_STDERR_BYTES);
                    }
                }
            }
            String::from_utf8_lossy(&tail).into_owned()
        });

        let temp_files = std::mem::take(&mut self.temp_files);
        let mut unit = Unit::new(child, temp_files);
        let mut lines = BufReader::with_capacity(64 * 1024, stdout);
        let mut line = Vec::new();
        let mut live = Live::new(req);
        let mut session_id = req.resume_session_id.clone();
        let mut session_announced = false;
        let mut model = self.model.take();
        let mut final_text: Option<String> = None;
        let mut error: Option<String> = None;
        let mut usage = UsageStats::default();
        let mut plain = String::new();

        loop {
            line.clear();
            let read = tokio::select! {
                _ = req.cancel.cancelled() => {
                    errors.abort();
                    unit.stop_in_background();
                    return Err(LegatusError::Cancelled(format!("{} was stopped", req.agent_name)));
                }
                read = read_bounded_line(&mut lines, &mut line, MAX_LINE_BYTES) => read,
            };
            match read {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    errors.abort();
                    return Err(fail(format!("lost the connection to {}: {e}", self.label), true));
                }
            }

            let text = String::from_utf8_lossy(&line);
            let Some(event) = (self.parse)(&text) else {
                if !text.trim().is_empty() {
                    append_bounded_str(&mut plain, &text, MAX_PLAIN_BYTES);
                }
                continue;
            };
            if let Some(id) = event.session_id.filter(|s| !s.trim().is_empty()) {
                if !session_announced {
                    session_announced = true;
                    live.send(StreamSignal::SessionStarted {
                        id: id.clone(),
                        provider: self.provider.to_string(),
                    });
                }
                session_id = Some(id);
            }
            if let Some(name) = event.model.filter(|s| !s.trim().is_empty())
                && model.as_ref() != Some(&name)
            {
                live.send(StreamSignal::Model(name.clone()));
                model = Some(name);
            }
            if let Some(words) = event.thinking {
                live.send(StreamSignal::Thinking(words));
            }
            if let Some(text) = event.text {
                live.text(text);
            }
            for tool in event.tools {
                live.tool(tool);
            }
            let had_error = event.error.is_some();
            if event.final_text.is_some() {
                final_text = event.final_text;
                // A clean final answer supersedes an earlier transient error notice.
                if !had_error {
                    error = None;
                }
            }
            if had_error {
                error = event.error;
            }
            match event.usage {
                Some(Usage::Total(total)) => {
                    usage = total;
                    if !had_error && (final_text.is_some() || live.last_message.is_some()) {
                        error = None;
                    }
                }
                Some(Usage::Step(step)) => {
                    usage.add_assign(&step);
                    if !had_error && live.last_message.is_some() {
                        error = None;
                    }
                }
                None => {}
            }
        }

        let status = tokio::select! {
            _ = req.cancel.cancelled() => {
                errors.abort();
                unit.stop_in_background();
                return Err(LegatusError::Cancelled(format!("{} was stopped", req.agent_name)));
            }
            res = unit.finish() => {
                res.map_err(|e| {
                    errors.abort();
                    fail(format!("{} did not exit cleanly: {e}", self.label), true)
                })?
            }
        };
        // Give stderr a short window to flush after exit without hanging if a background
        // daemon spawned by the CLI inherited the stderr pipe.
        let mut errors = errors;
        let errors_text = tokio::select! {
            _ = req.cancel.cancelled() => {
                errors.abort();
                return Err(LegatusError::Cancelled(format!("{} was stopped", req.agent_name)));
            }
            res = tokio::time::timeout(Duration::from_millis(250), &mut errors) => match res {
                Ok(Ok(text)) => text,
                _ => {
                    errors.abort();
                    String::new()
                }
            }
        };

        if let Some(message) = error {
            let retry = worth_retrying(&message);
            return Err(fail(clip(&strip_ansi(&message), 600), retry));
        }
        if !status.success() {
            let source = if !errors_text.trim().is_empty() {
                errors_text.as_str()
            } else if !plain.trim().is_empty() {
                plain.as_str()
            } else {
                live.all.as_str()
            };
            let said = last_lines(source);
            let message = if said.is_empty() {
                format!("{} stopped with {status}", self.label)
            } else {
                said
            };
            let retry = worth_retrying(&message);
            return Err(fail(message, retry));
        }

        let answer = self
            .answer_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .filter(|text| !text.trim().is_empty());
        let last_message = live.last_message.take().filter(|t| !t.trim().is_empty());
        let summary = final_text.filter(|t| !t.trim().is_empty());
        // Structured answers live in the summary field when it contains valid JSON (e.g. structured_output);
        // otherwise honor prefer_last_message (which avoids CLIs whose summary glues prose together).
        let best = if self.prefer_last_message {
            if req.json_schema.is_some()
                && summary
                    .as_deref()
                    .is_some_and(|s| serde_json::from_str::<serde_json::Value>(s).is_ok())
            {
                summary.or(last_message)
            } else {
                last_message.or(summary)
            }
        } else {
            summary.or(last_message)
        };
        let content = answer
            .or(best)
            .or_else(|| (!live.all.trim().is_empty()).then(|| live.all.clone()))
            .unwrap_or(plain);

        Ok(BackendResponse {
            provider: self.provider.to_string(),
            model: model.unwrap_or_else(|| self.provider.to_string()),
            content: content.trim().to_string(),
            session_id,
            usage,
            duration_ms: started.elapsed().as_millis() as u64,
            raw_metadata: json!({ "cli": self.label }),
        })
    }
}

/// Read one newline-delimited line up to `limit` bytes, discarding any excess bytes up to the
/// next newline so an oversized single JSON line cannot OOM the process.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<usize> {
    let mut total = 0usize;
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(total);
        }
        let (consume, found) = match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (buf.len(), false),
        };
        let room = limit.saturating_sub(out.len());
        if room > 0 {
            out.extend_from_slice(&buf[..consume.min(room)]);
        }
        reader.consume(consume);
        total += consume;
        if found {
            return Ok(total);
        }
    }
}

fn append_bounded(buf: &mut Vec<u8>, data: &[u8], limit: usize) {
    if data.len() >= limit {
        buf.clear();
        buf.extend_from_slice(&data[data.len() - limit..]);
        return;
    }
    let overflow = (buf.len() + data.len()).saturating_sub(limit);
    if overflow > 0 {
        buf.drain(..overflow);
    }
    buf.extend_from_slice(data);
}

fn append_bounded_str(buf: &mut String, text: &str, limit: usize) {
    buf.push_str(text);
    if buf.len() > limit {
        let mut cut = buf.len() - limit;
        while cut < buf.len() && !buf.is_char_boundary(cut) {
            cut += 1;
        }
        buf.drain(..cut);
    }
}

/// Passes on what the agent says and does, without saying anything twice.
struct Live<'a> {
    req: &'a BackendRequest,
    all: String,
    /// Parts received since the last whole message.
    parts: String,
    /// Number of parts accumulated in `parts` (prevents 2 identical tokens from looking like a recap).
    part_count: usize,
    /// The next words start a new paragraph.
    gap: bool,
    last_message: Option<String>,
    started_tools: HashSet<String>,
    finished_tools: HashSet<String>,
    next_tool_seq: usize,
    /// The folder the agent works in, by every absolute path it is known by.
    folders: Vec<String>,
}

impl<'a> Live<'a> {
    fn new(req: &'a BackendRequest) -> Self {
        let folder = req.working_dir.as_ref().map(PathBuf::from).or_else(|| std::env::current_dir().ok());
        let real = folder.as_ref().and_then(|f| f.canonicalize().ok());
        let mut folders = Vec::new();
        if let Some(ref r) = real {
            folders.push(r.display().to_string());
        }
        if let Some(ref f) = folder
            && (f.is_absolute() || real.is_none())
        {
            let s = f.display().to_string();
            if !folders.contains(&s) {
                folders.push(s);
            }
        }
        Self {
            folders,
            req,
            all: String::new(),
            parts: String::new(),
            part_count: 0,
            gap: false,
            last_message: None,
            started_tools: HashSet::new(),
            finished_tools: HashSet::new(),
            next_tool_seq: 0,
        }
    }

    fn send(&self, signal: StreamSignal) {
        if let Some(sink) = &self.req.stream_sink {
            sink(signal);
        }
    }

    fn text(&mut self, text: Text) {
        match text {
            Text::PartOrWhole(words) if self.part_count >= 2 && words == self.parts => {
                self.text(Text::Whole(words));
            }
            Text::Part(words) | Text::PartOrWhole(words) => {
                self.parts.push_str(&words);
                self.part_count += 1;
                self.say(words);
            }
            Text::Whole(message) => {
                let parts = std::mem::take(&mut self.parts);
                self.part_count = 0;
                if parts.trim().is_empty() {
                    self.gap = !self.all.is_empty();
                    self.say(message.clone());
                } else if let Some(rest) = message.strip_prefix(parts.as_str()) {
                    self.say(rest.to_string());
                } else if !same_without_blank_lines(&message, &parts) {
                    self.gap = true;
                    self.say(message.clone());
                }
                self.gap = true;
                self.last_message = Some(message);
            }
        }
    }

    fn say(&mut self, words: String) {
        if words.is_empty() {
            return;
        }
        let words = if self.gap && !self.all.is_empty() {
            if words.trim().is_empty() {
                return;
            }
            format!("\n\n{}", words.trim_start_matches(['\r', '\n']))
        } else {
            words
        };
        self.gap = false;
        self.all.push_str(&words);
        self.send(StreamSignal::TextDelta(words));
    }

    fn tool(&mut self, mut tool: ToolEvent) {
        self.parts.clear();
        self.part_count = 0;
        self.gap = true;
        tool.summary = seen_from(&self.folders, &tool.name, &tool.summary);

        // Orphan tool_result (done with empty name) must not emit a bogus ToolStarted.
        let orphan_done = tool.done.is_some() && tool.name.is_empty();
        if !orphan_done {
            if tool.id.is_empty()
                || (tool.done.is_none() && self.finished_tools.contains(&tool.id))
            {
                self.next_tool_seq += 1;
                tool.id = format!("{}:{}", tool.name, self.next_tool_seq);
            }
            if self.started_tools.insert(tool.id.clone()) {
                self.send(StreamSignal::ToolStarted {
                    id: tool.id.clone(),
                    name: tool.name.clone(),
                    summary: tool.summary.clone(),
                });
            }
        }
        if let Some(done) = tool.done
            && (tool.id.is_empty() || self.finished_tools.insert(tool.id.clone()))
        {
            self.send(StreamSignal::ToolFinished {
                id: tool.id,
                summary: tool.summary,
                ok: done.ok,
                output: done.output,
            });
        }
    }
}

/// Checks if a consolidated multi-block `Whole` message only differs from concatenated
/// streamed `Part` deltas by paragraph separators (`\n\n`).
fn same_without_blank_lines(whole: &str, parts: &str) -> bool {
    let (w, p) = (whole.trim(), parts.trim());
    if w == p {
        return true;
    }
    w.bytes()
        .filter(|&b| b != b'\r' && b != b'\n')
        .eq(p.bytes().filter(|&b| b != b'\r' && b != b'\n'))
}

/// How many CLIs are running, in the whole process.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Wait until every CLI that was told to stop has stopped.
pub async fn all_stopped(limit: Duration) {
    let start = Instant::now();
    while RUNNING.load(Ordering::Relaxed) > 0 && start.elapsed() < limit {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// A running CLI together with everything it started.
struct Unit {
    child: Child,
    group: Option<i32>,
    _temps: Vec<tempfile::TempPath>,
}

impl Unit {
    fn new(child: Child, temps: Vec<tempfile::TempPath>) -> Self {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|&id| id > 0);
        Self { child, group, _temps: temps }
    }

    async fn finish(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        // It ended by itself. Anything it left running, it left on purpose.
        self.group = None;
        Ok(status)
    }

    /// Ask it to stop. Wait briefly for clean exit, then insist on the whole process group
    /// so SIGTERM-ignoring grandchildren never survive cancellation.
    fn stop_in_background(mut self) {
        if let Some(group) = self.group {
            signal(group, Stop::Ask);
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.start_kill();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
            });
            return;
        }
        #[cfg(unix)]
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
            // Dropping `self` sends SIGKILL to `self.group` if still alive (including
            // any grandchild that ignored SIGTERM after the direct child exited).
            drop(self);
        });
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        if let Some(group) = self.group {
            signal(group, Stop::Insist);
        }
        let _ = self.child.try_wait();
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

enum Stop {
    Ask,
    Insist,
}

/// Give the CLI a session of its own. It then cannot draw on or read from our
/// terminal, and can be stopped together with the commands it is running.
#[cfg(unix)]
fn detach(command: &mut Command) {
    // SAFETY: `setsid` is async-signal-safe and touches no memory of ours.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(unix)]
fn signal(group: i32, stop: Stop) {
    if group <= 0 {
        return;
    }
    let kind = match stop {
        Stop::Ask => libc::SIGTERM,
        Stop::Insist => libc::SIGKILL,
    };
    // SAFETY: plain system call. A group that is already gone is not an error for us.
    unsafe {
        libc::killpg(group, kind);
    }
}

#[cfg(not(unix))]
fn detach(_: &mut Command) {}

#[cfg(not(unix))]
fn signal(_: i32, _: Stop) {}

/// Whether trying again soon could help.
pub fn worth_retrying(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "rate limit",
        "rate_limit",
        "too many requests",
        "429",
        "overloaded",
        "temporarily",
        "timeout",
        "timed out",
        "etimedout",
        "connection",
        "reconnect",
        "econnreset",
        "408",
        "500",
        "502",
        "503",
        "504",
        "529",
        "try again",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
}

/// Strip ANSI CSI and OSC escape sequences from error/plain text.
pub fn strip_ansi(text: &str) -> String {
    if !text.as_bytes().contains(&0x1b) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('(' | ')') => {
                    chars.next();
                    chars.next();
                }
                _ => {}
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Error output is often long; the reason is at the end.
fn last_lines(text: &str) -> String {
    let clean = strip_ansi(text);
    let lines: Vec<&str> = clean.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    clip(&lines[lines.len().saturating_sub(4)..].join("\n"), 600)
}

/// Put the instructions in front of the prompt, for a CLI with no flag for them.
pub fn with_instructions(req: &BackendRequest) -> String {
    match req.system_prompt.as_deref().map(str::trim) {
        Some(rules) if !rules.is_empty() => format!(
            "<system_instructions>\n{rules}\n</system_instructions>\n\n{}",
            req.prompt
        ),
        _ => req.prompt.clone(),
    }
}

/// Cached PATH lookup keyed by `(binary, PATH)` so repeated readiness checks and dispatches
/// avoid re-scanning every directory on `$PATH`.
fn resolve_binary(binary: &str) -> Option<PathBuf> {
    if binary.contains('/') || binary.contains('\\') {
        let p = PathBuf::from(binary);
        return which::which(p).ok();
    }
    type BinaryCache = Mutex<HashMap<(String, OsString), Option<PathBuf>>>;
    static CACHE: OnceLock<BinaryCache> = OnceLock::new();
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock();
        if let Some(found) = guard.get(&(binary.to_string(), path_env.clone())) {
            return found.clone();
        }
    }
    let found = which::which(binary).ok();
    cache
        .lock()
        .insert((binary.to_string(), path_env), found.clone());
    found
}

/// Find a CLI's program, or say plainly that it is missing.
pub fn locate(provider: &str, label: &str, binary: &str) -> Result<PathBuf> {
    resolve_binary(binary).ok_or_else(|| {
        LegatusError::provider_err(
            provider,
            format!("{label} is not installed (`{binary}` was not found)"),
            false,
        )
    })
}

/// Whether a CLI is installed, and where.
pub fn presence(binary: &str) -> (bool, String) {
    match resolve_binary(binary) {
        Some(path) => (true, path.display().to_string()),
        None => (false, format!("`{binary}` was not found")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::sync::Arc;

    fn heard(texts: Vec<Text>) -> (String, String) {
        let said = Arc::new(Mutex::new(String::new()));
        let copy = said.clone();
        let req = BackendRequest {
            stream_sink: Some(Arc::new(move |s| {
                if let StreamSignal::TextDelta(t) = s {
                    copy.lock().push_str(&t);
                }
            })),
            ..Default::default()
        };
        let mut live = Live::new(&req);
        for t in texts {
            live.text(t);
        }
        let all = live.all.clone();
        let said = said.lock().clone();
        (said, all)
    }

    #[test]
    fn a_message_that_was_streamed_is_not_repeated() {
        let part = |s: &str| Text::Part(s.into());
        let whole = |s: &str| Text::Whole(s.into());
        let (said, all) = heard(vec![part("Hel"), part("lo"), whole("Hello")]);
        assert_eq!(said, "Hello");
        assert_eq!(said, all);

        // Only the missing end is added.
        assert_eq!(heard(vec![part("Hel"), whole("Hello")]).0, "Hello");
        // Whole messages become paragraphs.
        assert_eq!(heard(vec![whole("One."), whole("Two.")]).0, "One.\n\nTwo.");
        assert_eq!(heard(vec![part("One."), whole("One."), part("Two")]).0, "One.\n\nTwo");
        // The same short word twice is two words.
        assert_eq!(heard(vec![part("ha"), part("ha")]).0, "haha");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_an_agent_also_stops_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("pid");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("sleep 300 & echo $! > {}; wait", mark.display()));
        let req = BackendRequest { agent_name: "probe".into(), ..Default::default() };
        let cancel = req.cancel.clone();
        let job = CliJob {
            provider: "probe",
            label: "Probe",
            command,
            stdin: None,
            parse: |_| None,
            model: None,
            answer_file: None,
            prefer_last_message: false,
            temp_files: Vec::new(),
        };
        let run = tokio::spawn(async move { job.run(&req).await });
        let pid = loop {
            if let Ok(text) = std::fs::read_to_string(&mark)
                && let Ok(pid) = text.trim().parse::<i32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        cancel.cancel();
        assert!(matches!(run.await.unwrap(), Err(LegatusError::Cancelled(_))));
        for _ in 0..100 {
            // SAFETY: signal 0 only asks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("the command the agent started is still running");
    }

    #[tokio::test]
    async fn a_failure_says_why() {
        let mut command = Command::new("sh");
        command.arg("-c").arg("echo 'warning: x' >&2; echo 'You are not signed in.' >&2; exit 3");
        let job = CliJob {
            provider: "probe",
            label: "Probe",
            command,
            stdin: None,
            parse: |_| None,
            model: None,
            answer_file: None,
            prefer_last_message: false,
            temp_files: Vec::new(),
        };
        let err = job.run(&BackendRequest::default()).await.unwrap_err().to_string();
        assert!(err.contains("You are not signed in."), "{err}");
    }

    #[test]
    fn part_or_whole_keeps_repeated_short_tokens_and_validates_sessions() {
        let (said, all) = heard(vec![
            Text::PartOrWhole("#".into()),
            Text::PartOrWhole("#".into()),
            Text::PartOrWhole(" Title".into()),
        ]);
        assert_eq!(said, "## Title");
        assert_eq!(all, "## Title");

        assert!(valid_session_id("sess_123-abc").is_ok());
        assert!(valid_session_id("-flag").is_err());
        assert!(valid_session_id("has space").is_err());
        assert!(valid_session_id("   ").is_err());
    }

    #[tokio::test]
    async fn json_schema_prefers_last_message_when_configured() {
        let mut command = Command::new("sh");
        command.arg("-c").arg("printf '{\"kind\":\"msg\"}\\n'");
        let req = BackendRequest {
            json_schema: Some(serde_json::json!({"type": "object"})),
            ..Default::default()
        };
        let job = CliJob {
            provider: "probe",
            label: "Probe",
            command,
            stdin: None,
            parse: |_| {
                Some(CliEvent {
                    text: Some(Text::Whole("{\"ok\":true}".into())),
                    final_text: Some("concatenated-summary".into()),
                    ..Default::default()
                })
            },
            model: None,
            answer_file: None,
            prefer_last_message: true,
            temp_files: Vec::new(),
        };
        let resp = job.run(&req).await.unwrap();
        assert_eq!(resp.content, "{\"ok\":true}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sigterm_ignoring_grandchild_is_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("gpid");
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!(
            "(trap '' TERM; sleep 300) & echo $! > {}; wait",
            mark.display()
        ));
        let req = BackendRequest { agent_name: "probe".into(), ..Default::default() };
        let cancel = req.cancel.clone();
        let job = CliJob {
            provider: "probe",
            label: "Probe",
            command,
            stdin: None,
            parse: |_| None,
            model: None,
            answer_file: None,
            prefer_last_message: false,
            temp_files: Vec::new(),
        };
        let run = tokio::spawn(async move { job.run(&req).await });
        let pid = loop {
            if let Ok(text) = std::fs::read_to_string(&mark)
                && let Ok(pid) = text.trim().parse::<i32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        cancel.cancel();
        assert!(matches!(run.await.unwrap(), Err(LegatusError::Cancelled(_))));
        for _ in 0..120 {
            // SAFETY: signal 0 only checks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("SIGTERM-ignoring grandchild is still running");
    }
}
