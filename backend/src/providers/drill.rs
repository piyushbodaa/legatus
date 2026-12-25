//! A rehearsal. Every agent plays a believable part at a natural pace, but nothing is
//! read, changed, run or paid for. It exists to learn the ropes and to show Legatus off.

use crate::board::extract_mentions;
use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal, tool};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub struct DrillBackend {
    name: String,
    config: ProviderConfig,
    calls: AtomicU64,
}

impl DrillBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self { name, config, calls: AtomicU64::new(0) }
    }
}

/// One thing an agent does on stage.
enum Beat {
    Think(u64),
    Say(String),
    Use { tool: &'static str, input: Value, millis: u64, ok: bool, output: &'static str },
}

fn say(text: impl Into<String>) -> Beat {
    Beat::Say(text.into())
}

fn run(command: &str, millis: u64, output: &'static str) -> Beat {
    Beat::Use { tool: "Bash", input: json!({ "command": command }), millis, ok: true, output }
}

fn fails(command: &str, millis: u64, output: &'static str) -> Beat {
    Beat::Use { tool: "Bash", input: json!({ "command": command }), millis, ok: false, output }
}

fn read(path: &str) -> Beat {
    Beat::Use { tool: "Read", input: json!({ "file_path": path }), millis: 500, ok: true, output: "" }
}

fn search(words: &str, output: &'static str) -> Beat {
    let input = json!({ "pattern": words, "path": "src" });
    Beat::Use { tool: "Grep", input, millis: 700, ok: true, output }
}

fn edit(path: &str, added: usize, removed: usize) -> Beat {
    let lines = |n: usize| "x\n".repeat(n);
    let input = json!({ "file_path": path, "old_string": lines(removed), "new_string": lines(added) });
    Beat::Use { tool: "Edit", input, millis: 900, ok: true, output: "" }
}

fn write(path: &str) -> Beat {
    Beat::Use { tool: "Write", input: json!({ "file_path": path }), millis: 1_100, ok: true, output: "" }
}

fn part(req: &BackendRequest) -> Vec<Beat> {
    let agent = req.agent_name.as_str();
    match req.phase.as_str() {
        "plan" => plan(),
        "critic" => judge(agent, &req.prompt),
        "synthesize" => report(),
        "council_round" => debate(agent),
        "board_turn" => talk(req),
        _ if req.prompt.contains("Critic Revision Feedback") => vec![
            Beat::Think(900),
            edit("src/ui/sign_in.tsx", 9, 2),
            run("npm run check", 1_800, "0 errors, 0 warnings"),
            say("Done. A refused or cancelled request now shows a clear message and a way to try again."),
        ],
        _ => work(agent),
    }
}

fn plan() -> Vec<Beat> {
    let task = |key: &str, title: &str, what: &str, after: &[&str], priority: i32| {
        json!({
            "key": key, "title": title, "description": what, "role": key,
            "route": "legionnaire", "depends_on": after, "priority": priority,
            "verification_criteria": "The change works and its tests pass."
        })
    };
    let plan = json!({
        "strategy": "Find where the change belongs first. Then build the server side, the interface and the tests side by side, and fit them together at the end.",
        "tasks": [
            task("survey", "Survey the code", "Find where the change belongs, what it touches, and what is there to build on.", &[], 10),
            task("server", "Build the server side", "Add the endpoints and storage the survey asks for.", &["survey"], 8),
            task("interface", "Build the interface", "Add the screen and connect it to the endpoints.", &["survey"], 8),
            task("tests", "Write the tests", "Cover the normal path, the refusals and the edge cases.", &["survey"], 7),
            task("review", "Fit the parts together", "Run everything together and fix what does not line up.", &["server", "interface", "tests"], 5)
        ]
    });
    vec![
        Beat::Think(1_600),
        run("git ls-files | head -40", 500, "Cargo.toml\nmigrations/0004_users.sql\nsrc/main.rs\nsrc/routes.rs\nsrc/session.rs\nsrc/ui/account.tsx\ntests/session.rs"),
        Beat::Think(900),
        say(plan.to_string()),
    ]
}

