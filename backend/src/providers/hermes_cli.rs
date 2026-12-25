use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::Value;
use tokio::process::Command;

const LABEL: &str = "Hermes";

/// Runs Hermes headless: `hermes chat --query-file - --oneshot --format stream-json`.
pub struct HermesCliBackend {
    name: String,
    config: ProviderConfig,
}

impl HermesCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("hermes")
    }
}

/// Reads one line of `hermes chat --format stream-json`.
pub fn parse_hermes_stream_line(line: &str) -> Option<CliEvent> {
    let val: Value = serde_json::from_str(line.trim()).ok().filter(Value::is_object)?;
    let string = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    let mut ev = CliEvent {
        session_id: string(val.get("session_id")),
        ..Default::default()
    };

    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "system" => ev.model = string(val.get("model")),
        "text" => ev.text = string(val.get("text")).map(Text::Part),
        "thinking" | "reasoning" => ev.thinking = Some(string(val.get("text")).unwrap_or_default()),
        kind @ ("tool_use" | "tool_result") => {
            let name = string(val.get("name")).unwrap_or_else(|| "tool".into());
            ev.tools.push(ToolEvent {
                id: string(val.get("tool_call_id")).unwrap_or_else(|| name.clone()),
                summary: val.get("input").map(|i| tool::summarize(&name, i)).unwrap_or_default(),
                name,
                done: (kind == "tool_result").then(|| ToolDone {
                    ok: val.get("is_error").and_then(Value::as_bool) != Some(true),
                    output: tool::output_text(val.get("output").unwrap_or(&Value::Null)),
                }),
            });
        }
        "result" => {
            ev.final_text = string(val.get("text"));
            let code = val.get("exit_code").and_then(Value::as_i64).unwrap_or(0);
            ev.error = string(val.get("error")).or_else(|| (code != 0).then(|| format!("ended with code {code}")));
            if let Some(tokens) = val.get("tokens") {
                let used = |key: &str| tokens.get(key).and_then(Value::as_u64).unwrap_or(0);
                ev.usage = Some(Usage::Total(UsageStats {
                    input_tokens: used("input"),
                    output_tokens: used("output"),
                    cached_tokens: used("cache_read"),
                    cost_usd: 0.0,
                    num_turns: 1,
                }));
            }
        }
        _ => {}
    }
    Some(ev)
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
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        cmd.args(["chat", "--query-file", "-", "--oneshot", "--format", "stream-json"]);
        cmd.args(["--source", "tool", "--accept-hooks"]);

        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model {
            cmd.arg("--model").arg(model);
        }
        if let Some(service) = &self.config.cli_provider {
            cmd.arg("--provider").arg(service);
        }
        if let Some(effort) = &self.config.effort {
            cmd.arg("--reasoning").arg(effort);
        }
        if let Some(toolsets) = &self.config.toolsets {
            cmd.arg("--toolsets").arg(toolsets);
        }
        if let Some(turns) = self.config.max_turns {
            cmd.arg("--max-turns").arg(turns.to_string());
        }
        if let Some(dir) = &req.working_dir {
            cmd.arg("--in").arg(dir).current_dir(dir);
        }
        if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree");
        }
        if let Some(session) = &req.resume_session_id {
            cmd.arg("--resume").arg(session);
        }
        if self.config.yolo {
            cmd.arg("--yolo");
        }
        cmd.args(&self.config.extra_args);

        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: Some(cli::with_instructions(&req)),
            parse: parse_hermes_stream_line,
            model,
            answer_file: None,
            prefer_last_message: false,
        }
        .run(&req)
        .await
    }
}
