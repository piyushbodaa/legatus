use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::process::Command;

const LABEL: &str = "Muse Code";

/// Runs Muse Code headless: `muse exec --json`.
pub struct MuseCliBackend {
    name: String,
    config: ProviderConfig,
}

impl MuseCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("muse")
    }
}

/// Reads one record of `muse exec --json`.
pub fn parse_muse_jsonl_line(line: &str) -> Option<CliEvent> {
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
    let payload = val.get("payload").unwrap_or(&Value::Null);
    let mut ev = CliEvent::default();
    if val.pointer("/stream/kind").and_then(Value::as_str) == Some("session") {
        ev.session_id = string(val.pointer("/stream/id"));
    }

    match val.get("payload_type").and_then(Value::as_str).unwrap_or("") {
        "run.model.configured" => ev.model = string(payload.get("model_id")),
        "run.output.delta" => {
            ev.text = delta_string(payload.get("text").or_else(|| payload.get("delta"))).map(Text::Part);
        }
        "run.reasoning.delta" | "run.thinking.delta" => {
            ev.thinking = Some(delta_string(payload.get("text")).unwrap_or_default());
        }
        // `{"operation": "tool:bash", "idempotency_key": "tool:call_…"}` when a tool starts.
        "task.lifecycle.side_effect_intent" => {
            let event = payload.get("event").unwrap_or(&Value::Null);
            let name = event.get("operation").and_then(Value::as_str).and_then(|o| o.strip_prefix("tool:"));
            let id = event.get("idempotency_key").and_then(Value::as_str).and_then(|k| k.strip_prefix("tool:"));
            if let (Some(name), Some(id)) = (name, id) {
                ev.tools.push(ToolEvent { id: id.into(), name: name.into(), ..Default::default() });
            }
        }
        // What the tool was asked to do is only known once it has finished.
        "tool.result" => {
            let name = string(payload.pointer("/correlation_facts/tool_name")).unwrap_or_else(|| "tool".into());
            let outcome = payload.pointer("/correlation_facts/outcome").and_then(Value::as_str);
            let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
            let detail: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            let is_run = tool::ToolKind::of(&name) == tool::ToolKind::Run;
            ev.tools.push(ToolEvent {
                id: string(payload.get("call_id")).unwrap_or_else(|| name.clone()),
                summary: if detail.is_object() { tool::summarize(&name, &detail) } else { String::new() },
                name,
                done: Some(ToolDone {
                    ok: outcome.is_none_or(|o| o == "success")
                        && (!is_run || detail.get("exit_code").and_then(Value::as_i64).unwrap_or(0) == 0),
                    output: tool::output_text(&Value::String(text.to_string())),
                }),
            });
        }
        "run.usage" => {
            let models = payload.get("models").and_then(Value::as_array);
            let sum = |key: &str| -> u64 {
                models.into_iter().flatten().filter_map(|m| m.get(key).and_then(Value::as_u64)).sum()
            };
            ev.model = string(models.and_then(|m| m.first()).and_then(|m| m.get("model")));
            ev.usage = Some(Usage::Total(UsageStats {
                input_tokens: sum("input_tokens"),
                output_tokens: sum("output_tokens"),
                cached_tokens: sum("cached_tokens"),
                cost_usd: 0.0,
                num_turns: payload.get("calls").and_then(Value::as_u64).unwrap_or(1) as u32,
            }));
        }
        "run.terminal.completed" => ev.final_text = string(payload.get("text")),
        ended @ ("run.terminal.failed" | "run.terminal.cancelled" | "run.terminal.error") => {
            ev.error = ["reason", "error", "message"]
                .iter()
                .find_map(|k| string(payload.get(*k)))
                .or_else(|| string(payload.pointer("/error/message")))
                .or_else(|| string(payload.pointer("/error/reason")))
                .or_else(|| Some(ended.replace("run.terminal.", "the run ")));
        }
        _ => {}
    }
    Some(ev)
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
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        let mut temp_files = Vec::new();
        let prompt = NamedTempFile::new()?;
        std::fs::write(prompt.path(), cli::with_instructions(&req))?;
        let prompt_temp = prompt.into_temp_path();

        cmd.args(["exec", "--json", "--prompt-file"]).arg(&*prompt_temp);
        temp_files.push(prompt_temp);
        cmd.args(["--disable-reminders", "--disable-request-user-input"]);
        let service = self.config.cli_provider.as_deref().unwrap_or("meta");
        cmd.arg("--provider").arg(service);

        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model
            && service != "echo"
        {
            cmd.arg("--model").arg(model);
        }
        if let Some(effort) = &self.config.effort {
            cmd.arg("--reasoning-effort").arg(effort);
        }
        if let Some(dir) = &req.working_dir {
            cmd.arg("--workspace").arg(dir).current_dir(dir);
        }
        if let Some(session) = &req.resume_session_id {
            cmd.arg("--session-id").arg(cli::valid_session_id(session)?);
        } else if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.args(["--worktree", "create"]);
        }
        if let Some(schema) = &req.json_schema
            && service == "meta"
        {
            let file = NamedTempFile::new()?;
            std::fs::write(file.path(), serde_json::to_vec(schema)?)?;
            let schema_temp = file.into_temp_path();
            cmd.arg("--output-schema").arg(&*schema_temp);
            temp_files.push(schema_temp);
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
        cmd.args(&self.config.extra_args);

        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: None,
            parse: parse_muse_jsonl_line,
            model,
            answer_file: None,
            prefer_last_message: false,
            temp_files,
        }
        .run(&req)
        .await
    }
}