fn work(agent: &str) -> Vec<Beat> {
    if agent.contains("survey") {
        return vec![
            Beat::Think(800),
            search("fn sign_in|session", "src/routes.rs:41\nsrc/session.rs:12\nsrc/session.rs:88\nsrc/ui/account.tsx:20"),
            read("src/session.rs"),
            read("src/routes.rs"),
            read("migrations/0004_users.sql"),
            Beat::Think(1_100),
            say("The change fits next to the code that is there.\n\n- `src/session.rs` creates and checks sessions. It does not care how somebody proved who they are, so it can stay as it is.\n- `src/routes.rs` needs **two new endpoints**, one to begin and one to finish.\n- Keys need a table of their own, because one person can have several.\n\n```rust\npub struct Key {\n    pub user: UserId,\n    pub public: Vec<u8>,\n    pub uses: u32, // refuse a key that counts backwards\n}\n```\n\nOne thing to watch: `account.tsx` assumes that everybody has a password."),
        ];
    }
    if agent.contains("server") {
        return vec![
            Beat::Think(900),
            read("src/routes.rs"),
            say("I start with the table, because the endpoints depend on it."),
            write("migrations/0005_keys.sql"),
            edit("src/routes.rs", 48, 3),
            run("cargo check", 2_200, "    Checking app v0.4.1\n    Finished `dev` profile in 2.11s"),
            fails("cargo test keys", 2_600, "running 6 tests\ntest keys::refuses_a_replayed_answer ... FAILED\n\nassertion failed: stored.uses < answer.uses"),
            Beat::Think(1_200),
            edit("src/keys.rs", 4, 2),
            run("cargo test keys", 2_100, "running 6 tests\ntest result: ok. 6 passed; 0 failed"),
            say("The server side is in place: **two endpoints**, a `keys` table, and a check that refuses an answer that was used before.\n\nThe first version stored the counter too late, so a replayed answer got through. A test caught it. It is fixed, and all 6 tests pass."),
        ];
    }
    if agent.contains("interface") {
        return vec![
            Beat::Think(1_000),
            read("src/ui/account.tsx"),
            write("src/ui/sign_in.tsx"),
            edit("src/ui/account.tsx", 31, 12),
            run("npm run check", 1_900, "0 errors, 0 warnings"),
            Beat::Think(700),
            say("There is a new sign-in screen, and the account page lists a person's keys with a way to remove each one. It no longer assumes that everybody has a password.\n\nIt works with the keyboard alone, and with a screen reader."),
        ];
    }
    if agent.contains("tests") {
        return vec![
            Beat::Think(700),
            read("tests/session.rs"),
            write("tests/keys.rs"),
            run("cargo test --test keys", 3_000, "running 9 tests\n.........\ntest result: ok. 9 passed; 0 failed"),
            say("Nine tests: the normal path, a wrong key, a replayed answer, a removed key, two keys for one person, and four that check the limits."),
        ];
    }
    if agent.contains("review") {
        return vec![
            Beat::Think(600),
            run("git diff --stat", 400, " migrations/0005_keys.sql |  9 ++++\n src/keys.rs              | 74 ++++++++++++\n src/routes.rs            | 51 ++++++--\n src/ui/account.tsx       | 43 ++++---\n src/ui/sign_in.tsx       | 88 ++++++++++++++\n tests/keys.rs            | 96 +++++++++++++++"),
            run("cargo test", 3_200, "test result: ok. 41 passed; 0 failed"),
            say("The parts fit. All 41 tests pass with the new code in place, and signing in the old way still works."),
        ];
    }
    let view = match agent.rsplit('_').next().unwrap_or(agent) {
        "architect" => "Keep the new code apart from sessions. They have different reasons to change, and mixing them would make both harder to test.",
        "implementer" => "This is about 200 lines. The standard library covers most of it, so no new dependency is needed.",
        "adversary" => "The weak spot is a replayed answer. Store the counter *before* replying, or two requests at the same moment both succeed.",
        "optimizer" => "Speed is not a concern here: one lookup by key, and the table stays small. An index on the owner is enough.",
        "operator" => "Log each refusal with its reason, but never the key itself. Without that, a support question cannot be answered.",
        "verifier" => "Four cases decide whether this is right: normal, replayed, removed, and two keys for one person. The rest is detail.",
        _ => "The change is small and contained. I would start with the part that is hardest to undo, which is the table.",
    };
    vec![
        Beat::Think(1_000),
        search("session", "src/routes.rs:41\nsrc/session.rs:12\nsrc/session.rs:88"),
        read("src/session.rs"),
        Beat::Think(1_300),
        say(view),
    ]
}

