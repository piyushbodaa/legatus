//! Describes a tool call the way a person would: what was done, and to what.
//!
//! Every CLI has its own name for the same few actions (`Bash`, `run_command`,
//! `shellToolCall`, `terminal`…), so they are sorted into one short list here.

use serde_json::Value;

/// Longest summary or output kept for one tool call, in characters.
const SUMMARY_CHARS: usize = 600;
const OUTPUT_CHARS: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Run,
    Read,
    Edit,
    Write,
    Search,
    List,
    Fetch,
    Plan,
    Delegate,
    Other,
}

impl ToolKind {
    pub fn of(name: &str) -> Self {
        // Fast zero-allocation tokenization into stack buffers for the vast majority of tool names.
        let mut flat = [0u8; 96];
        let mut flat_len = 0usize;
        let mut tok_ranges = [(0usize, 0usize); 16];
        let mut tok_count = 0usize;
        let mut tok_start = 0usize;
        let mut in_tok = false;
        let mut prev_lower = false;

        if name.is_ascii() && name.len() <= flat.len() {
            for &b in name.as_bytes() {
                if !b.is_ascii_alphanumeric() {
                    if in_tok && tok_count < tok_ranges.len() {
                        tok_ranges[tok_count] = (tok_start, flat_len);
                        tok_count += 1;
                    }
                    in_tok = false;
                    prev_lower = false;
                    continue;
                }
                if b.is_ascii_uppercase() && prev_lower && in_tok {
                    if tok_count < tok_ranges.len() {
                        tok_ranges[tok_count] = (tok_start, flat_len);
                        tok_count += 1;
                    }
                    tok_start = flat_len;
                } else if !in_tok {
                    tok_start = flat_len;
                    in_tok = true;
                }
                prev_lower = b.is_ascii_lowercase() || b.is_ascii_digit();
                flat[flat_len] = b.to_ascii_lowercase();
                flat_len += 1;
            }
            if in_tok && tok_count < tok_ranges.len() {
                tok_ranges[tok_count] = (tok_start, flat_len);
                tok_count += 1;
            }
            let n = std::str::from_utf8(&flat[..flat_len]).unwrap_or("");
            let tokens = &tok_ranges[..tok_count];
            let has_word = |words: &[&str]| {
                words
                    .iter()
                    .any(|w| tokens.iter().any(|&(s, e)| &n[s..e] == *w))
            };
            let has_phrase = |phrases: &[&str]| phrases.iter().any(|p| n.contains(p));
            return classify_tool(n, has_word, has_phrase);
        }

        let tokens = split_tokens(name);
        let n: String = tokens.concat();
        let has_word = |words: &[&str]| words.iter().any(|w| tokens.iter().any(|t| t == w));
        let has_phrase = |phrases: &[&str]| phrases.iter().any(|p| n.contains(p));
        classify_tool(&n, has_word, has_phrase)
    }

    /// "Running" while it happens, "Ran" once it is over.
    pub fn verb(self, done: bool) -> &'static str {
        match (self, done) {
            (Self::Run, false) => "Running",
            (Self::Run, true) => "Ran",
            (Self::Read, false) => "Reading",
            (Self::Read, true) => "Read",
            (Self::Edit, false) => "Editing",
            (Self::Edit, true) => "Edited",
            (Self::Write, false) => "Writing",
            (Self::Write, true) => "Wrote",
            (Self::Search, false) => "Searching",
            (Self::Search, true) => "Searched",
            (Self::List, false) => "Listing",
            (Self::List, true) => "Listed",
            (Self::Fetch, false) => "Looking up",
            (Self::Fetch, true) => "Looked up",
            (Self::Plan, false) => "Planning",
            (Self::Plan, true) => "Planned",
            (Self::Delegate, false) => "Delegating",
            (Self::Delegate, true) => "Delegated",
            (Self::Other, false) => "Using",
            (Self::Other, true) => "Used",
        }
    }
}

