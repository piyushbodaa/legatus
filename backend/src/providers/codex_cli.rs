use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::process::Command;

const LABEL: &str = "Codex";

/// Runs Codex headless: `codex exec --json`.
pub struct CodexCliBackend {
    name: String,
    config: ProviderConfig,
}

impl CodexCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("codex")
    }
}

/// Reads one line of `codex exec --json`.
pub fn parse_codex_jsonl_line(line: &str) -> Option<CliEvent> {
    let val: Value = serde_json::from_str(line.trim()).ok().filter(Value::is_object)?;
    let string = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
    let mut ev = CliEvent::default();

    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "thread.started" => ev.session_id = string(val.get("thread_id")),
        kind @ ("item.started" | "item.updated" | "item.completed") => {
            let item = val.get("item").unwrap_or(&Value::Null);
            read_item(item, kind == "item.completed", &mut ev);
        }
        "turn.completed" => {
            let used = |key: &str| val.pointer(&format!("/usage/{key}")).and_then(Value::as_u64).unwrap_or(0);
            ev.usage = Some(Usage::Total(UsageStats {
                input_tokens: used("input_tokens"),
                output_tokens: used("output_tokens"),
                cached_tokens: used("cached_input_tokens"),
                cost_usd: 0.0,
                num_turns: 1,
            }));
        }
        "turn.failed" => {
            ev.error = string(val.pointer("/error/message"))
                .or_else(|| string(val.get("message")))
                .or_else(|| Some("the turn failed".into()));
        }
        "error" => {
            ev.error = string(val.get("message")).or_else(|| Some(val.to_string()));
        }
        _ => {}
    }
    Some(ev)
}

fn read_item(item: &Value, completed: bool, ev: &mut CliEvent) {
    let string = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let name = match kind {
        "agent_message" => {
            if completed && let Some(text) = string(item.get("text")).filter(|t| !t.is_empty()) {
                ev.text = Some(Text::Whole(text));
            }
            return;
        }
        "reasoning" => {
            ev.thinking = Some(string(item.get("text")).unwrap_or_default());
            return;
        }
        "mcp_tool_call" => string(item.get("tool").or_else(|| item.get("name"))).unwrap_or_else(|| "mcp".into()),
        // `tool_call` only announces the item that follows it.
        "command_execution" | "file_change" | "web_search" | "todo_list" => kind.to_string(),
        _ => return,
    };

    let input = match kind {
        "mcp_tool_call" => item.get("arguments").cloned().unwrap_or(Value::Null),
        "file_change" => json!({ "changes": item.get("changes").cloned().unwrap_or(Value::Null) }),
        _ => item.clone(),
    };
    let done = completed.then(|| ToolDone {
        ok: item.get("exit_code").and_then(Value::as_i64).unwrap_or(0) == 0
            && item.get("status").and_then(Value::as_str) != Some("failed"),
        output: string(item.get("aggregated_output"))
            .map(|o| tool::output_text(&Value::String(o)))
            .or_else(|| item.pointer("/result/content").map(tool::output_text))
            .unwrap_or_default(),
    });
    ev.tools.push(ToolEvent {
        id: string(item.get("id")).unwrap_or_else(|| name.clone()),
        summary: tool::summarize(&name, &input),
        name,
        done,
    });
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
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        let answer = NamedTempFile::new()?;
        let schema = match &req.json_schema {
            Some(schema) => {
                let file = NamedTempFile::new()?;
                std::fs::write(file.path(), serde_json::to_vec(schema)?)?;
                Some(file)
            }
            None => None,
        };

        cmd.arg("exec");
        if let Some(session) = &req.resume_session_id {
            // A resumed thread keeps its own sandbox, folder and worktree.
            cmd.arg("resume").arg(session);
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
            if let Some(file) = &schema {
                cmd.arg("--output-schema").arg(file.path());
            }
        }
        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model {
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
        cmd.arg("--json").arg("-o").arg(answer.path());
        cmd.args(&self.config.extra_args);
        // The prompt comes from standard input, so its length does not matter.
        cmd.arg("-");
        if let Some(dir) = &req.working_dir {
            cmd.current_dir(dir);
        }

        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: Some(cli::with_instructions(&req)),
            parse: parse_codex_jsonl_line,
            model,
            answer_file: Some(answer.path().to_path_buf()),
            prefer_last_message: true,
        }
        .run(&req)
        .await
    }
}