fn debate(agent: &str) -> Vec<Beat> {
    let later = !agent.starts_with("r1_");
    let position = match (agent.rsplit('_').next().unwrap_or(agent), later) {
        ("architect", false) => "Build it as its own module with a narrow way in. That costs a day now and saves one every time it changes.",
        ("architect", true) => "The skeptic is right about the counter, and it does not change the shape. I would still keep the module apart, but smaller than I first said.",
        ("skeptic", false) => "Two things worry me. Nobody has said what happens when somebody loses their only key, and a replayed answer is not refused yet.",
        ("skeptic", true) => "A recovery code answers my first worry. For the second, I want a test that sends the same answer twice at the same moment.",
        (_, false) => "Ship the smallest version that is safe: one key per person, no settings page. Then see who uses it.",
        (_, true) => "Agreed on the recovery code and the test. I would still leave the settings page for later.",
    };
    vec![Beat::Think(1_600), say(position)]
}

fn judge(agent: &str, prompt: &str) -> Vec<Beat> {
    let send_back = agent.contains("interface") && !prompt.contains("refused or cancelled request");
    let verdict = if send_back {
        json!({
            "approved": false, "score": 0.7,
            "feedback": "The screen works, but it stays blank when the person cancels.",
            "required_changes": ["Show a message, and a way to try again, when the request is refused or cancelled."]
        })
    } else {
        json!({ "approved": true, "score": 0.95, "feedback": "It does what was asked, and the tests cover the risky part.", "required_changes": [] })
    };
    vec![Beat::Think(1_100), run("git diff", 500, ""), say(verdict.to_string())]
}

fn report() -> Vec<Beat> {
    vec![
        Beat::Think(1_500),
        say("## Done\n\nThe change is in, and signing in the old way still works.\n\n| Part | What changed |\n| --- | --- |\n| Server | Two endpoints and a table for keys |\n| Interface | A sign-in screen, and a list of keys on the account page |\n| Tests | 9 new ones, 41 in all, and they pass |\n\n**One mistake was caught on the way.** The first version accepted the same answer twice. A test found it, and it is fixed.\n\n**Left for you to decide:** what should happen when somebody loses their only key. A recovery code is the usual answer.\n\n> This was a drill. No agent was started, and no file was changed."),
    ]
}

