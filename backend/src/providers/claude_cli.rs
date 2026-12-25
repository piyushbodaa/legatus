use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::Value;
use tokio::process::Command;

const LABEL: &str = "Claude Code";

/// Runs Claude Code headless: `claude -p --output-format stream-json`.
pub struct ClaudeCliBackend {
    name: String,
    config: ProviderConfig,
}

impl ClaudeCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("claude")
    }
}

/// Reads one line of `claude --output-format stream-json --include-partial-messages`.
pub fn parse_claude_stream_line(line: &str) -> Option<CliEvent> {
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
        session_id: string(val.get("session_id")),
        ..Default::default()
    };
    // Agents that Claude starts by itself report on the same stream. Their tools are
    // worth showing, their words belong to somebody else's message.
    let own_words = val.get("parent_tool_use_id").is_none_or(Value::is_null);

    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "system" => ev.model = string(val.get("model")),
        "stream_event" if own_words => {
            let event = val.get("event").unwrap_or(&Value::Null);
            if event.pointer("/content_block/type").and_then(Value::as_str) == Some("thinking") {
                ev.thinking = Some(String::new());
            }
            if let Some(words) = event.pointer("/delta/text").and_then(Value::as_str) {
                ev.text = Some(Text::Part(words.to_string()));
            }
            ev.thinking = delta_string(event.pointer("/delta/thinking")).or(ev.thinking);
        }
        "assistant" => {
            let message = val.get("message").unwrap_or(&Value::Null);
            ev.model = string(message.get("model")).filter(|m| m != "<synthetic>");
            let mut words = Vec::new();
            for block in message.get("content").and_then(Value::as_array).into_iter().flatten() {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") if own_words => {
                        words.extend(block.get("text").and_then(Value::as_str));
                    }
                    Some("tool_use") => {
                        let name = string(block.get("name")).unwrap_or_else(|| "tool".into());
                        let input = block.get("input").unwrap_or(&Value::Null);
                        ev.tools.push(ToolEvent {
                            id: string(block.get("id")).unwrap_or_else(|| name.clone()),
                            summary: tool::summarize(&name, input),
                            name,
                            done: None,
                        });
                    }
                    _ => {}
                }
            }
            if !words.is_empty() {
                ev.text = Some(Text::Whole(words.join("\n\n")));
            }
        }
        "user" => {
            for block in val.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                    ev.tools.push(ToolEvent {
                        id: string(block.get("tool_use_id")).unwrap_or_default(),
                        done: Some(ToolDone {
                            ok: block.get("is_error").and_then(Value::as_bool) != Some(true),
                            output: tool::output_text(block.get("content").unwrap_or(&Value::Null)),
                        }),
                        ..Default::default()
                    });
                }
            }
        }
        "result" => {
            let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");
            let failed = val.get("is_error").and_then(Value::as_bool) == Some(true)
                || subtype.starts_with("error");
            let text = string(val.get("result"));
            if failed {
                let errors_text = val.get("errors").and_then(|v| match v {
                    Value::Array(items) => {
                        let msgs: Vec<String> = items
                            .iter()
                            .filter_map(|item| {
                                item.as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(String::from)
                                    .or_else(|| {
                                        item.get("message")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(String::from)
                                    })
                            })
                            .collect();
                        (!msgs.is_empty()).then(|| msgs.join("; "))
                    }
                    Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                    _ => None,
                });
                ev.error = text
                    .or(errors_text)
                    .or_else(|| (!subtype.trim().is_empty()).then(|| subtype.replace('_', " ")))
                    .or_else(|| Some("the turn failed".into()));
            } else {
                ev.final_text = val
                    .get("structured_output")
                    .filter(|v| !v.is_null())
                    .map(Value::to_string)
                    .or(text);
            }
            let used = |key: &str| val.pointer(&format!("/usage/{key}")).and_then(Value::as_u64).unwrap_or(0);
            ev.usage = Some(Usage::Total(UsageStats {
                input_tokens: used("input_tokens") + used("cache_creation_input_tokens"),
                output_tokens: used("output_tokens"),
                cached_tokens: used("cache_read_input_tokens"),
                cost_usd: val.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(0.0),
                num_turns: val.get("num_turns").and_then(Value::as_u64).unwrap_or(1) as u32,
            }));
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
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);

        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model {
            cmd.arg("--model").arg(model);
        }
        if let Some(effort) = &self.config.effort {
            cmd.arg("--effort").arg(effort);
        }
        // Added to Claude Code's own instructions, which it needs to work well, not in place of them.
        if let Some(rules) = &req.system_prompt
            && !rules.trim().is_empty()
        {
            cmd.arg(format!("--append-system-prompt={rules}"));
        }
        if let Some(mode) = &self.config.permission_mode {
            cmd.arg("--permission-mode").arg(mode);
        }
        if !self.config.allowed_tools.is_empty() {
            cmd.arg("--allowedTools").arg(self.config.allowed_tools.join(","));
        }
        if !self.config.disallowed_tools.is_empty() {
            cmd.arg("--disallowedTools").arg(self.config.disallowed_tools.join(","));
        }
        if let Some(fallback) = &self.config.fallback_model {
            cmd.arg("--fallback-model").arg(fallback);
        }
        let budget = [req.max_budget_usd, self.config.max_budget_usd]
            .into_iter()
            .flatten()
            .filter(|b| b.is_finite() && *b > 0.0)
            .reduce(f64::min);
        if let Some(budget) = budget {
            cmd.arg("--max-budget-usd").arg(format!("{budget:.4}"));
        }
        if self.config.no_session_persistence {
            cmd.arg("--no-session-persistence");
        }
        if let Some(session) = &req.resume_session_id {
            cmd.arg("--resume").arg(cli::valid_session_id(session)?);
        } else if req.use_worktree.unwrap_or(self.config.use_worktree) {
            cmd.arg("--worktree");
        }
        if let Some(schema) = &req.json_schema {
            cmd.arg("--json-schema").arg(schema.to_string());
        }
        cmd.args(&self.config.extra_args);
        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }
        // Legatus may itself have been started from inside Claude Code.
        cmd.env_remove("CLAUDECODE");

        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: Some(req.prompt.clone()),
            parse: parse_claude_stream_line,
            model,
            answer_file: None,
            prefer_last_message: false,
            temp_files: Vec::new(),
        }
        .run(&req)
        .await
    }
}
