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

/// First-class driver for Google Antigravity CLI (`agy`) using its officially supported
/// local headless streaming interface (`agy --input-format stream-json --output-format stream-json`).
///
/// Compliance note: invokes only the unmodified local `agy` binary as a single-user
/// subagent/worker through its documented headless CLI interface (never extracts OAuth
/// tokens or proxies raw inference outside the official runtime).
pub struct AgyCliBackend {
    name: String,
    config: ProviderConfig,
}

impl AgyCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary_name(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("agy")
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct AgyStreamEvent {
    pub conversation_id: Option<String>,
    pub model: Option<String>,
    pub text_delta: Option<String>,
    pub tool_use: Option<(String, String)>,
    pub final_response: Option<String>,
    pub status: Option<String>,
    pub error: Option<String>,
    pub usage: Option<UsageStats>,
}

/// Pure parser for `agy --output-format stream-json` NDJSON lines.
pub fn parse_agy_stream_line(line: &str) -> Option<AgyStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let ev_name = val.get("event").and_then(|v| v.as_str()).unwrap_or("");
    let mut ev = AgyStreamEvent {
        conversation_id: val
            .get("conversation_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        ..Default::default()
    };

    match ev_name {
        "init" => {
            if let Some(init) = val.get("init") {
                ev.model = init.get("model").and_then(|v| v.as_str()).map(String::from);
            }
        }
        "step_update" => {
            if let Some(step) = val.get("step_update") {
                if ev.conversation_id.is_none() {
                    ev.conversation_id = step
                        .get("conversation_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                }
                let step_type = step.get("step_type").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(delta) = step.get("text_delta").and_then(|v| v.as_str())
                    && !delta.is_empty() {
                        ev.text_delta = Some(delta.to_string());
                    }
                if step_type == "tool" {
                    let tool_name = step
                        .get("tool_name")
                        .or_else(|| step.pointer("/tool_info/name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let summary = step
                        .pointer("/tool_info/parameters")
                        .map(|p| truncate_str(&p.to_string(), 140))
                        .unwrap_or_default();
                    ev.tool_use = Some((tool_name, summary));
                }
            }
        }
        "result" => {
            if let Some(res) = val.get("result") {
                if ev.conversation_id.is_none() {
                    ev.conversation_id = res
                        .get("conversation_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                }
                let status = res
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("SUCCESS")
                    .to_string();
                ev.status = Some(status.clone());

                if status != "SUCCESS" {
                    ev.error = res
                        .get("error")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .or_else(|| Some(format!("agy ended with status {status}")));
                } else if let Some(structured) = res.get("structured_output")
                    && !structured.is_null() {
                        ev.final_response = Some(structured.to_string());
                    }
                if ev.final_response.is_none()
                    && let Some(text) = res.get("response").and_then(|v| v.as_str()) {
                        ev.final_response = Some(text.to_string());
                    }

                if let Some(u) = res.get("usage") {
                    ev.usage = Some(UsageStats {
                        input_tokens: u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                        output_tokens: u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                        cached_tokens: u
                            .get("cache_read_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                        cost_usd: 0.0,
                        num_turns: res
                            .get("num_turns")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(1) as u32,
                    });
                }
            }
        }
        _ => {
            // Also support single-envelope `--output-format json` fallback shape if ever emitted.
            if let Some(status) = val.get("status").and_then(|v| v.as_str()) {
                ev.status = Some(status.to_string());
                if status != "SUCCESS" {
                    ev.error = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| Some(format!("agy ended with status {status}")));
                } else if let Some(resp) = val.get("response").and_then(|v| v.as_str()) {
                    ev.final_response = Some(resp.to_string());
                }
            }
        }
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
impl ModelBackend for AgyCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::AgyCli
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
                format!("Antigravity CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        let mut cmd = Command::new(resolved);
        cmd.arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--disable-slash-commands");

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

        if let Some(mode) = &self.config.agy_mode {
            cmd.arg("--mode").arg(mode);
        }

        if self.config.agy_sandbox {
            cmd.arg("--sandbox");
        }

        if self.config.dangerously_skip_permissions {
            cmd.arg("--dangerously-skip-permissions");
        }

        if self.config.no_server {
            cmd.arg("--no-server");
        }

        if let Some(conv_id) = &req.resume_session_id {
            cmd.arg("--conversation").arg(conv_id);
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

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let full_prompt = match &req.system_prompt {
            Some(sys) if !sys.trim().is_empty() => {
                format!("<system_instructions>\n{}\n</system_instructions>\n\n{}", sys.trim(), req.prompt)
            }
            _ => req.prompt.clone(),
        };

        let user_envelope = json!({
            "event": "user",
            "message": {
                "content": full_prompt
            }
        })
        .to_string();

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed spawning agy CLI: {e}"), true)
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            let line = format!("{user_envelope}\n");
            tokio::spawn(async move {
                let _ = stdin.write_all(line.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing agy stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing agy stderr", false)
        })?;

        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let mut r = stderr;
            let _ = r.read_to_string(&mut buf).await;
            buf
        });

        let mut reader = BufReader::new(stdout).lines();
        let mut conversation_id: Option<String> = req.resume_session_id.clone();
        let mut observed_model: Option<String> = selected_model.map(String::from);
        let mut final_response: Option<String> = None;
        let mut accumulated = String::new();
        let mut usage = UsageStats::default();
        let mut stream_error: Option<String> = None;

        loop {
            tokio::select! {
                _ = req.cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(LegatusError::Cancelled(format!("agy CLI worker '{}' cancelled", req.agent_name)));
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(ev) = parse_agy_stream_line(&line) {
                                if let Some(cid) = ev.conversation_id {
                                    if conversation_id.is_none()
                                        && let Some(sink) = &req.stream_sink {
                                            sink(StreamSignal::SessionStarted(cid.clone()));
                                        }
                                    conversation_id = Some(cid);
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
                                if let Some(res) = ev.final_response {
                                    final_response = Some(res);
                                }
                                if let Some(err) = ev.error {
                                    stream_error = Some(err);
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
                                format!("error reading agy stdout: {e}"),
                                true,
                            ));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed waiting on agy CLI: {e}"), true)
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
                format!("agy CLI exited with status {status}")
            };
            let retryable = is_retryable(&msg);
            return Err(LegatusError::provider_err(&self.name, msg, retryable));
        }

        let content = final_response.unwrap_or(accumulated).trim().to_string();

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: observed_model.unwrap_or_else(|| "agy-cli".to_string()),
            content,
            session_id: conversation_id,
            usage,
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({
                "cli": "agy",
                "stderr_len": stderr_text.len(),
            }),
        })
    }
}

fn is_retryable(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("rate limit")
        || lower.contains("quota")
        || lower.contains("429")
        || lower.contains("unavailable")
        || lower.contains("timeout")
        || lower.contains("503")
}