/// On a board, whoever is asked by a person brings in up to two others and waits for them.
fn talk(req: &BackendRequest) -> Vec<Beat> {
    let me = req.agent_name.to_ascii_lowercase();
    let others: Vec<&str> = req
        .system_prompt
        .as_deref()
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("- @")?.split(' ').next())
        .filter(|h| !h.eq_ignore_ascii_case(&me))
        .collect();
    let latest = req.prompt.rfind("\n[#").or_else(|| req.prompt.find("[#")).map(|i| &req.prompt[i..]);
    let from_person = latest.is_some_and(|m| {
        m.split_once("]\n")
            .map(|(header, _)| header)
            .unwrap_or(m)
            .contains("(human)")
    });
    // The first line only says who wrote it.
    let named = latest.and_then(|m| m.split_once("]\n")).map(|(_, text)| extract_mentions(text, ""));
    let place = named.and_then(|all| all.iter().position(|h| h == &me)).unwrap_or(0);

    if from_person && others.len() >= 2 {
        return vec![
            Beat::Think(900),
            search("session", "src/routes.rs:41\nsrc/session.rs:12"),
            read("src/session.rs"),
            say(format!(
                "I have looked at it. The work splits in two:\n\n- @{} please take the endpoints in `src/routes.rs`\n- @{} please look for ways to break it before we ship",
                others[0], others[1]
            )),
        ];
    }
    if from_person {
        return vec![Beat::Think(900), read("src/session.rs"), say("Done. It was a small change, and the tests pass.")];
    }
    match place {
        1.. => vec![
            Beat::Think(1_000),
            run("cargo test keys", 1_900, "test result: ok. 6 passed; 0 failed"),
            say("I tried to break it: a replayed answer, a removed key, and two requests at once. All three are refused. Nothing else to report."),
        ],
        _ => vec![
            Beat::Think(900),
            edit("src/routes.rs", 48, 3),
            run("cargo check", 1_700, "    Finished `dev` profile in 1.62s"),
            say("The endpoints are in, and the project builds."),
        ],
    }
}

#[async_trait]
impl ModelBackend for DrillBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Drill
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        (true, "simulated".to_string())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        if req.cancel.is_cancelled() {
            return Err(LegatusError::Cancelled(format!("{} was stopped", req.agent_name)));
        }
        let started = Instant::now();
        let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        let session = req
            .resume_session_id
            .clone()
            .unwrap_or_else(|| format!("drill-{}-{call}", self.name));
        // Percent of the natural pace, a little different for each agent.
        let base = self.config.simulated_latency_ms.unwrap_or(100);
        let own = 80 + req.agent_name.bytes().map(u64::from).sum::<u64>() % 45;
        let wait = async |millis: u64| {
            let delay = millis.saturating_mul(base).saturating_mul(own) / 10_000;
            tokio::select! {
                biased;
                _ = req.cancel.cancelled() => {
                    Err(LegatusError::Cancelled(format!("{} was stopped", req.agent_name)))
                }
                _ = tokio::time::sleep(Duration::from_millis(delay)) => Ok(()),
            }
        };
        let send = |signal: StreamSignal| {
            if let Some(sink) = &req.stream_sink {
                sink(signal);
            }
        };

        send(StreamSignal::SessionStarted { id: session.clone(), provider: self.name.clone() });
        let mut content = String::new();
        for (step, beat) in part(&req).into_iter().enumerate() {
            match beat {
                Beat::Think(millis) => {
                    send(StreamSignal::Thinking(String::new()));
                    wait(millis).await?;
                }
                Beat::Use { tool, input, millis, ok, output } => {
                    let id = format!("{session}-{step}");
                    send(StreamSignal::ToolStarted {
                        id: id.clone(),
                        name: tool.into(),
                        summary: tool::summarize(tool, &input),
                    });
                    wait(millis).await?;
                    send(StreamSignal::ToolFinished { id, summary: String::new(), ok, output: output.into() });
                    wait(250).await?;
                }
                Beat::Say(text) => {
                    let words: Vec<&str> = text.split_inclusive(' ').collect();
                    for few in words.chunks(3) {
                        wait(55).await?;
                        send(StreamSignal::TextDelta(few.concat()));
                    }
                    content = text;
                }
            }
        }

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: req
                .model_override
                .clone()
                .or_else(|| self.config.model.clone())
                .unwrap_or_else(|| "simulated".into()),
            usage: UsageStats {
                input_tokens: (req.prompt.len() / 4) as u64,
                output_tokens: (content.len() / 4) as u64,
                num_turns: 1,
                ..Default::default()
            },
            content,
            session_id: Some(session),
            duration_ms: started.elapsed().as_millis() as u64,
            raw_metadata: json!({ "simulated": true }),
        })
    }
}
