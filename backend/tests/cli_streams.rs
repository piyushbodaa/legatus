//! Replays what each agent CLI really printed when it was asked to run `ls` and then
//! write one sentence. Whatever the format, the same story has to come out of it.
#![cfg(unix)]

use legatus::config::{ProviderConfig, ProviderKind};
use legatus::providers::agy_cli::AgyCliBackend;
use legatus::providers::claude_cli::ClaudeCliBackend;
use legatus::providers::codex_cli::CodexCliBackend;
use legatus::providers::grok_cli::GrokCliBackend;
use legatus::providers::hermes_cli::HermesCliBackend;
use legatus::providers::muse_cli::MuseCliBackend;
use legatus::providers::opencode_cli::OpenCodeCliBackend;
use legatus::providers::tool::ToolKind;
use legatus::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Story {
    sessions: Vec<String>,
    text: String,
    started: Vec<String>,
    commands: Vec<String>,
    outputs: Vec<(bool, String)>,
}

fn config(kind: ProviderKind, stream: &str) -> ProviderConfig {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/streams");
    ProviderConfig {
        kind,
        binary: Some(format!("{dir}/play.sh")),
        extra_args: vec![format!("{dir}/{stream}.jsonl")],
        ..Default::default()
    }
}

async fn replay(cli: impl ModelBackend) -> (Story, BackendResponse) {
    let story = Arc::new(Mutex::new(Story::default()));
    let heard = story.clone();
    let request = BackendRequest {
        prompt: "Run ls, then write one sentence about Roman legions.".into(),
        agent_name: "test".into(),
        stream_sink: Some(Arc::new(move |signal| {
            let mut story = heard.lock().unwrap();
            match signal {
                StreamSignal::SessionStarted { id, .. } => story.sessions.push(id),
                StreamSignal::TextDelta(text) => story.text.push_str(&text),
                StreamSignal::ToolStarted { name, summary, .. } => {
                    assert_eq!(ToolKind::of(&name), ToolKind::Run, "{name}");
                    story.started.push(name);
                    story.commands.extend((!summary.is_empty()).then_some(summary));
                }
                StreamSignal::ToolFinished { summary, ok, output, .. } => {
                    if story.commands.len() <= story.outputs.len() {
                        story.commands.push(summary);
                    }
                    story.outputs.push((ok, output));
                }
                _ => {}
            }
        })),
        ..Default::default()
    };
    let response = cli.execute(request).await.expect("the recorded run succeeded");
    let story = std::mem::take(&mut *story.lock().unwrap());
    (story, response)
}

fn check(name: &str, story: &Story, response: &BackendResponse) {
    assert_eq!(story.sessions.len(), 1, "{name}: one session, announced once");
    assert!(response.session_id.is_some(), "{name}: the session can be resumed");

    assert!(!story.started.is_empty(), "{name}: the command is shown");
    assert_eq!(story.started.len(), story.outputs.len(), "{name}: each command ends once");
    assert!(story.commands.iter().all(|c| c == "ls"), "{name}: {:?}", story.commands);
    assert!(
        story.outputs.iter().all(|(ok, text)| *ok && text == "hello.txt"),
        "{name}: {:?}",
        story.outputs
    );

    let sentence = response.content.lines().last().unwrap_or_default().trim();
    assert!(sentence.contains("Roman legion") && sentence.ends_with('.'), "{name}: {sentence}");
    assert_eq!(story.text.matches(sentence).count(), 1, "{name}: said once, not twice");
    for said in story.text.split("\n\n").map(str::trim).filter(|said| !said.is_empty()) {
        let start: String = said.chars().take(12).collect();
        assert_eq!(story.text.matches(&start).count(), 1, "{name}: also what came before it: {said}");
    }
    assert!(response.usage.output_tokens > 0, "{name}: tokens are counted");
    assert!(response.usage.input_tokens > 0, "{name}: tokens are counted");
}

macro_rules! replays {
    ($($test:ident: $backend:ident, $kind:ident, $stream:literal;)*) => {$(
        #[tokio::test]
        async fn $test() {
            let cli = $backend::new($stream.to_string(), config(ProviderKind::$kind, $stream));
            let (story, response) = replay(cli).await;
            check($stream, &story, &response);
        }
    )*};
}

replays! {
    claude_code: ClaudeCliBackend, ClaudeCli, "claude";
    codex: CodexCliBackend, CodexCli, "codex";
    grok_build: GrokCliBackend, GrokCli, "grok";
    antigravity: AgyCliBackend, AgyCli, "agy";
    muse_code: MuseCliBackend, MuseCli, "muse";
    hermes: HermesCliBackend, HermesCli, "hermes";
    opencode: OpenCodeCliBackend, OpencodeCli, "opencode";
}
