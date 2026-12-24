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

/// First-class driver for Claude Code CLI (`claude -p --output-format stream-json --verbose`).
pub struct ClaudeCliBackend {
    name: String,
    config: ProviderConfig,
}

impl ClaudeCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary_name(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("claude")
    }
}

/// Parsed event from a single line of Claude Code's `stream-json` stdout.
#[derive(Debug, Default, PartialEq)]
pub struct ClaudeStreamEvent {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub text_delta: Option<String>,
    pub tool_use: Option<(String, String)>,
    pub final_result: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub usage: Option<UsageStats>,
}

/// Pure parser for Claude Code `--output-format stream-json` lines.
pub fn parse_claude_stream_line(line: &str) -> Option<ClaudeStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let mut ev = ClaudeStreamEvent {
        session_id: val
            .get("session_id")
            .and_then(|v| v.as_str())
            .map(String::from),
        ..Default::default()
    };

    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ev_type {
        "system" => {
            ev.model = val.get("model").and_then(|v| v.as_str()).map(String::from);
        }
        "stream_event" => {
            if let Some(delta) = val.pointer("/event/delta/text").and_then(|v| v.as_str())
                && !delta.is_empty() {
                    ev.text_delta = Some(delta.to_string());
                }
        }
        "assistant" => {
            if let Some(msg) = val.get("message") {
                ev.model = msg.get("model").and_then(|v| v.as_str()).map(String::from);
                if let Some(blocks) = msg.get("content").and_then(|v| v.as_array()) {
                    let mut text_parts = Vec::new();
                    for block in blocks {
                        match block.get("type").and_then(|v| v.as_str()) {
                            Some("text") => {
                                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                                    text_parts.push(t.to_string());
                                }
                            }
                            Some("tool_use") => {
                                let name = block
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("tool")
                                    .to_string();
                                let summary = block
                                    .get("input")
                                    .map(|v| {
                                        let s = v.to_string();
                                        if s.len() > 140 {
                                            format!("{}...", &s[..140])
                                        } else {
                                            s
                                        }
                                    })
                                    .unwrap_or_default();
                                ev.tool_use = Some((name, summary));
                            }
                            _ => {}
                        }
                    }
                    if !text_parts.is_empty() {
                        ev.text_delta = Some(text_parts.join("\n"));
                    }
                }
            }
        }
        "result" => {
            ev.is_error = val
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || val
                    .get("subtype")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.starts_with("error"));

            if let Some(res_text) = val.get("result").and_then(|v| v.as_str()) {
                if ev.is_error {
                    ev.error_message = Some(res_text.to_string());
                } else {
                    ev.final_result = Some(res_text.to_string());
                }
            }
            if ev.is_error && ev.error_message.is_none() {
                ev.error_message = val
                    .get("errors")
                    .map(|v| v.to_string())
                    .or_else(|| val.get("subtype").and_then(|v| v.as_str()).map(String::from));
            }

            let usage_obj = val.get("usage");
            let input_tokens = usage_obj
                .and_then(|u| u.get("input_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let output_tokens = usage_obj
                .and_then(|u| u.get("output_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let cached_tokens = usage_obj
                .and_then(|u| {
                    u.get("cache_read_input_tokens")
                        .and_then(|c| c.as_u64())
                        .or_else(|| u.get("cache_creation_input_tokens").and_then(|c| c.as_u64()))
                })
                .unwrap_or(0);
            let cost_usd = val
                .get("total_cost_usd")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let num_turns = val
                .get("num_turns")
                .and_then(|v| v.as_u64())
                .unwrap_or(1) as u32;

            ev.usage = Some(UsageStats {
                input_tokens,
                output_tokens,
                cached_tokens,
                cost_usd,
                num_turns,
            });
        }
        _ => {}
    }

    Some(ev)
}

#[async_trait]
impl ModelBackend for ClaudeCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::ClaudeCli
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
        let resolved_bin = which::which(bin).map_err(|_| {
            LegatusError::provider_err(
                &self.name,
                format!("Claude Code CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        let mut cmd = Command::new(resolved_bin);
        cmd.arg("-p")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose");

        let selected_model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref());
        if let Some(model) = selected_model {
            cmd.arg("--model").arg(model);
        }

        if let Some(effort) = &self.config.effort {
            cmd.arg("--effort").arg(effort);
        }

        if let Some(sys) = &req.system_prompt
            && !sys.trim().is_empty() {
                cmd.arg("--system-prompt").arg(sys);
            }

        if let Some(perm) = &self.config.permission_mode {
            cmd.arg("--permission-mode").arg(perm);
        }

        if !self.config.allowed_tools.is_empty() {
            cmd.arg("--allowedTools")
                .arg(self.config.allowed_tools.join(","));
        }

        if !self.config.disallowed_tools.is_empty() {
            cmd.arg("--disallowedTools")
                .arg(self.config.disallowed_tools.join(","));
        }

        if let Some(fallback) = &self.config.fallback_model {
            cmd.arg("--fallback-model").arg(fallback);
        }

        let budget = req.max_budget_usd.or(self.config.max_budget_usd);
        if let Some(b) = budget
            && b > 0.0 {
                cmd.arg("--max-budget-usd").arg(format!("{b:.4}"));
            }

        if self.config.no_session_persistence {
            cmd.arg("--no-session-persistence");
        }

        if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree");
        }

        if let Some(session_id) = &req.resume_session_id {
            cmd.arg("--resume").arg(session_id);
        }

        if let Some(schema) = &req.json_schema {
            cmd.arg("--json-schema").arg(schema.to_string());
        }

        for extra in &self.config.extra_args {
            cmd.arg(extra);
        }

        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }

        // Prevent nested Claude Code invocation guards from rejecting orchestrated child workers.
        cmd.env_remove("CLAUDECODE");

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(
                &self.name,
                format!("failed spawning claude CLI: {e}"),
                true,
            )
        })?;

        // Pipe prompt safely via stdin to avoid OS argument length limits on large contexts.
        if let Some(mut stdin) = child.stdin.take() {
            let prompt_bytes = req.prompt.as_bytes().to_vec();
            tokio::spawn(async move {
                let _ = stdin.write_all(&prompt_bytes).await;
                let _ = stdin.shutdown().await;
            });
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing claude stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing claude stderr", false)
        })?;

        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let mut r = stderr;
            let _ = r.read_to_string(&mut buf).await;
            buf
        });

        let mut reader = BufReader::new(stdout).lines();
        let mut session_id: Option<String> = None;
        let mut observed_model: Option<String> = selected_model.map(String::from);
        let mut final_result: Option<String> = None;
        let mut fallback_text = String::new();
        let mut usage = UsageStats::default();
        let mut stream_error: Option<String> = None;

        loop {
            tokio::select! {
                _ = req.cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(LegatusError::Cancelled(format!("claude CLI worker '{}' cancelled", req.agent_name)));
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(ev) = parse_claude_stream_line(&line) {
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
                                    if !fallback_text.is_empty() {
                                        fallback_text.push('\n');
                                    }
                                    fallback_text.push_str(&delta);
                                }
                                if let Some((tool_name, summary)) = ev.tool_use
                                    && let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::ToolUse { name: tool_name, summary });
                                    }
                                if let Some(res) = ev.final_result {
                                    final_result = Some(res);
                                }
                                if ev.is_error {
                                    stream_error = ev.error_message.or(Some("claude CLI returned error result".into()));
                                }
                                if let Some(u) = ev.usage {
                                    usage = u;
                                }
                            } else if !line.trim().is_empty() {
                                if !fallback_text.is_empty() {
                                    fallback_text.push('\n');
                                }
                                fallback_text.push_str(&line);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = child.kill().await;
                            return Err(LegatusError::provider_err(
                                &self.name,
                                format!("error reading claude stdout: {e}"),
                                true,
                            ));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed waiting on claude CLI: {e}"), true)
        })?;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if let Some(err_msg) = stream_error {
            let retryable = is_retryable_cli_error(&err_msg);
            return Err(LegatusError::provider_err(&self.name, err_msg, retryable));
        }

        if !status.success() {
            let msg = if !stderr_text.trim().is_empty() {
                stderr_text.trim().to_string()
            } else {
                format!("claude CLI exited with status {status}")
            };
            let retryable = is_retryable_cli_error(&msg);
            return Err(LegatusError::provider_err(&self.name, msg, retryable));
        }

        let content = final_result.unwrap_or(fallback_text).trim().to_string();

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: observed_model.unwrap_or_else(|| "claude-cli".to_string()),
            content,
            session_id,
            usage,
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({
                "cli": "claude",
                "stderr_len": stderr_text.len(),
            }),
        })
    }
}

fn is_retryable_cli_error(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("rate limit")
        || lower.contains("429")
        || lower.contains("overloaded")
        || lower.contains("temporarily")
        || lower.contains("timeout")
        || lower.contains("connection")
        || lower.contains("503")
        || lower.contains("529")
}
