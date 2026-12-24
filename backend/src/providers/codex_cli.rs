use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Instant;
use tempfile::NamedTempFile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// First-class driver for OpenAI Codex CLI (`codex exec --json -o <tmpfile> -`).
pub struct CodexCliBackend {
    name: String,
    config: ProviderConfig,
}

impl CodexCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary_name(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("codex")
    }
}

/// Parsed event from a single JSONL line of `codex exec --json`.
#[derive(Debug, Default, PartialEq)]
pub struct CodexJsonlEvent {
    pub thread_id: Option<String>,
    pub text_delta: Option<String>,
    pub tool_use: Option<(String, String)>,
    pub log: Option<String>,
    pub usage: Option<UsageStats>,
    pub error: Option<String>,
}

/// Pure parser for `codex exec --json` JSONL lines.
pub fn parse_codex_jsonl_line(line: &str) -> Option<CodexJsonlEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let mut ev = CodexJsonlEvent::default();

    match ev_type {
        "thread.started" => {
            ev.thread_id = val
                .get("thread_id")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
        "item.started" | "item.updated" => {
            if let Some(item) = val.get("item") {
                let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match item_type {
                    "command_execution" => {
                        let cmd = item
                            .get("command")
                            .and_then(|v| v.as_str())
                            .unwrap_or("shell")
                            .to_string();
                        ev.tool_use = Some(("command_execution".to_string(), cmd));
                    }
                    "mcp_tool_call" => {
                        let tool = item
                            .get("tool")
                            .or_else(|| item.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("mcp")
                            .to_string();
                        ev.tool_use = Some(("mcp_tool_call".to_string(), tool));
                    }
                    "file_change" => {
                        let summary = item
                            .get("changes")
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "file_change".to_string());
                        ev.tool_use = Some(("file_change".to_string(), truncate_str(&summary, 140)));
                    }
                    "reasoning" => {
                        if let Some(text) = item.get("text").and_then(|v| v.as_str())
                            && !text.trim().is_empty() {
                                ev.log = Some(truncate_str(text.trim(), 200));
                            }
                    }
                    _ => {}
                }
            }
        }
        "item.completed" => {
            if let Some(item) = val.get("item") {
                let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match item_type {
                    "agent_message" => {
                        if let Some(text) = extract_item_text(item) {
                            ev.text_delta = Some(text);
                        }
                    }
                    "command_execution" => {
                        let cmd = item
                            .get("command")
                            .and_then(|v| v.as_str())
                            .unwrap_or("shell");
                        let exit_code = item
                            .get("exit_code")
                            .and_then(|v| v.as_i64())
                            .map(|c| format!(" (exit {c})"))
                            .unwrap_or_default();
                        ev.tool_use = Some((
                            "command_execution".to_string(),
                            format!("{cmd}{exit_code}"),
                        ));
                    }
                    "file_change" => {
                        ev.tool_use = Some((
                            "file_change".to_string(),
                            truncate_str(&item.to_string(), 140),
                        ));
                    }
                    _ => {}
                }
            }
        }
        "turn.completed" => {
            if let Some(u) = val.get("usage") {
                ev.usage = Some(UsageStats {
                    input_tokens: u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                    output_tokens: u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                    cached_tokens: u
                        .get("cached_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    cost_usd: 0.0,
                    num_turns: 1,
                });
            }
        }
        "turn.failed" => {
            let msg = val
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| val.get("message").and_then(|v| v.as_str()).map(String::from))
                .unwrap_or_else(|| "codex turn failed".to_string());
            ev.error = Some(msg);
        }
        "error" => {
            let msg = val
                .get("message")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| val.to_string());
            ev.error = Some(msg);
        }
        _ => {}
    }

    Some(ev)
}

