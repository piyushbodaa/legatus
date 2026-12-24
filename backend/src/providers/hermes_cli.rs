use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// First-class driver for Nous Research's Hermes Agent CLI
/// (`hermes chat --query-file - --oneshot --format stream-json --source tool`).
pub struct HermesCliBackend {
    name: String,
    config: ProviderConfig,
}

impl HermesCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary_name(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("hermes")
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct HermesStreamEvent {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub text_delta: Option<String>,
    pub tool_use: Option<(String, String)>,
    pub final_text: Option<String>,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
    pub usage: Option<UsageStats>,
}

/// Pure parser for `hermes chat --format stream-json` JSONL lines.
pub fn parse_hermes_stream_line(line: &str) -> Option<HermesStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let mut ev = HermesStreamEvent::default();

    match ev_type {
        "system" => {
            ev.model = val
                .get("model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            ev.session_id = val
                .get("session_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
        "text" => {
            if let Some(t) = val.get("text").and_then(|v| v.as_str())
                && !t.is_empty() {
                    ev.text_delta = Some(t.to_string());
                }
        }
        "tool_use" => {
            let name = val
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let summary = val
                .get("input")
                .map(|v| truncate_str(&v.to_string(), 140))
                .unwrap_or_default();
            ev.tool_use = Some((name, summary));
        }
        "result" => {
            ev.session_id = val
                .get("session_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            ev.exit_code = val.get("exit_code").and_then(|v| v.as_i64());
            ev.final_text = val.get("text").and_then(|v| v.as_str()).map(String::from);
            ev.error = val
                .get("error")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);

            if let Some(tok) = val.get("tokens") {
                ev.usage = Some(UsageStats {
                    input_tokens: tok.get("input").and_then(|v| v.as_u64()).unwrap_or(0),
                    output_tokens: tok.get("output").and_then(|v| v.as_u64()).unwrap_or(0),
                    cached_tokens: tok.get("cache_read").and_then(|v| v.as_u64()).unwrap_or(0),
                    cost_usd: 0.0,
                    num_turns: 1,
                });
            }
        }
        _ => {}
    }

    Some(ev)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

#[async_trait]
impl ModelBackend for HermesCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::HermesCli
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        let bin = self.binary_name();
        match which::which(bin) {
            Ok(path) => (true, format!("CLI binary ready at {}", path.display())),
            Err(_) => (false, format!("binary '{bin}' not found in PATH")),
        }
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let start = Instant::now();
        let bin = self.binary_name();
        let resolved = which::which(bin).map_err(|_| {
            LegatusError::provider_err(
                &self.name,
                format!("Hermes Agent CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        let mut cmd = Command::new(resolved);
        cmd.arg("chat")
            .arg("--query-file")
            .arg("-")
            .arg("--oneshot")
            .arg("--format")
            .arg("stream-json")
            .arg("--source")
            .arg("tool")
            .arg("--accept-hooks");

        let selected_model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref());
        if let Some(model) = selected_model {
            cmd.arg("--model").arg(model);
        }

        if let Some(cli_provider) = &self.config.cli_provider {
            cmd.arg("--provider").arg(cli_provider);
        }

        if let Some(effort) = &self.config.effort {
            cmd.arg("--reasoning").arg(effort);
        }

        if let Some(toolsets) = &self.config.toolsets {
            cmd.arg("--toolsets").arg(toolsets);
        }

        if let Some(max_turns) = self.config.max_turns {
            cmd.arg("--max-turns").arg(max_turns.to_string());
        }

        if let Some(dir) = &req.working_dir {
            cmd.arg("--in").arg(dir);
            cmd.current_dir(dir);
        }

        if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree");
        }

        if let Some(sid) = &req.resume_session_id {
            cmd.arg("--resume").arg(sid);
        }

        if self.config.yolo {
            cmd.arg("--yolo");
        }

        for extra in &self.config.extra_args {
            cmd.arg(extra);
        }

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let full_prompt = match &req.system_prompt {
            Some(sys) if !sys.trim().is_empty() => {
                format!(
                    "<system_instructions>\n{}\n</system_instructions>\n\n{}",
                    sys.trim(),
                    req.prompt
                )
            }
            _ => req.prompt.clone(),
        };

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed spawning hermes CLI: {e}"), true)
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            let bytes = full_prompt.into_bytes();
            tokio::spawn(async move {
                let _ = stdin.write_all(&bytes).await;
                let _ = stdin.shutdown().await;
            });
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing hermes stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing hermes stderr", false)
        })?;

        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let mut r = stderr;
            let _ = r.read_to_string(&mut buf).await;
            buf
        });

        let mut reader = BufReader::new(stdout).lines();
        let mut session_id: Option<String> = req.resume_session_id.clone();
        let mut observed_model: Option<String> = selected_model.map(String::from);
        let mut final_text: Option<String> = None;
        let mut accumulated = String::new();
        let mut usage = UsageStats::default();
        let mut stream_error: Option<String> = None;

        loop {
            tokio::select! {
                _ = req.cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(LegatusError::Cancelled(format!("hermes CLI worker '{}' cancelled", req.agent_name)));
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(ev) = parse_hermes_stream_line(&line) {
                                if let Some(sid) = ev.session_id {
                                    if session_id.is_none()
                                        && let Some(sink) = &req.stream_sink {
                                            sink(StreamSignal::SessionStarted(sid.clone()));
                                        }
                                    session_id = Some(sid);
                                }
                                if let Some(m) = ev.model {
                                    observed_model = Some(m);
                                }
                                if let Some(delta) = ev.text_delta {
                                    if let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::TextDelta(delta.clone()));
                                    }
                                    accumulated.push_str(&delta);
                                }
                                if let Some((tool_name, summary)) = ev.tool_use
                                    && let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::ToolUse { name: tool_name, summary });
                                    }
                                if let Some(ft) = ev.final_text {
                                    final_text = Some(ft);
                                }
                                if let Some(err) = ev.error {
                                    stream_error = Some(err);
                                } else if ev.exit_code.is_some_and(|c| c != 0) {
                                    stream_error = Some(format!("hermes result exited with code {}", ev.exit_code.unwrap()));
                                }
                                if let Some(u) = ev.usage {
                                    usage = u;
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = child.kill().await;
                            return Err(LegatusError::provider_err(
                                &self.name,
                                format!("error reading hermes stdout: {e}"),
                                true,
                            ));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed waiting on hermes CLI: {e}"), true)
        })?;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if let Some(err_msg) = stream_error {
            let retryable = is_retryable(&err_msg);
            return Err(LegatusError::provider_err(&self.name, err_msg, retryable));
        }

        if !status.success() {
            let msg = if !stderr_text.trim().is_empty() {
                stderr_text.trim().to_string()
            } else {
                format!("hermes CLI exited with status {status}")
            };
            let retryable = is_retryable(&msg);
            return Err(LegatusError::provider_err(&self.name, msg, retryable));
        }

        let content = final_text.unwrap_or(accumulated).trim().to_string();

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: observed_model.unwrap_or_else(|| "hermes-cli".to_string()),
            content,
            session_id,
            usage,
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({
                "cli": "hermes",
                "stderr_len": stderr_text.len(),
            }),
        })
    }
}

fn is_retryable(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("rate limit")
        || lower.contains("429")
        || lower.contains("timeout")
        || lower.contains("503")
        || lower.contains("overloaded")
}
