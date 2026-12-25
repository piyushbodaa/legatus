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
        let n: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let has = |words: &[&str]| words.iter().any(|w| n.contains(w));

        // The order matters: `todo_write` is a plan, `web_search` is not a file search.
        if has(&["todo", "updateplan", "exitplan"]) {
            Self::Plan
        } else if has(&["websearch", "searchweb", "fetch", "readurl", "openurl", "browse"]) {
            Self::Fetch
        } else if has(&["bash", "shell", "terminal", "runcommand", "commandexecution", "execute", "exec"]) {
            Self::Run
        } else if has(&["edit", "patch", "replace", "filechange", "updatefile"]) {
            Self::Edit
        } else if has(&["write", "createfile"]) {
            Self::Write
        } else if has(&["listdir", "listfiles"]) || matches!(n.as_str(), "ls" | "list") {
            Self::List
        } else if has(&["grep", "glob", "search", "find"]) {
            Self::Search
        } else if n.starts_with("read") || n.starts_with("view") {
            Self::Read
        } else if has(&["subagent", "delegate"]) || matches!(n.as_str(), "task" | "agent") {
            Self::Delegate
        } else {
            Self::Other
        }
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
    for folder in folders.iter().map(|f| f.trim_end_matches('/')).filter(|f| !f.is_empty()) {
        // First everything inside of it, then the folder itself at the end.
        seen = seen.replace(&format!("{folder}/"), "");
        if let Some(rest) = seen.strip_suffix(folder) {
            seen = format!("{rest}.");
        }
    }
    match kind {
        ToolKind::Search => seen.strip_suffix(" in .").map(String::from).unwrap_or(seen),
        ToolKind::List if matches!(seen.as_str(), "" | "." | "./") => "this folder".into(),
        _ => seen,
    }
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
    clip(raw.replace("\r\n", "\n").trim_end(), OUTPUT_CHARS)
}

fn object_output(value: &Value) -> Option<String> {
    let found = ["output", "stdout", "content", "text", "stderr", "error"].iter().find_map(|name| {
        let text = match field(value, name)? {
            Value::String(text) => text.clone(),
            // Grok Build sends what a search printed as a list of bytes.
            Value::Array(bytes) => {
                let bytes = bytes.iter().map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()));
                String::from_utf8_lossy(&bytes.collect::<Option<Vec<u8>>>()?).into_owned()
            }
            inner @ Value::Object(_) => object_output(inner)?,
            _ => return None,
        };
        (!text.trim().is_empty()).then_some(text)
    });
    // Commands may print nothing, and the summary already says what an edit did.
    let silent = || ["exitcode", "editsapplied"].iter().any(|name| field(value, name).is_some());
    found.or_else(|| silent().then(String::new))
}

/// `/usr/bin/bash -lc 'cargo test'` is just `cargo test` to the reader.
fn unwrap_shell(command: &str) -> String {
    let mut words = command.splitn(3, ' ');
    if let (Some(shell), Some(flag), Some(rest)) = (words.next(), words.next(), words.next()) {
        let shell = shell.rsplit('/').next().unwrap_or(shell);
        if matches!(shell, "bash" | "zsh" | "sh" | "fish") && matches!(flag, "-lc" | "-c" | "-ic") {
            let rest = rest.trim();
            for quote in ['\'', '"'] {
                if rest.len() >= 2 && rest.starts_with(quote) && rest.ends_with(quote) {
                    return rest[1..rest.len() - 1].to_string();
                }
            }
            return rest.to_string();
        }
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
        assert_eq!(seen("Bash", "ls /tmp/app/src"), "ls /tmp/app/src");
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
    }
}
