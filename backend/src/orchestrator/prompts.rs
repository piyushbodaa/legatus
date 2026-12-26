use crate::models::{TaskNode, TaskNodeSpec};
use crate::orchestrator::worktree::Tree;
use serde_json::{Value, json};

pub fn planner_system_prompt() -> String {
    r#"You are LEGATUS, the Supreme Commander of an autonomous AI agent legion.
Your duty is to decompose a complex mission objective into an optimal, parallelizable Directed Acyclic Graph (DAG) of specialist tasks.

Rules:
1. Return ONLY a valid JSON object matching the required schema (no markdown prose outside JSON).
2. Break the mission into 2 to 8 focused, concrete, actionable tasks that maximize safe parallelism.
3. Each task MUST have a unique `key` of one or two lowercase words joined by `_` that says what it covers, because it is shown as the agent's name (such as `tests` or `login_form`), a clear `title`, detailed `description`, `role`, `route` (use "centurion" for complex architectural/integration tasks or "legionnaire" for parallel worker tasks), `depends_on` (array of upstream task keys), `verification_criteria`, and integer `priority`.
4. Ensure `depends_on` references ONLY keys defined in `tasks` and forms NO cycles.
5. Make task descriptions completely self-contained so an independent AI agent (e.g. Claude Code CLI, Codex CLI, or an LLM worker) can execute them cleanly."#
        .to_string()
}

pub fn planner_user_prompt(
    objective: &str,
    worker_route: &str,
    working_dir: Option<&str>,
    blackboard_ctx: &str,
) -> String {
    let dir_line = working_dir
        .map(|d| format!("Target workspace directory: `{d}`\n"))
        .unwrap_or_default();
    let bb_block = if blackboard_ctx.trim().is_empty() {
        String::new()
    } else {
        format!("\n{blackboard_ctx}\n")
    };
    format!(
        "## Mission Objective\n{objective}\n\n{dir_line}Default worker route: `{worker_route}`\n{bb_block}\nRespond ONLY with a valid JSON object containing `strategy` (string) and `tasks` (array of task objects)."
    )
}

pub fn planner_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "strategy": { "type": "string" },
            "tasks": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string" },
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "role": { "type": "string" },
                        "route": { "type": "string" },
                        "depends_on": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "verification_criteria": { "type": "string" },
                        "priority": { "type": "integer" }
                    },
                    "required": ["key", "title", "description", "role", "depends_on"]
                }
            }
        },
        "required": ["strategy", "tasks"]
    })
}

pub fn worker_system_prompt(task: &TaskNode, allow_dynamic_spawning: bool) -> String {
    if let Some(custom) = &task.system_prompt
        && !custom.trim().is_empty() {
            return custom.clone();
        }
    let spawn_hint = if allow_dynamic_spawning {
        "\n- If you uncover an essential follow-up subtask that another specialist should execute after you, emit:\n  [[SPAWN_TASK]]{\"key\":\"snake_key\",\"title\":\"...\",\"description\":\"...\",\"role\":\"legionnaire\",\"route\":\"legionnaire\",\"depends_on\":[]}[[/SPAWN_TASK]]"
    } else {
        ""
    };
    format!(
        "You are an autonomous specialist agent (role: `{role}`, unit: `{key}`) operating inside the LEGATUS multi-agent legion.\n\
Deliver thorough, concrete, high-signal results for your assigned task.\n\
Collaboration directives (optional):\n\
- To publish a shared fact or artifact to the Legion Blackboard for downstream agents, emit:\n  [[BLACKBOARD key=\"short_key\"]]value or JSON[[/BLACKBOARD]]\n\
- To broadcast a concise update to peer agents, emit:\n  [[MESSAGE to=\"*\" topic=\"finding\"]]message[[/MESSAGE]]{spawn_hint}",
        role = task.role,
        key = task.key
    )
}

pub fn worker_user_prompt(
    mission_objective: &str,
    task: &TaskNode,
    upstream_outputs: &[(String, String, String)], // (key, title, output)
    blackboard_ctx: &str,
    critic_feedback: Option<&str>,
    tree: Option<&Tree>,
) -> String {
    let mut prompt = format!(
        "## Overall Mission Objective\n{mission_objective}\n\n\
## Your Assigned Task (`{}` — {})\n{}\n",
        task.key, task.title, task.description
    );

    if let Some(criteria) = &task.verification_criteria
        && !criteria.trim().is_empty() {
            prompt.push_str(&format!("\n## Verification Criteria\n{criteria}\n"));
        }

    if !upstream_outputs.is_empty() {
        prompt.push_str("\n## Upstream Cohort Deliverables\n");
        for (k, title, out) in upstream_outputs {
            let trimmed = truncate_text(out, 6000);
            prompt.push_str(&format!("### [{k}] {title}\n{trimmed}\n\n"));
        }
    }

    if let Some(tree) = tree {
        prompt.push_str(&format!(
            "\n## Your Folder\nYou work in a git worktree of your own: {}\nIt already has the changes of the parts you build on. Change files only there, also where a path above leads to the original folder. Your changes are committed for you.\n",
            tree.folder.display()
        ));
        for place in &tree.elsewhere {
            prompt.push_str(&format!(
                "A part you build on was done in another repository. Its changes are not in your folder but in {}.\n",
                place.display()
            ));
        }
        if !tree.conflicts.is_empty() {
            prompt.push_str(&format!(
                "These branches could not be brought in, because they are in conflict: {}. If you need their changes, merge them and settle the conflicts first.\n",
                tree.conflicts.join(", ")
            ));
        }
    }

    if !blackboard_ctx.trim().is_empty() {
        prompt.push_str(&format!("\n{blackboard_ctx}\n"));
    }

    if let Some(feedback) = critic_feedback {
        prompt.push_str(&format!(
            "\n## Critic Revision Feedback (MANDATORY)\nYour previous submission was reviewed by the Tribune Critic and requires revision:\n{feedback}\n\nAddress every point directly in your updated deliverable.\n"
        ));
    }

    prompt
}

