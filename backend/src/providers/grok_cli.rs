use crate::config::{ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use crate::providers::cli::{self, CliEvent, CliJob, Text, ToolDone, ToolEvent, Usage};
use crate::providers::tool::ToolKind;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, tool};
use async_trait::async_trait;
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::process::Command;

const LABEL: &str = "Grok Build";

/// Runs Grok Build headless: `grok --prompt-file <file> --output-format stream-json`.
pub struct GrokCliBackend {
    name: String,
    config: ProviderConfig,
}

impl GrokCliBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config }
    }

    fn binary(&self) -> &str {
        self.config.binary.as_deref().unwrap_or("grok")
    }
}

/// Reads one line of `grok --output-format stream-json --include-partial-messages`.
pub fn parse_grok_stream_line(line: &str) -> Option<CliEvent> {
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
        session_id: string(val.get("session_id").or_else(|| val.get("conversation_id"))),
        ..Default::default()
    };

    let kind = val.get("type").or_else(|| val.get("event")).and_then(Value::as_str).unwrap_or("");
    match kind {
        "system" | "init" | "session.started" => ev.model = string(val.get("model")),
        "thinking" => ev.thinking = Some(delta_string(val.get("text")).unwrap_or_default()),
        "stream_event" | "content_block_delta" | "text_delta" | "delta" => {
            let words = val
                .pointer("/event/delta/text")
                .or_else(|| val.pointer("/delta/text"))
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("text"));
            ev.text = delta_string(words).map(Text::Part);
        }
        "assistant" | "message" => {
            let message = val.get("message").unwrap_or(&val);
            ev.model = string(message.get("model"));
            let mut words = String::new();
            match message.get("content") {
                Some(Value::String(s)) => words.push_str(s),
                Some(Value::Array(blocks)) => {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                words.push_str(block.get("text").and_then(Value::as_str).unwrap_or(""));
                            }
                            Some("tool_use" | "tool_call") => ev.tools.push(started(block)),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if !words.is_empty() {
                // Every message is sent in pieces, and then once more as a whole. Only the last
                // one can be told from a piece, because it carries no timestamp.
                let stamped = val.get("timestamp_ms").is_some();
                ev.text = Some(if stamped { Text::PartOrWhole(words) } else { Text::Whole(words) });
            }
        }
        "tool_use" | "tool_call" | "tool.started" => ev.tools.push(tool_call(&val)),
        "result" | "done" | "turn.completed" => {
            let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");
            let failed = val.get("is_error").and_then(Value::as_bool) == Some(true)
                || subtype.starts_with("error");
            let text = string(val.get("result").or_else(|| val.get("response")).or_else(|| val.get("text")));
            if failed {
                ev.error = string(val.get("error"))
                    .or(text)
                    .or_else(|| (!subtype.trim().is_empty()).then(|| subtype.replace('_', " ")))
                    .or_else(|| Some("the turn failed".into()));
            } else {
                ev.final_text = val
                    .get("structured_output")
                    .filter(|v| !v.is_null())
                    .map(Value::to_string)
                    .or(text);
            }
            if let Some(usage) = val.get("usage") {
                let used = |keys: &[&str]| keys.iter().find_map(|k| usage.get(*k).and_then(Value::as_u64)).unwrap_or(0);
                ev.usage = Some(Usage::Total(UsageStats {
                    input_tokens: used(&["inputTokens", "input_tokens", "prompt_tokens"]),
                    output_tokens: used(&["outputTokens", "output_tokens", "completion_tokens"]),
                    cached_tokens: used(&["cacheReadTokens", "cache_read_input_tokens", "cached_tokens"]),
                    cost_usd: val
                        .get("total_cost_usd")
                        .or_else(|| usage.get("cost_usd"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    num_turns: val.get("num_turns").and_then(Value::as_u64).unwrap_or(1) as u32,
                }));
            }
        }
        "error" => {
            ev.error = string(val.get("message").or_else(|| val.get("error"))).or_else(|| Some(val.to_string()));
        }
        _ => {}
    }
    Some(ev)
}

/// `{"tool_call": {"shellToolCall": {"args": {…}, "result": {…}}}, "call_id": …}` for some
/// tools, `{"tool_call": {"function": {"name": …, "arguments": "{…}", "result": {…}}}, …}`
/// for the others.
fn tool_call(val: &Value) -> ToolEvent {
    let call = val.get("tool_call").and_then(Value::as_object).and_then(|calls| {
        if let Some(call) = calls.get("function") {
            let name = call.get("name").and_then(Value::as_str)?;
            return Some((name, call, arguments(call.get("arguments"))));
        }
        let (name, call) = calls.iter().find(|(_, v)| v.get("args").is_some() || v.get("result").is_some())?;
        Some((name.trim_end_matches("ToolCall"), call, arguments(call.get("args"))))
    });
    let Some((name, call, input)) = call else {
        return started(val);
    };
    let done = (val.get("subtype").and_then(Value::as_str) == Some("completed")).then(|| {
        let result = call.get("result").unwrap_or(&Value::Null);
        let success = result.get("success");
        let exit_code = success.and_then(|s| s.get("exitCode").or_else(|| s.get("exit_code"))).and_then(Value::as_i64);
        let output = tool::output_text(success.or_else(|| result.get("error")).unwrap_or(result));
        let wrapping = |line: &&str| !line.starts_with("<workspace_result") && *line != "</workspace_result>";
        ToolDone {
            // A search that finds nothing ends with 1, and has not failed.
            ok: success.is_some() && (ToolKind::of(name) != ToolKind::Run || exit_code.unwrap_or(0) == 0),
            output: output.lines().filter(wrapping).collect::<Vec<_>>().join("\n"),
        }
    });
    ToolEvent {
        id: val.get("call_id").and_then(Value::as_str).unwrap_or(name).to_string(),
        name: name.to_string(),
        summary: tool::summarize(name, &input),
        done,
    }
}

/// What a tool was given, which may be JSON inside of a string.
fn arguments(given: Option<&Value>) -> Value {
    match given {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
        Some(value) => value.clone(),
        None => Value::Null,
    }
}

/// The plain `{"name": …, "input": …}` shape.
fn started(val: &Value) -> ToolEvent {
    let string = |keys: &[&str]| keys.iter().find_map(|k| val.get(*k).and_then(Value::as_str));
    let name = string(&["name", "tool_name"]).unwrap_or("tool").to_string();
    let input = arguments(val.get("input").or_else(|| val.get("arguments")));
    ToolEvent {
        id: string(&["id", "call_id"]).unwrap_or(&name).to_string(),
        summary: tool::summarize(&name, &input),
        name,
        done: None,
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
        cli::presence(self.binary())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let mut cmd = Command::new(cli::locate(&self.name, LABEL, self.binary())?);
        let prompt = NamedTempFile::new()?;
        std::fs::write(prompt.path(), &req.prompt)?;
        let prompt_temp = prompt.into_temp_path();

        cmd.arg("--prompt-file").arg(&*prompt_temp);
        cmd.args(["--output-format", "stream-json", "--include-partial-messages", "--no-alt-screen"]);
        // Added to Grok's own instructions, not in place of them.
        if let Some(rules) = &req.system_prompt
            && !rules.trim().is_empty()
        {
            cmd.arg(format!("--rules={rules}"));
        }
        let model = req.model_override.clone().or_else(|| self.config.model.clone());
        if let Some(model) = &model {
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
        if let Some(turns) = self.config.max_turns {
            cmd.arg("--max-turns").arg(turns.to_string());
        }
        if let Some(dir) = &req.working_dir {
            cmd.arg("--cwd").arg(dir).current_dir(dir);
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

        CliJob {
            provider: &self.name,
            label: LABEL,
            command: cmd,
            stdin: None,
            parse: parse_grok_stream_line,
            model,
            answer_file: None,
            // Its summary field glues all messages together without a space.
            prefer_last_message: true,
            temp_files: vec![prompt_temp],
        }
        .run(&req)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files are read, searched and changed with messages of another shape than commands.
    #[test]
    fn both_shapes_of_a_tool_call_are_understood() {
        let read = |line: &str| parse_grok_stream_line(line).unwrap().tools.remove(0);
        let edit = read(
            r#"{"type":"tool_call","subtype":"started","call_id":"1","tool_call":{"function":{"name":"search_replace","arguments":"{\"file_path\":\"a.txt\",\"old_string\":\"two\",\"new_string\":\"2\"}"}}}"#,
        );
        assert_eq!((edit.name.as_str(), edit.summary.as_str()), ("search_replace", "a.txt (+1 −1)"));
        assert!(edit.done.is_none());

        let edited = read(
            r#"{"type":"tool_call","subtype":"completed","call_id":"1","tool_call":{"function":{"name":"search_replace","arguments":"{\"file_path\":\"a.txt\"}","result":{"success":{"type":"SearchReplace","EditsApplied":{"absolute_path":"/w/a.txt","edits":{"details":[]}}}}}}}"#,
        );
        let done = edited.done.unwrap();
        assert!(done.ok && done.output.is_empty(), "{}", done.output);

        // Nothing found. The bytes are `<workspace_result>`, a line, and the closing tag.
        let text = "<workspace_result workspace_path=\"/w\">\nNo matches found\n</workspace_result>";
        let line = serde_json::json!({
            "type": "tool_call", "subtype": "completed", "call_id": "2",
            "tool_call": {"function": {
                "name": "grep", "arguments": "{\"pattern\":\"x\",\"path\":\"/w\"}",
                "result": {"success": {"type": "GrepSearch", "stdout": text.as_bytes(), "exit_code": 1}},
            }},
        });
        let search = read(&line.to_string());
        let done = search.done.unwrap();
        assert_eq!((search.summary.as_str(), done.ok, done.output.as_str()), ("x in /w", true, "No matches found"));

        let shell = read(
            r#"{"type":"tool_call","subtype":"completed","call_id":"3","tool_call":{"shellToolCall":{"args":{"command":"false"},"result":{"success":{"stdout":"","exitCode":1}}}}}"#,
        );
        assert_eq!((shell.name.as_str(), shell.summary.as_str()), ("shell", "false"));
        assert!(!shell.done.unwrap().ok);
    }
}
