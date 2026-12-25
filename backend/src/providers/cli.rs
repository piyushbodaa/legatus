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
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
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
        let errors = tokio::spawn(async move {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes).await;
            String::from_utf8_lossy(&bytes).into_owned()
        });

        let mut unit = Unit::new(child);
        let mut lines = BufReader::new(stdout);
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
                    unit.stop_in_background();
                    return Err(LegatusError::Cancelled(format!("{} was stopped", req.agent_name)));
                }
                read = lines.read_until(b'\n', &mut line) => read,
            };
            match read {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    return Err(fail(format!("lost the connection to {}: {e}", self.label), true));
                }
            }

            let text = String::from_utf8_lossy(&line);
            let Some(event) = (self.parse)(&text) else {
                if !text.trim().is_empty() {
                    plain.push_str(&text);
                }
                continue;
            };
            if let Some(id) = event.session_id {
                if !session_announced {
                    session_announced = true;
                    live.send(StreamSignal::SessionStarted {
                        id: id.clone(),
                        provider: self.provider.to_string(),
                    });
                }
                session_id = Some(id);
            }
            if let Some(name) = event.model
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
            if event.final_text.is_some() {
                final_text = event.final_text;
            }
            if event.error.is_some() {
                error = event.error;
            }
            match event.usage {
                Some(Usage::Total(total)) => usage = total,
                Some(Usage::Step(step)) => usage.add_assign(&step),
                None => {}
            }
        }

        let status = unit
            .finish()
            .await
            .map_err(|e| fail(format!("{} did not exit cleanly: {e}", self.label), true))?;
        let errors = errors.await.unwrap_or_default();

        if let Some(message) = error {
            let retry = worth_retrying(&message);
            return Err(fail(clip(&message, 600), retry));
        }
        if !status.success() {
            let said = last_lines(if errors.trim().is_empty() { &plain } else { &errors });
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
        // Structured answers live in the summary field, so it always wins for those.
        let best = if self.prefer_last_message && req.json_schema.is_none() {
            last_message.or(summary)
        } else {
            summary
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

/// Passes on what the agent says and does, without saying anything twice.
struct Live<'a> {
    req: &'a BackendRequest,
    all: String,
    /// Parts received since the last whole message.
    parts: String,
    /// The next words start a new paragraph.
    gap: bool,
    last_message: Option<String>,
    tools: HashSet<String>,
    /// The folder the agent works in, by every path it is known by.
    folders: Vec<String>,
}

impl<'a> Live<'a> {
    fn new(req: &'a BackendRequest) -> Self {
        let folder = req.working_dir.as_ref().map(PathBuf::from).or_else(|| std::env::current_dir().ok());
        let real = folder.as_ref().and_then(|f| f.canonicalize().ok());
        Self {
            folders: [real, folder].into_iter().flatten().map(|f| f.display().to_string()).collect(),
            req,
            all: String::new(),
            parts: String::new(),
            gap: false,
            last_message: None,
            tools: HashSet::new(),
        }
    }

    fn send(&self, signal: StreamSignal) {
        if let Some(sink) = &self.req.stream_sink {
            sink(signal);
        }
    }

    fn text(&mut self, text: Text) {
        match text {
            Text::PartOrWhole(words) if words == self.parts => self.text(Text::Whole(words)),
            Text::Part(words) | Text::PartOrWhole(words) => {
                self.parts.push_str(&words);
                self.say(words);
            }
            Text::Whole(message) => {
                let parts = std::mem::take(&mut self.parts);
                if parts.trim().is_empty() {
                    self.gap = !self.all.is_empty();
                    self.say(message.clone());
                } else if let Some(rest) = message.strip_prefix(parts.as_str()) {
                    self.say(rest.to_string());
                } else if message.trim() != parts.trim() {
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
            format!("\n\n{}", words.trim_start())
        } else {
            words
        };
        self.gap = false;
        self.all.push_str(&words);
        self.send(StreamSignal::TextDelta(words));
    }

    fn tool(&mut self, mut tool: ToolEvent) {
        self.parts.clear();
        self.gap = true;
        tool.summary = seen_from(&self.folders, &tool.name, &tool.summary);
        if self.tools.insert(tool.id.clone()) {
            self.send(StreamSignal::ToolStarted {
                id: tool.id.clone(),
                name: tool.name.clone(),
                summary: tool.summary.clone(),
            });
        }
        if let Some(done) = tool.done {
            self.send(StreamSignal::ToolFinished {
                id: tool.id,
                summary: tool.summary,
                ok: done.ok,
                output: done.output,
            });
        }
    }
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
}

impl Unit {
    fn new(child: Child) -> Self {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        let group = child.id().map(|id| id as i32);
        Self { child, group }
    }

    async fn finish(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        // It ended by itself. Anything it left running, it left on purpose.
        self.group = None;
        Ok(status)
    }

    /// Ask it to stop. If it has not done so after two seconds, dropping it insists.
    fn stop_in_background(mut self) {
        if let Some(group) = self.group {
            signal(group, Stop::Ask);
        }
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.finish()).await;
        });
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        if let Some(group) = self.group {
            signal(group, Stop::Insist);
        }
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
            libc::setsid();
            Ok(())
        });
    }
}

#[cfg(unix)]
fn signal(group: i32, stop: Stop) {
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
        "rate limit", "429", "overloaded", "temporarily", "timeout", "timed out", "connection",
        "503", "529", "try again",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
}

/// Error output is often long; the reason is at the end.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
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

/// Find a CLI's program, or say plainly that it is missing.
pub fn locate(provider: &str, label: &str, binary: &str) -> Result<PathBuf> {
    which::which(binary).map_err(|_| {
        LegatusError::provider_err(provider, format!("{label} is not installed (`{binary}` was not found)"), false)
    })
}

/// Whether a CLI is installed, and where.
pub fn presence(binary: &str) -> (bool, String) {
    match which::which(binary) {
        Ok(path) => (true, path.display().to_string()),
        Err(_) => (false, format!("`{binary}` was not found")),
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
        };
        let err = job.run(&BackendRequest::default()).await.unwrap_err().to_string();
        assert!(err.contains("You are not signed in."), "{err}");
    }
}
