use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;

const LABEL: &str = "Antigravity";

/// Runs Antigravity headless: `agy --input-format stream-json --output-format stream-json`.
pub struct AgyCliBackend {
    name: String,
    config: ProviderConfig,
}

impl AgyCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("agy")
    }
}

/// Reads one line of `agy --output-format stream-json`.
pub fn parse_agy_stream_line(line: &str) -> Option<CliEvent> {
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
    let mut ev = CliEvent {
        session_id: string(
            val.get("conversation_id")
                .or_else(|| val.pointer("/step_update/conversation_id"))
                .or_else(|| val.pointer("/result/conversation_id")),
        ),
        ..Default::default()
    };

    match val.get("event").and_then(Value::as_str) {
        Some("init") => ev.model = string(val.pointer("/init/model")),
        Some("step_update") => {
            let step = val.get("step_update").unwrap_or(&Value::Null);
            match step.get("step_type").and_then(Value::as_str) {
                Some("tool") => ev.tools.push(tool_step(step)),
                Some("thinking" | "reasoning") => {
                    ev.thinking = Some(delta_string(step.get("text_delta")).unwrap_or_default());
                }
                Some("agent_response") | None => {
                    ev.text = delta_string(step.get("text_delta")).map(Text::Part);
                }
                _ => {}
            }
        }
        Some("result") => read_result(val.get("result").unwrap_or(&Value::Null), &mut ev),
        // `--output-format json` prints the result alone, with no `"event"` wrapper.
        None if val.get("status").is_some() => read_result(&val, &mut ev),
        _ => {}
    }
    Some(ev)
}

fn tool_step(step: &Value) -> ToolEvent {
    let info = step.get("tool_info").unwrap_or(&Value::Null);
    let name = step
        .get("tool_name")
        .or_else(|| info.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_string();
    let state = step.get("state").and_then(Value::as_str).unwrap_or("");
    let done = matches!(
        state,
        "DONE" | "COMPLETED" | "FAILED" | "ERROR" | "CANCELLED" | "DENIED" | "SKIPPED"
    );
    let output = tool::output_text(info.get("output").unwrap_or(&Value::Null));
    let is_run = tool::ToolKind::of(&name) == tool::ToolKind::Run;
    // Command output starts with "Command exited with code 0.\n\nCommand output:\n".
    let exit = is_run.then(|| {
        output
            .strip_prefix("Command exited with code ")
            .and_then(|rest| rest.split('.').next())
            .and_then(|code| code.parse::<i32>().ok())
    }).flatten();
    let shown = if is_run && exit.is_some() {
        if let Some((_, text)) = output.split_once("Command output:\n") {
            text.to_string()
        } else if let Some((_, rest)) = output.split_once('\n') {
            rest.trim_start_matches('\n').to_string()
        } else {
            String::new()
        }
    } else {
        output
    };
    ToolEvent {
        id: step.get("step_index").map(Value::to_string).unwrap_or_else(|| name.clone()),
        summary: tool::summarize(&name, info.get("parameters").unwrap_or(&Value::Null)),
        name,
        done: done.then(|| ToolDone {
            ok: matches!(state, "DONE" | "COMPLETED") && exit.unwrap_or(0) == 0,
            output: shown,
        }),
    }
}

fn read_result(result: &Value, ev: &mut CliEvent) {
    let status = result.get("status").and_then(Value::as_str).unwrap_or("SUCCESS");
    let text = |key: &str| {
        result
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    if status != "SUCCESS" {
        ev.error = text("error")
            .or_else(|| Some(format!("ended with status {status}")));
    } else {
        ev.final_text = result
            .get("structured_output")
            .filter(|v| !v.is_null())
            .map(Value::to_string)
            .or_else(|| text("response"));
    }
    if let Some(usage) = result.get("usage") {
        let used = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        ev.usage = Some(Usage::Total(UsageStats {
            input_tokens: used("input_tokens"),
            output_tokens: used("output_tokens"),
            cached_tokens: used("cache_read_tokens"),
            cost_usd: 0.0,
            num_turns: result.get("num_turns").and_then(Value::as_u64).unwrap_or(1) as u32,
        }));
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
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        cmd.args(["--input-format", "stream-json", "--output-format", "stream-json", "--disable-slash-commands"]);

        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model {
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
        if let Some(conversation) = &req.resume_session_id {
            cmd.arg("--conversation").arg(cli::valid_session_id(conversation)?);
        }
        if let Some(schema) = &req.json_schema {
            cmd.arg("--json-schema").arg(schema.to_string());
        }
        cmd.args(&self.config.extra_args);
        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }

        let message = json!({
            "event": "user",
            "message": { "content": cli::with_instructions(&req) }
        });
        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: Some(format!("{message}\n")),
            parse: parse_agy_stream_line,
            model,
            answer_file: None,
            prefer_last_message: false,
            temp_files: Vec::new(),
        }
        .run(&req)
        .await
    }
}
