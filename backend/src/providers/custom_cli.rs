use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use async_trait::async_trait;
use serde_json::json;
use std::process::Stdio;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Generic configurable CLI agent driver (supports `opencode`, `pi`, `gemini`, `aider`, or custom scripts).
pub struct CustomCliBackend {
    name: String,
    config: ProviderConfig,
}

impl CustomCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }
}

#[async_trait]
impl ModelBackend for CustomCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::CustomCli
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        let Some(bin) = self.config.binary.as_deref() else {
            return (false, "no `binary` configured".to_string());
        };
        match which::which(bin) {
            Ok(p) => (true, format!("CLI binary ready at {}", p.display())),
            Err(_) => (false, format!("binary '{bin}' not found in PATH")),
        }
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let start = Instant::now();
        let bin = self.config.binary.as_deref().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "custom_cli missing `binary` config", false)
        })?;
        let resolved = which::which(bin).map_err(|_| {
            LegatusError::provider_err(
                &self.name,
                format!("custom CLI binary '{bin}' not found in PATH"),
                false,
            )
        })?;

        let model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref())
            .unwrap_or("");
        let sys = req.system_prompt.as_deref().unwrap_or("");
        let cwd = req.working_dir.as_deref().unwrap_or(".");

        let mut cmd = Command::new(resolved);
        for tmpl in &self.config.args_template {
            let rendered = tmpl
                .replace("{prompt}", &req.prompt)
                .replace("{model}", model)
                .replace("{system_prompt}", sys)
                .replace("{working_dir}", cwd);
            cmd.arg(rendered);
        }
        for extra in &self.config.extra_args {
            cmd.arg(extra);
        }
        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }

        cmd.stdin(if self.config.stdin_prompt {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            LegatusError::provider_err(&self.name, format!("failed spawning '{bin}': {e}"), true)
        })?;

        if self.config.stdin_prompt
            && let Some(mut stdin) = child.stdin.take() {
                let full_prompt = if sys.trim().is_empty() {
                    req.prompt.clone()
                } else {
                    format!("{sys}\n\n{}", req.prompt)
                };
                tokio::spawn(async move {
                    let _ = stdin.write_all(full_prompt.as_bytes()).await;
                    let _ = stdin.shutdown().await;
                });
            }

        let stdout = child.stdout.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing stdout", false)
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LegatusError::provider_err(&self.name, "failed capturing stderr", false)
        })?;

        let stderr_task = tokio::spawn(async move {
            let mut s = String::new();
            let mut r = stderr;
            let _ = r.read_to_string(&mut s).await;
            s
        });

        let mut reader = BufReader::new(stdout).lines();
        let mut out = String::new();
        loop {
            tokio::select! {
                _ = req.cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(LegatusError::Cancelled(format!("custom CLI worker '{}' cancelled", req.agent_name)));
                }
                line = reader.next_line() => {
                    match line {
                        Ok(Some(l)) => {
                            if let Some(sink) = &req.stream_sink {
                                sink(StreamSignal::TextDelta(l.clone()));
                            }
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(&l);
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = child.kill().await;
                            return Err(LegatusError::provider_err(&self.name, format!("read error: {e}"), true));
                        }
                    }
                }
            }
        }

        let status = child.wait().await.map_err(|e| {
            LegatusError::provider_err(&self.name, format!("wait error: {e}"), true)
        })?;
        let stderr_text = stderr_task.await.unwrap_or_default();
        if !status.success() {
            let msg = if !stderr_text.trim().is_empty() {
                stderr_text.trim().to_string()
            } else {
                format!("custom CLI '{bin}' exited with {status}")
            };
            return Err(LegatusError::provider_err(&self.name, msg, false));
        }

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: if model.is_empty() {
                bin.to_string()
            } else {
                model.to_string()
            },
            content: out.trim().to_string(),
            session_id: None,
            usage: UsageStats {
                num_turns: 1,
                ..Default::default()
            },
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({ "cli": bin }),
        })
    }
}