fn classify_tool(
    n: &str,
    has_word: impl Fn(&[&str]) -> bool,
    has_phrase: impl Fn(&[&str]) -> bool,
) -> ToolKind {
    // The order matters: `todo_write` is a plan, `web_search` is not a file search.
    if has_word(&["todo", "todos"]) || has_phrase(&["updateplan", "exitplan"]) {
        ToolKind::Plan
    } else if has_word(&["fetch", "browse", "webfetch", "websearch"])
        || has_phrase(&["websearch", "searchweb", "readurl", "openurl"])
    {
        ToolKind::Fetch
    } else if has_word(&["bash", "shell", "terminal", "exec"])
        || has_phrase(&["runcommand", "commandexecution", "shelltool", "terminaltool"])
        || matches!(n, "execute" | "executecommand" | "run")
    {
        ToolKind::Run
    } else if has_word(&["edit", "patch", "replace", "applypatch"])
        || has_phrase(&["filechange", "updatefile", "replacefile", "multireplace", "editfile"])
    {
        ToolKind::Edit
    } else if has_word(&["write"]) || has_phrase(&["createfile", "writefile", "writetofile"]) {
        ToolKind::Write
    } else if has_phrase(&["listdir", "listfiles"]) || matches!(n, "ls" | "list") {
        ToolKind::List
    } else if has_word(&["grep", "glob", "search", "find"]) {
        ToolKind::Search
    } else if has_word(&["read", "view"]) || has_phrase(&["fileread", "getfile", "readfile", "viewfile"]) {
        ToolKind::Read
    } else if has_word(&["subagent", "delegate", "task", "agent"]) {
        ToolKind::Delegate
    } else {
        ToolKind::Other
    }
}

fn split_tokens(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The part worth reading: the command, the file, the search words.
pub fn summarize(name: &str, input: &Value) -> String {
    let text = |names: &[&str]| -> Option<String> {
        names.iter().find_map(|name| match field(input, name)? {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Array(parts) => {
                let words: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
                (!words.is_empty()).then(|| words.join(" "))
            }
            _ => None,
        })
    };
    const COMMAND: &[&str] = &["command", "cmd", "commandline", "script", "code"];
    const FILE: &[&str] = &["filepath", "path", "absolutepath", "targetfile", "filename", "notebookpath", "file"];
    const WORDS: &[&str] = &["pattern", "query", "q", "regex"];
    const FOLDER: &[&str] =
        &["path", "searchpath", "searchdirectory", "directorypath", "targetdirectory", "directory"];

    let summary = match ToolKind::of(name) {
        ToolKind::Run => text(COMMAND).map(|c| unwrap_shell(&c)),
        ToolKind::Read | ToolKind::Write => text(FILE),
        ToolKind::Edit => text(FILE).or_else(|| changed_files(input)).map(|file| {
            match changed_lines(input) {
                Some((added, removed)) => format!("{file} (+{added} −{removed})"),
                None => file,
            }
        }),
        ToolKind::Search => match (text(WORDS), text(FOLDER)) {
            (Some(words), Some(folder)) => Some(format!("{words} in {folder}")),
            (words, folder) => words.or(folder),
        },
        ToolKind::List => text(FOLDER).or(Some(".".into())),
        ToolKind::Fetch => text(&["url", "query", "q"]),
        ToolKind::Plan => plan_progress(input),
        ToolKind::Delegate => text(&["description", "title", "prompt", "task"]),
        ToolKind::Other => None,
    };
    clip(&summary.unwrap_or_else(|| fields(input)), SUMMARY_CHARS)
}

/// A field by its name, however a CLI writes it: `file_path`, `filePath` and `FilePath` are
/// all `filepath`.
fn field<'a>(input: &'a Value, name: &str) -> Option<&'a Value> {
    let same = |key: &str| key.chars().filter(|c| *c != '_').map(|c| c.to_ascii_lowercase()).eq(name.chars());
    input.as_object()?.iter().find(|(key, value)| same(key) && !value.is_null()).map(|(_, value)| value)
}

/// A summary for somebody who stands in the folder the agent works in, which may be known by
/// more than one path. Commands are left as they were run.
pub fn seen_from(folders: &[String], name: &str, summary: &str) -> String {
    let kind = ToolKind::of(name);
    if kind == ToolKind::Run {
        return summary.to_string();
    }
    let mut seen = summary.to_string();
    for folder in folders
        .iter()
        .map(|f| f.trim_end_matches(['/', '\\']))
        .filter(|f| !f.is_empty())
    {
        seen = strip_folder_boundary(&seen, folder);
    }
    match kind {
        ToolKind::Search => seen.strip_suffix(" in .").map(String::from).unwrap_or(seen),
        ToolKind::List if matches!(seen.as_str(), "" | "." | "./" | ".\\") => "this folder".into(),
        _ => seen,
    }
}