pub fn critic_system_prompt() -> String {
    r#"You are TRIBUNE, the independent Quality & Verification Critic of the LEGATUS legion.
Evaluate the worker agent's deliverable rigorously against the task description and verification criteria.
Return ONLY a valid JSON object with fields:
- `approved` (boolean): true if the output meets requirements, false if concrete revisions are required.
- `score` (number from 0.0 to 1.0)
- `feedback` (string): concise assessment
- `required_changes` (array of strings): concrete actionable items if not approved."#
        .to_string()
}

pub fn critic_user_prompt(
    mission_objective: &str,
    task: &TaskNode,
    candidate_output: &str,
    changes: Option<&str>,
) -> String {
    let changes = match changes {
        Some("") => "No files were changed.".to_string(),
        Some(diff) => truncate_text(diff, 24_000),
        None => "Not listed. Look at the files yourself.".to_string(),
    };
    let criteria = task
        .verification_criteria
        .as_deref()
        .unwrap_or("Output must be accurate, complete, concrete, and directly satisfy the task description.");
    format!(
        "## Mission Objective\n{mission_objective}\n\n\
## Task (`{}` — {})\n{}\n\n\
## Verification Criteria\n{criteria}\n\n\
## What The Worker Says It Did\n{}\n\n\
## What Was Really Changed\n{changes}\n\n\
You are in the folder where the work was done. Judge the work itself, not only what the worker says about it: read the files, and run the tests if there are any. Change nothing.\n\n\
Respond ONLY with the JSON CriticVerdict object.",
        task.key,
        task.title,
        task.description,
        truncate_text(candidate_output, 12000)
    )
}

pub fn critic_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "approved": { "type": "boolean" },
            "score": { "type": "number" },
            "feedback": { "type": "string" },
            "required_changes": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["approved", "score", "feedback"]
    })
}

pub fn synthesizer_system_prompt() -> String {
    "You are LEGATUS, the Supreme Commander synthesizing the combined work of your AI agent legion into a single authoritative, cohesive final deliverable. Resolve any minor overlaps, highlight concrete artifacts/code/decisions produced by the cohorts, and present a clear, actionable result.".to_string()
}

pub fn synthesizer_user_prompt(
    objective: &str,
    tasks: &[TaskNode],
    blackboard_ctx: &str,
) -> String {
    let mut prompt = format!("## Mission Objective\n{objective}\n\n## Completed Legion Deliverables\n");
    for t in tasks {
        let status = t.status.as_str();
        // A failed review leaves the draft on record, but it is not a deliverable.
        let body = t
            .error
            .as_deref()
            .or(t.output.as_deref())
            .unwrap_or("(no output)");
        prompt.push_str(&format!(
            "### [{}] {} (role: {}, status: {}, provider: {})\n{}\n\n",
            t.key,
            t.title,
            t.role,
            status,
            t.assigned_provider.as_deref().unwrap_or("n/a"),
            truncate_text(body, 6000)
        ));
    }
    if !blackboard_ctx.trim().is_empty() {
        prompt.push_str(&format!("\n{blackboard_ctx}\n"));
    }
    prompt.push_str("\nProduce the unified final mission deliverable.");
    prompt
}

/// Robustly extract a JSON object or array from raw LLM/CLI output (handles markdown fences or surrounding prose).
pub fn extract_json_value(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }

    // Check fenced ```json ... ``` or ``` ... ``` blocks.
    let mut rest = trimmed;
    while let Some(fence_start) = rest.find("```") {
        let after_fence = &rest[fence_start + 3..];
        let body_start = after_fence
            .find('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let after_header = &after_fence[body_start..];
        if let Some(fence_end) = after_header.find("```") {
            let candidate = after_header[..fence_end].trim();
            if let Ok(v) = serde_json::from_str::<Value>(candidate) {
                return Some(v);
            }
            rest = &after_header[fence_end + 3..];
        } else {
            break;
        }
    }

    // Fallback: scan for balanced `{ ... }` JSON objects, skipping invalid brace spans in prose.
    let mut search_from = 0usize;
    while let Some(rel) = trimmed[search_from..].find('{') {
        let start = search_from + rel;
        let mut depth = 0i32;
        let mut in_string = false;
        let mut escaped = false;
        for (offset, ch) in trimmed[start..].char_indices() {
            if in_string {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            match ch {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let slice = &trimmed[start..=start + offset];
                        if let Ok(v) = serde_json::from_str::<Value>(slice) {
                            return Some(v);
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
        search_from = start + 1;
    }

    None
}

/// Extract optional `[[SPAWN_TASK]]{json}[[/SPAWN_TASK]]` directives emitted by an agent.
pub fn extract_spawned_tasks(text: &str) -> Vec<TaskNodeSpec> {
    let mut specs = Vec::new();
    let mut cursor = text;
    while let Some(start) = cursor.find("[[SPAWN_TASK]]") {
        let after = &cursor[start + "[[SPAWN_TASK]]".len()..];
        let Some(end) = after.find("[[/SPAWN_TASK]]") else {
            break;
        };
        let body = after[..end].trim();
        if let Ok(spec) = serde_json::from_str::<TaskNodeSpec>(body) {
            specs.push(spec);
        }
        cursor = &after[end + "[[/SPAWN_TASK]]".len()..];
    }
    specs
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("\n...[truncated]");
        out
    }
}
