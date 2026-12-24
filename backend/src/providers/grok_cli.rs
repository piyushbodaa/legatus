use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Instant;
use tempfile::NamedTempFile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

/// First-class driver for xAI Grok Build CLI (`grok --prompt-file <file> --output-format stream-json`).
pub struct GrokCliBackend {
    name: String,
    config: ProviderConfig,
}

impl GrokCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary_name(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("grok")
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct GrokStreamEvent {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub text_delta: Option<String>,
    pub tool_use: Option<(String, String)>,
    pub final_result: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub usage: Option<UsageStats>,
}

/// Pure parser for `grok --output-format stream-json` / `streaming-json` NDJSON lines.
pub fn parse_grok_stream_line(line: &str) -> Option<GrokStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let mut ev = GrokStreamEvent {
        session_id: val
            .get("session_id")
            .or_else(|| val.get("conversation_id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        ..Default::default()
    };

    let ev_type = val
        .get("type")
        .or_else(|| val.get("event"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    match ev_type {
        "system" | "init" | "session.started" => {
            ev.model = val.get("model").and_then(|v| v.as_str()).map(String::from);
        }
        "stream_event" | "content_block_delta" | "text_delta" | "delta" => {
            if let Some(delta) = val
                .pointer("/event/delta/text")
                .or_else(|| val.pointer("/delta/text"))
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("text"))
                .and_then(|v| v.as_str())
                && !delta.is_empty()
            {
                ev.text_delta = Some(delta.to_string());
            }
        }
        "assistant" | "message" => {
            let msg = val.get("message").unwrap_or(&val);
            ev.model = msg.get("model").and_then(|v| v.as_str()).map(String::from);
            if let Some(blocks) = msg.get("content").and_then(|v| v.as_array()) {
                let mut texts = Vec::new();
                for block in blocks {
                    match block.get("type").and_then(|v| v.as_str()) {
                        Some("text") => {
                            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                                texts.push(t.to_string());
                            }
                        }
                        Some("tool_use") | Some("tool_call") => {
                            let name = block
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let summary = block
                                .get("input")
                                .or_else(|| block.get("arguments"))
                                .map(|v| truncate_str(&v.to_string(), 140))
                                .unwrap_or_default();
                            ev.tool_use = Some((name, summary));
                        }
                        _ => {}
                    }
                }
                if !texts.is_empty() {
                    ev.text_delta = Some(texts.join("\n"));
                }
            } else if let Some(s) = msg.get("content").and_then(|v| v.as_str())
                && !s.is_empty()
            {
                ev.text_delta = Some(s.to_string());
            }
        }
        "tool_use" | "tool_call" | "tool.started" => {
            let name = val
                .get("name")
                .or_else(|| val.get("tool_name"))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let summary = val
                .get("input")
                .or_else(|| val.get("arguments"))
                .map(|v| truncate_str(&v.to_string(), 140))
                .unwrap_or_default();
            ev.tool_use = Some((name, summary));
        }
        "result" | "done" | "turn.completed" => {
            ev.is_error = val
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || val
                    .get("subtype")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.starts_with("error"));

            let text = val
                .get("result")
                .or_else(|| val.get("response"))
                .or_else(|| val.get("text"))
                .and_then(|v| v.as_str())
                .map(String::from);

            if ev.is_error {
                ev.error_message = val
                    .get("error")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or(text)
                    .or_else(|| Some("grok CLI returned error result".to_string()));
            } else {
                ev.final_result = text;
            }

            if let Some(u) = val.get("usage") {
                ev.usage = Some(UsageStats {
                    input_tokens: u
                        .get("input_tokens")
                        .or_else(|| u.get("prompt_tokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    output_tokens: u
                        .get("output_tokens")
                        .or_else(|| u.get("completion_tokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    cached_tokens: u
                        .get("cache_read_input_tokens")
                        .or_else(|| u.get("cached_tokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    cost_usd: val
                        .get("total_cost_usd")
                        .or_else(|| u.get("cost_usd"))
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0),
                    num_turns: val
                        .get("num_turns")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1) as u32,
                });
            }
        }
        "error" => {
            ev.is_error = true;
            ev.error_message = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| Some(val.to_string()));
        }
        _ => {
            if let Some(t) = val
                .get("result")
                .or_else(|| val.get("response"))
                .and_then(|v| v.as_str())
            {
                ev.final_result = Some(t.to_string());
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
impl ModelBackend for GrokCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::GrokCli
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
                format!("Grok Build CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        // Write prompt & optional system prompt cleanly to temp files (zero argv length issues).
        let prompt_tmp = NamedTempFile::new()?;
        std::fs::write(prompt_tmp.path(), req.prompt.as_bytes())?;

        let _sys_tmp = if let Some(sys) = &req.system_prompt
            && !sys.trim().is_empty()
        {
            let f = NamedTempFile::new()?;
            std::fs::write(f.path(), sys.as_bytes())?;
            Some(f)
        } else {
            None
        };

        let mut cmd = Command::new(resolved);
        cmd.arg("--prompt-file")
            .arg(prompt_tmp.path())
            .arg("--output-format")
            .arg("stream-json")
            .arg("--include-partial-messages")
            .arg("--no-alt-screen");

        if let Some(sys_file) = &_sys_tmp {
            cmd.arg("--system-prompt-file").arg(sys_file.path());
        }

        let selected_model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref());
        if let Some(model) = selected_model {
            cmd.arg("--model").arg(model);
        }

        if let Some(effort) = &self.config.effort {
            cmd.arg("--reasoning-effort").arg(effort);
        }

        if let Some(mode) = &self.config.permission_mode {
            cmd.arg("--permission-mode").arg(mode);
        }

        if self.config.yolo || self.config.dangerously_skip_permissions {
            cmd.arg("--always-approve");
        }

        if let Some(sandbox) = &self.config.sandbox {
            cmd.arg("--sandbox").arg(sandbox);
        }

        if let Some(max_turns) = self.config.max_turns {
            cmd.arg("--max-turns").arg(max_turns.to_string());
        }

        if let Some(dir) = &req.working_dir {
            cmd.arg("--cwd").arg(dir);
            cmd.current_dir(dir);
        }

        if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree");
        }

        if let Some(sid) = &req.resume_session_id {
            cmd.arg("--resume").arg(sid);
        }

        if let Some(schema) = &req.json_schema {
            cmd.arg("--json-schema").arg(schema.to_string());
        }

        for extra in &self.config.extra_args {
            cmd.arg(extra);
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed spawning grok CLI: {e}"), true)
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing grok stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing grok stderr", false)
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
        let mut final_result: Option<String> = None;
        let mut fallback_text = String::new();
        let mut usage = UsageStats::default();
        let mut stream_error: Option<String> = None;

        loop {
            tokio::select! {
                _ = req.cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(LegatusError::Cancelled(format!("grok CLI worker '{}' cancelled", req.agent_name)));
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(ev) = parse_grok_stream_line(&line) {
                                if let Some(sid) = ev.session_id {
                                    if session_id.is_none()
                                        && let Some(sink) = &req.stream_sink
                                    {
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
                                    fallback_text.push_str(&delta);
                                }
                                if let Some((tool_name, summary)) = ev.tool_use
                                    && let Some(sink) = &req.stream_sink
                                {
                                    sink(StreamSignal::ToolUse { name: tool_name, summary });
                                }
                                if let Some(res) = ev.final_result {
                                    final_result = Some(res);
                                }
                                if ev.is_error {
                                    stream_error = ev.error_message.or(Some("grok CLI returned error".into()));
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
                                format!("error reading grok stdout: {e}"),
                                true,
                            ));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed waiting on grok CLI: {e}"), true)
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
                format!("grok CLI exited with status {status}")
            };
            let retryable = is_retryable(&msg);
            return Err(LegatusError::provider_err(&self.name, msg, retryable));
        }

        let content = final_result.unwrap_or(fallback_text).trim().to_string();

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: observed_model.unwrap_or_else(|| "grok-cli".to_string()),
            content,
            session_id,
            usage,
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({
                "cli": "grok",
                "stderr_len": stderr_text.len(),
            }),
        })
    }
}

fn is_retryable(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("rate limit")
        || lower.contains("429")
        || lower.contains("overloaded")
        || lower.contains("timeout")
        || lower.contains("503")
}