/// Replaces `folder/` (or `folder\`) and exact `folder` tokens only at path/token boundaries,
/// never corrupting paths like `/var/tmp/app/main.rs` when `folder` is `/tmp/app`.
fn strip_folder_boundary(text: &str, folder: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(folder) {
        let prefix = &rest[..pos];
        let at_start = pos == 0
            || prefix.ends_with(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '(' | '[' | '\'' | '"'));
        if !at_start {
            out.push_str(&rest[..pos + folder.len()]);
            rest = &rest[pos + folder.len()..];
            continue;
        }
        let after = &rest[pos + folder.len()..];
        if let Some(child) = after.strip_prefix('/').or_else(|| after.strip_prefix('\\')) {
            out.push_str(prefix);
            rest = child;
        } else if after.is_empty()
            || after.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ')' | ']' | '\'' | '"'))
        {
            out.push_str(prefix);
            out.push('.');
            rest = after;
        } else {
            out.push_str(&rest[..pos + folder.len()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Tool output as plain text, shortened, without the wrapping some CLIs put around it.
pub fn output_text(value: &Value) -> String {
    let raw = match value {
        Value::Null => String::new(),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(inner @ Value::Object(_)) => object_output(&inner).unwrap_or_else(|| s.clone()),
            _ => s.clone(),
        },
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => object_output(value).unwrap_or_else(|| value.to_string()),
        other => other.to_string(),
    };
    let clean = crate::providers::cli::strip_ansi(&raw.replace("\r\n", "\n"));
    clip(clean.trim_end(), OUTPUT_CHARS)
}

fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
        Value::Array(items) => {
            if let Some(bytes) = items
                .iter()
                .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
                .collect::<Option<Vec<u8>>>()
            {
                let s = String::from_utf8_lossy(&bytes).into_owned();
                return (!s.trim().is_empty()).then_some(s);
            }
            let parts: Vec<&str> = items
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .filter(|s| !s.trim().is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        inner @ Value::Object(_) => object_output(inner),
        _ => None,
    }
}

fn object_output(value: &Value) -> Option<String> {
    let stdout = ["output", "stdout", "content", "text"]
        .iter()
        .find_map(|name| field(value, name).and_then(value_text));
    let stderr = ["stderr", "error", "message"]
        .iter()
        .find_map(|name| field(value, name).and_then(value_text));
    match (stdout, stderr) {
        (Some(out), Some(err)) if out.trim() != err.trim() => {
            return Some(format!("{}\n{}", out.trim_end(), err.trim_start()));
        }
        (Some(out), _) => return Some(out),
        (None, Some(err)) => return Some(err),
        (None, None) => {}
    }
    // Only treat empty output as intentionally silent when every key is a known tool envelope key
    // (never wipe genuine JSON payloads that happen to contain an `exit_code` field).
    const ENVELOPE_KEYS: &[&str] = &[
        "output",
        "stdout",
        "stderr",
        "content",
        "text",
        "error",
        "message",
        "exitcode",
        "editsapplied",
        "ok",
        "success",
        "status",
        "type",
        "durationms",
        "metadata",
    ];
    let map = value.as_object()?;
    let has_marker = ["exitcode", "editsapplied"].iter().any(|name| field(value, name).is_some());
    let all_envelope = map.keys().all(|k| {
        let norm: String = k.chars().filter(|c| *c != '_').map(|c| c.to_ascii_lowercase()).collect();
        ENVELOPE_KEYS.contains(&norm.as_str())
    });
    (has_marker && all_envelope).then(String::new)
}

/// `/usr/bin/bash -lc 'cargo test'` is just `cargo test` to the reader.
fn unwrap_shell(command: &str) -> String {
    let trimmed = command.trim();
    let Some((shell, rest)) = trimmed.split_once(char::is_whitespace) else {
        return command.to_string();
    };
    let rest = rest.trim_start();
    let Some((flag, after)) = rest.split_once(char::is_whitespace) else {
        return command.to_string();
    };
    let shell = shell.rsplit(['/', '\\']).next().unwrap_or(shell);
    if matches!(shell, "bash" | "zsh" | "sh" | "fish") && matches!(flag, "-lc" | "-c" | "-ic") {
        let body = after.trim();
        for quote in ['\'', '"'] {
            if body.len() >= 2 && body.starts_with(quote) && body.ends_with(quote) {
                let inner = &body[1..body.len() - 1];
                // Only unwrap when the outer quotes enclose a single quoted span.
                let mut escaped = false;
                let balanced = inner.chars().all(|c| {
                    if escaped {
                        escaped = false;
                        return true;
                    }
                    if quote == '"' && c == '\\' {
                        escaped = true;
                        return true;
                    }
                    c != quote
                });
                if balanced {
                    return inner.to_string();
                }
            }
        }
        return body.to_string();
    }
    command.to_string()
}

fn changed_files(input: &Value) -> Option<String> {
    let changes = input.get("changes").unwrap_or(input);
    let names: Vec<&str> = match changes {
        Value::Array(list) => list
            .iter()
            .filter_map(|c| c.get("path").and_then(Value::as_str))
            .collect(),
        Value::Object(map) if input.get("changes").is_some() => {
            map.keys().map(String::as_str).collect()
        }
        _ => Vec::new(),
    };
    match names.len() {
        0 => None,
        1..=3 => Some(names.join(", ")),
        n => Some(format!("{} and {} more", names[..2].join(", "), n - 2)),
    }
}

fn changed_lines(input: &Value) -> Option<(usize, usize)> {
    let one = |v: &Value| -> Option<(usize, usize)> {
        let get = |names: [&str; 2]| names.iter().find_map(|name| field(v, name).and_then(Value::as_str));
        let old = get(["oldstring", "targetcontent"])?;
        let new = get(["newstring", "replacementcontent"])?;
        Some((new.lines().count(), old.lines().count()))
    };
    if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        let sums = edits.iter().filter_map(one);
        let (added, removed) = sums.fold((0, 0), |t, e| (t.0 + e.0, t.1 + e.1));
        return (added + removed > 0).then_some((added, removed));
    }
    one(input)
}

fn plan_progress(input: &Value) -> Option<String> {
    let steps = ["todos", "plan", "items"]
        .iter()
        .find_map(|k| input.get(*k).and_then(Value::as_array))?;
    let done = steps
        .iter()
        .filter(|s| {
            s.get("completed").and_then(Value::as_bool) == Some(true)
                || matches!(s.get("status").and_then(Value::as_str), Some("completed" | "done"))
        })
        .count();
    Some(format!("{done} of {} steps done", steps.len()))
}

/// For a tool nobody has described: its short fields, one after the other.
fn fields(input: &Value) -> String {
    let Value::Object(map) = input else {
        return input.as_str().unwrap_or_default().to_string();
    };
    map.iter()
        .filter_map(|(k, v)| match v {
            Value::String(s) if !s.is_empty() && s.len() <= 120 => Some(format!("{k}: {s}")),
            Value::Number(n) => Some(format!("{k}: {n}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Shorten to a number of characters, never in the middle of one.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_same_action_has_one_name_in_every_cli() {
        for name in ["Bash", "shell", "shellToolCall", "run_command", "terminal", "command_execution"] {
            assert_eq!(ToolKind::of(name), ToolKind::Run, "{name}");
        }
        for name in ["Edit", "MultiEdit", "apply_patch", "file_change", "replace_file_content"] {
            assert_eq!(ToolKind::of(name), ToolKind::Edit, "{name}");
        }
        assert_eq!(ToolKind::of("TodoWrite"), ToolKind::Plan);
        assert_eq!(ToolKind::of("Write"), ToolKind::Write);
        assert_eq!(ToolKind::of("web_search"), ToolKind::Fetch);
        assert_eq!(ToolKind::of("read_url_content"), ToolKind::Fetch);
        assert_eq!(ToolKind::of("Read"), ToolKind::Read);
        assert_eq!(ToolKind::of("Grep"), ToolKind::Search);
        assert_eq!(ToolKind::of("list_dir"), ToolKind::List);
        assert_eq!(ToolKind::of("mcp__github__create_issue"), ToolKind::Other);
    }

    #[test]
    fn summaries_show_the_part_worth_reading() {
        assert_eq!(summarize("Bash", &json!({"command": "ls", "description": "List"})), "ls");
        assert_eq!(
            summarize("command_execution", &json!({"command": "/usr/bin/bash -lc 'cargo test'"})),
            "cargo test"
        );
        assert_eq!(summarize("run_command", &json!({"CommandLine": "ls"})), "ls");
        assert_eq!(summarize("edit_file", &json!({"Path": "/w/a.rs"})), "/w/a.rs");
        assert_eq!(
            summarize("Edit", &json!({"file_path": "a.rs", "old_string": "x", "new_string": "x\ny"})),
            "a.rs (+2 −1)"
        );
        assert_eq!(
            summarize("file_change", &json!({"changes": [{"path": "a.rs", "kind": "update"}]})),
            "a.rs"
        );
        assert_eq!(summarize("Grep", &json!({"pattern": "fn main", "path": "src"})), "fn main in src");
        assert_eq!(
            summarize("TodoWrite", &json!({"todos": [{"status": "completed"}, {"status": "pending"}]})),
            "1 of 2 steps done"
        );
    }

    #[test]
    fn paths_start_where_the_agent_stands() {
        let folders = ["/private/tmp/app".to_string(), "/tmp/app".to_string()];
        let seen = |name: &str, summary: &str| seen_from(&folders, name, summary);
        assert_eq!(seen("Read", "/tmp/app/src/a.rs"), "src/a.rs");
        assert_eq!(seen("Read", "/private/tmp/app/src/a.rs"), "src/a.rs");
        assert_eq!(seen("Edit", "/tmp/app/src/a.rs (+2 −1)"), "src/a.rs (+2 −1)");
        assert_eq!(seen("Grep", "fn main in /tmp/app/src"), "fn main in src");
        assert_eq!(seen("Grep", "fn main in /tmp/app"), "fn main");
        assert_eq!(seen("list_dir", "/tmp/app"), "this folder");
        assert_eq!(seen("list_dir", &summarize("list_dir", &json!({}))), "this folder");
        assert_eq!(seen("Read", "/tmp/apple/a.rs"), "/tmp/apple/a.rs");
        assert_eq!(seen("Read", "/var/tmp/app/main.rs"), "/var/tmp/app/main.rs");
        assert_eq!(seen("Bash", "ls /tmp/app/src"), "ls /tmp/app/src");
    }

    #[test]
    fn tool_kind_matches_whole_tokens_only() {
        assert_eq!(ToolKind::of("spreadsheet"), ToolKind::Other);
        assert_eq!(ToolKind::of("rewrite_history"), ToolKind::Other);
        assert_eq!(ToolKind::of("read_file"), ToolKind::Read);
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let text = "é".repeat(700);
        let cut = summarize("Bash", &json!({ "command": text }));
        assert_eq!(cut.chars().count(), SUMMARY_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn output_is_unwrapped() {
        assert_eq!(output_text(&json!("hello\r\n")), "hello");
        assert_eq!(output_text(&json!("{\"output\": \"hi\", \"exit_code\": 0}")), "hi");
        assert_eq!(output_text(&json!("{\"output\": \"\", \"exit_code\": 0}")), "");
        assert_eq!(output_text(&json!({"type": "ListDir", "Content": {"content": "- a.rs"}})), "- a.rs");
        assert_eq!(output_text(&json!({"type": "GrepSearch", "stdout": [104, 105, 10], "exit_code": 0})), "hi");
        assert_eq!(output_text(&json!({"type": "GrepSearch", "stdout": [], "exit_code": 1})), "");
        assert_eq!(output_text(&json!({"EditsApplied": {"old_string": "a", "new_string": "b"}})), "");
        assert_eq!(output_text(&json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])), "a\nb");
        assert_eq!(
            output_text(&json!({"stdout": "out", "stderr": "err", "exit_code": 1})),
            "out\nerr"
        );
    }
}
