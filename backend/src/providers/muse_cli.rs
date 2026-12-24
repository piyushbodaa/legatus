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

/// First-class driver for Meta's Muse Code CLI (`muse exec --json --prompt-file <file>`).
pub struct MuseCliBackend {
    name: String,
    config: ProviderConfig,
}

impl MuseCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary_name(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("muse")
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct MuseJsonlEvent {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub text_delta: Option<String>,
    pub tool_use: Option<(String, String)>,
    pub final_text: Option<String>,
    pub error: Option<String>,
    pub usage: Option<UsageStats>,
}

/// Pure parser for `muse exec --json` MSP NDJSON event records.
pub fn parse_muse_jsonl_line(line: &str) -> Option<MuseJsonlEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let mut ev = MuseJsonlEvent::default();

    if val.pointer("/stream/kind").and_then(|v| v.as_str()) == Some("session") {
        ev.session_id = val
            .pointer("/stream/id")
            .and_then(|v| v.as_str())
            .map(String::from);
    }

    let payload_type = val
        .get("payload_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let payload = val.get("payload").unwrap_or(&Value::Null);

    match payload_type {
        "run.terminal.completed" => {
            if let Some(t) = payload.get("text").and_then(|v| v.as_str()) {
                ev.final_text = Some(t.to_string());
            }
        }
        "run.terminal.failed" | "run.terminal.cancelled" | "run.terminal.error" => {
            let reason = payload
                .get("reason")
                .or_else(|| payload.get("error"))
                .or_else(|| payload.get("message"))
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("muse run ended with {payload_type}"));
            ev.error = Some(reason);
        }
        "run.usage" => {
            let mut input_tokens = 0u64;
            let mut output_tokens = 0u64;
            let mut cached_tokens = 0u64;
            if let Some(models) = payload.get("models").and_then(|v| v.as_array()) {
                for m in models {
                    if ev.model.is_none() {
                        ev.model = m.get("model").and_then(|v| v.as_str()).map(String::from);
                    }
                    input_tokens += m.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    output_tokens += m.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    cached_tokens += m.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                }
            }
            let num_turns = payload
                .get("calls")
                .and_then(|v| v.as_u64())
                .unwrap_or(1) as u32;
            ev.usage = Some(UsageStats {
                input_tokens,
                output_tokens,
                cached_tokens,
                cost_usd: 0.0,
                num_turns,
            });
        }
        other => {
            // Capture streaming text deltas and tool execution events across MSP versions.
            if other.contains("delta") || other.contains("assistant") || other.contains("message") {
                if let Some(delta) = payload
                    .get("delta")
                    .or_else(|| payload.get("text"))
                    .and_then(|v| v.as_str())
                    && !delta.is_empty() {
                        ev.text_delta = Some(delta.to_string());
                    }
            } else if other.contains("tool") {
                let tool_name = payload
                    .get("tool_name")
                    .or_else(|| payload.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(other)
                    .to_string();
                let summary = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .map(|v| truncate_str(&v.to_string(), 140))
                    .unwrap_or_default();
                ev.tool_use = Some((tool_name, summary));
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
impl ModelBackend for MuseCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::MuseCli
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
                format!("Muse Code CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        // Write prompt safely to temp file for `--prompt-file <PATH>`.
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
        let prompt_tmp = NamedTempFile::new()?;
        std::fs::write(prompt_tmp.path(), full_prompt.as_bytes())?;

        let _schema_tmp = if let Some(schema) = &req.json_schema {
            let f = NamedTempFile::new()?;
            std::fs::write(f.path(), serde_json::to_vec_pretty(schema)?)?;
            Some(f)
        } else {
            None
        };

        let mut cmd = Command::new(resolved);
        cmd.arg("exec")
            .arg("--json")
            .arg("--prompt-file")
            .arg(prompt_tmp.path())
            .arg("--disable-reminders")
            .arg("--disable-request-user-input");

        let cli_provider = self.config.cli_provider.as_deref().unwrap_or("meta");
        cmd.arg("--provider").arg(cli_provider);

        let selected_model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref());
        if let Some(model) = selected_model
            && cli_provider != "echo" {
                cmd.arg("--model").arg(model);
            }

        if let Some(effort) = &self.config.effort {
            cmd.arg("--reasoning-effort").arg(effort);
        }

        if let Some(dir) = &req.working_dir {
            cmd.arg("--workspace").arg(dir);
            cmd.current_dir(dir);
        }

        if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree").arg("create");
        }

        if let Some(schema_file) = &_schema_tmp
            && cli_provider == "meta" {
                cmd.arg("--output-schema").arg(schema_file.path());
            }

        if let Some(sid) = &req.resume_session_id {
            cmd.arg("--session-id").arg(sid);
        }

        if let Some(mode) = &self.config.approval_mode {
            cmd.arg("--approval-mode").arg(mode);
        }

        if self.config.yolo {
            cmd.arg("--yolo");
        }

        if self.config.no_session_persistence {
            cmd.arg("--no-session-log");
        }

        for extra in &self.config.extra_args {
            cmd.arg(extra);
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed spawning muse CLI: {e}"), true)
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing muse stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing muse stderr", false)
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
                    return Err(LegatusError::Cancelled(format!("muse CLI worker '{}' cancelled", req.agent_name)));
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(ev) = parse_muse_jsonl_line(&line) {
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
                                format!("error reading muse stdout: {e}"),
                                true,
                            ));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed waiting on muse CLI: {e}"), true)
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
                format!("muse CLI exited with status {status}")
            };
            let retryable = is_retryable(&msg);
            return Err(LegatusError::provider_err(&self.name, msg, retryable));
        }

        let content = final_text.unwrap_or(accumulated).trim().to_string();

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: observed_model.unwrap_or_else(|| format!("muse-{cli_provider}")),
            content,
            session_id,
            usage,
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({
                "cli": "muse",
                "cli_provider": cli_provider,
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