fn extract_item_text(item: &Value) -> Option<String> {
    if let Some(t) = item.get("text").and_then(|v| v.as_str())
        && !t.is_empty() {
            return Some(t.to_string());
        }
    if let Some(arr) = item.get("content").and_then(|v| v.as_array()) {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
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
impl ModelBackend for CodexCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::CodexCli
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
                format!("Codex CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        // Temp file for guaranteed final message capture via `-o <file>`.
        let output_tmp = NamedTempFile::new()?;
        let output_path = output_tmp.path().to_path_buf();

        // Optional temp file for `--output-schema <file>` structured JSON output.
        let _schema_tmp = if let Some(schema) = &req.json_schema {
            let f = NamedTempFile::new()?;
            std::fs::write(f.path(), serde_json::to_vec_pretty(schema)?)?;
            Some(f)
        } else {
            None
        };

        let mut cmd = Command::new(resolved_bin);
        cmd.arg("exec");

        let selected_model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref());

        if let Some(session_id) = &req.resume_session_id {
            // `codex exec resume <SESSION_ID> ...`
            cmd.arg("resume").arg(session_id);
        } else {
            if let Some(sandbox) = &self.config.sandbox {
                cmd.arg("--sandbox").arg(sandbox);
            }
            if req.use_worktree.unwrap_or(self.config.use_worktree) {
                cmd.arg("--worktree");
            }
            if let Some(dir) = &req.working_dir {
                cmd.arg("-C").arg(dir);
            }
            if let Some(schema_file) = &_schema_tmp {
                cmd.arg("--output-schema").arg(schema_file.path());
            }
        }

        if let Some(model) = selected_model {
            cmd.arg("--model").arg(model);
        }

        if let Some(effort) = &self.config.effort {
            cmd.arg("--effort").arg(effort);
        }

        if self.config.skip_git_repo_check {
            cmd.arg("--skip-git-repo-check");
        }

        if self.config.ephemeral {
            cmd.arg("--ephemeral");
        }

        cmd.arg("--json")
            .arg("-o")
            .arg(&output_path);

        for extra in &self.config.extra_args {
            cmd.arg(extra);
        }

        // `-` reads the prompt cleanly from stdin.
        cmd.arg("-");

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

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed spawning codex CLI: {e}"), true)
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            let bytes = full_prompt.into_bytes();
            tokio::spawn(async move {
                let _ = stdin.write_all(&bytes).await;
                let _ = stdin.shutdown().await;
            });
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing codex stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing codex stderr", false)
        })?;

        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            let mut r = stderr;
            let _ = r.read_to_string(&mut buf).await;
            buf
        });

        let mut reader = BufReader::new(stdout).lines();
        let mut thread_id: Option<String> = req.resume_session_id.clone();
        let mut collected_messages: Vec<String> = Vec::new();
        let mut usage = UsageStats::default();
        let mut stream_error: Option<String> = None;

        loop {
            tokio::select! {
                _ = req.cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(LegatusError::Cancelled(format!("codex CLI worker '{}' cancelled", req.agent_name)));
                }
                line_res = reader.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Some(ev) = parse_codex_jsonl_line(&line) {
                                if let Some(tid) = ev.thread_id {
                                    if let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::SessionStarted(tid.clone()));
                                    }
                                    thread_id = Some(tid);
                                }
                                if let Some(delta) = ev.text_delta {
                                    if let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::TextDelta(delta.clone()));
                                    }
                                    collected_messages.push(delta);
                                }
                                if let Some((tool_name, summary)) = ev.tool_use
                                    && let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::ToolUse { name: tool_name, summary });
                                    }
                                if let Some(log) = ev.log
                                    && let Some(sink) = &req.stream_sink {
                                        sink(StreamSignal::Log(log));
                                    }
                                if let Some(u) = ev.usage {
                                    usage.add_assign(&u);
                                }
                                if let Some(err) = ev.error {
                                    stream_error = Some(err);
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = child.kill().await;
                            return Err(LegatusError::provider_err(
                                &self.name,
                                format!("error reading codex stdout: {e}"),
                                true,
                            ));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed waiting on codex CLI: {e}"), true)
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
                format!("codex CLI exited with status {status}")
            };
            let retryable = is_retryable(&msg);
            return Err(LegatusError::provider_err(&self.name, msg, retryable));
        }

        // Prefer `-o <file>` output if present and non-empty; fall back to collected JSONL messages.
        let file_content = std::fs::read_to_string(&output_path).unwrap_or_default();
        let content = if !file_content.trim().is_empty() {
            file_content.trim().to_string()
        } else {
            collected_messages.join("\n\n").trim().to_string()
        };

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: selected_model.unwrap_or("codex-cli").to_string(),
            content,
            session_id: thread_id,
            usage,
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({
                "cli": "codex",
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
        || lower.contains("connection")
}
