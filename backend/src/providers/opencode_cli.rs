use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::Value;
use tokio::process::Command;

const LABEL: &str = "OpenCode";

/// Runs OpenCode headless: `opencode run --format json`.
pub struct OpenCodeCliBackend {
    name: String,
    config: ProviderConfig,
}

impl OpenCodeCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("opencode")
    }
}

/// Reads one line of `opencode run --format json`.
pub fn parse_opencode_line(line: &str) -> Option<CliEvent> {
    let val: Value = serde_json::from_str(line.trim()).ok().filter(Value::is_object)?;
    let string = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    let delta_string = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let part = val.get("part").unwrap_or(&Value::Null);
    let mut ev = CliEvent {
        session_id: string(val.get("sessionID")),
        ..Default::default()
    };

    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "text" => ev.text = delta_string(part.get("text")).map(Text::Whole),
        "reasoning" => ev.thinking = Some(delta_string(part.get("text")).unwrap_or_default()),
        "tool_use" => {
            let state = part.get("state").unwrap_or(&Value::Null);
            let status = state.get("status").and_then(Value::as_str).unwrap_or("");
            let name = string(part.get("tool")).unwrap_or_else(|| "tool".into());
            let is_run = tool::ToolKind::of(&name) == tool::ToolKind::Run;
            let exit_ok = !is_run
                || state
                    .pointer("/metadata/metadata/exit")
                    .or_else(|| state.pointer("/metadata/exit"))
                    .or_else(|| state.pointer("/metadata/exitCode"))
                    .or_else(|| state.pointer("/metadata/exit_code"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    == 0;
            ev.tools.push(ToolEvent {
                id: string(part.get("id").or_else(|| part.get("callID"))).unwrap_or_else(|| name.clone()),
                summary: tool::summarize(&name, state.get("input").unwrap_or(&Value::Null)),
                name,
                done: matches!(status, "completed" | "error").then(|| ToolDone {
                    ok: status == "completed" && exit_ok,
                    output: tool::output_text(
                        state.get("output").or_else(|| state.get("error")).unwrap_or(&Value::Null),
                    ),
                }),
            });
        }
        "step_finish" => {
            let used = |path: &str| part.pointer(path).and_then(Value::as_u64).unwrap_or(0);
            ev.usage = Some(Usage::Step(UsageStats {
                input_tokens: used("/tokens/input"),
                output_tokens: used("/tokens/output") + used("/tokens/reasoning"),
                cached_tokens: used("/tokens/cache/read"),
                cost_usd: part.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                num_turns: 1,
            }));
        }
        "error" => {
            ev.error = string(val.pointer("/error/data/message"))
                .or_else(|| string(val.pointer("/error/message")))
                .or_else(|| string(val.pointer("/error/name")))
                .or_else(|| Some(val.get("error").unwrap_or(&val).to_string()));
        }
        _ => {}
    }
    Some(ev)
}

#[async_trait]
impl ModelBackend for OpenCodeCliBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpencodeCli
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        cmd.args(["run", "--format", "json"]);
        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model {
            cmd.arg("--model").arg(model);
        }
        if self.config.yolo || self.config.dangerously_skip_permissions {
            cmd.arg("--auto");
        }
        if let Some(session) = &req.resume_session_id {
            cmd.arg("--session").arg(cli::valid_session_id(session)?);
        } else if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree");
        }
        cmd.args(&self.config.extra_args);
        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }

        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: Some(cli::with_instructions(&req)),
            parse: parse_opencode_line,
            model,
            answer_file: None,
            prefer_last_message: true,
            temp_files: Vec::new(),
        }
        .run(&req)
        .await
    }
}
