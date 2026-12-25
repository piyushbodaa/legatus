pub mod agy_cli;
pub mod anthropic;
pub mod claude_cli;
pub mod cli;
pub mod codex_cli;
pub mod custom_cli;
pub mod drill;
pub mod gemini;
pub mod grok_cli;
pub mod hermes_cli;
pub mod mock;
pub mod muse_cli;
pub mod ollama;
pub mod openai;
pub mod opencode_cli;
pub mod tool;

use crate::config::{LegatusConfig, ProviderConfig, ProviderKind};
use crate::error::Result;
use crate::models::UsageStats;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// What an agent is doing right now.
#[derive(Debug, Clone)]
pub enum StreamSignal {
    /// The session can be carried on later, by this provider only.
    SessionStarted { id: String, provider: String },
    /// The model that is really answering, once the CLI has said so.
    Model(String),
    /// The next words of its message.
    TextDelta(String),
    /// Reasoning. Empty when the CLI only says that it is thinking.
    Thinking(String),
    ToolStarted { id: String, name: String, summary: String },
    /// `summary` is empty unless the CLI only described the call at the end.
    ToolFinished { id: String, summary: String, ok: bool, output: String },
    /// The attempt failed or was stopped. It is not going to finish what it was saying.
    BrokenOff,
    Log(String),
}

pub type StreamSink = Arc<dyn Fn(StreamSignal) + Send + Sync>;

/// Normalized invocation request sent to any CLI agent or HTTP LLM backend.
#[derive(Clone, Default)]
pub struct BackendRequest {
    pub agent_name: String,
    pub phase: String,
    pub system_prompt: Option<String>,
    pub prompt: String,
    pub model_override: Option<String>,
    pub working_dir: Option<String>,
    pub use_worktree: Option<bool>,
    pub resume_session_id: Option<String>,
    /// Which provider that session belongs to. No other one can carry it on.
    pub resume_provider: Option<String>,
    /// What to send when the session cannot be carried on, because another provider has
    /// taken over. It has to stand on its own. Without it, `prompt` is sent.
    pub fresh_prompt: Option<String>,
    /// Optional JSON Schema for structured output (e.g. planner DAG or critic verdict).
    pub json_schema: Option<Value>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub max_budget_usd: Option<f64>,
    pub stream_sink: Option<StreamSink>,
    pub cancel: CancellationToken,
}

impl std::fmt::Debug for BackendRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackendRequest")
            .field("agent_name", &self.agent_name)
            .field("phase", &self.phase)
            .field("model_override", &self.model_override)
            .field("working_dir", &self.working_dir)
            .field("resume_session_id", &self.resume_session_id)
            .field("has_stream_sink", &self.stream_sink.is_some())
            .finish()
    }
}

/// Normalized response from any CLI agent or HTTP LLM backend.
#[derive(Debug, Clone)]
pub struct BackendResponse {
    pub provider: String,
    pub model: String,
    pub content: String,
    pub session_id: Option<String>,
    pub usage: UsageStats,
    pub duration_ms: u64,
    pub raw_metadata: Value,
}

/// Runtime availability & capability status reported by `legatus muster` and `/api/v1/providers`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub name: String,
    pub kind: ProviderKind,
    pub enabled: bool,
    pub ready: bool,
    pub default_model: Option<String>,
    pub max_concurrency: usize,
    pub is_cli_agent: bool,
    pub detail: String,
}

#[async_trait]
pub trait ModelBackend: Send + Sync {
    fn name(&self) -> &str;
    fn kind(&self) -> ProviderKind;
    fn default_model(&self) -> Option<&str>;
    fn is_cli_agent(&self) -> bool {
        self.kind().is_cli()
    }

    /// Fast, non-billable readiness probe (e.g. binary in PATH, API key present).
    fn check_ready(&self) -> (bool, String);

    /// Execute the prompt (either via CLI subprocess or HTTP LLM API).
    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse>;
}

/// Registry holding all configured provider backends.
#[derive(Clone)]
pub struct ProviderRegistry {
    backends: Arc<BTreeMap<String, RegisteredBackend>>,
}

#[derive(Clone)]
pub struct RegisteredBackend {
    pub config: ProviderConfig,
    pub backend: Arc<dyn ModelBackend>,
}

impl ProviderRegistry {
    pub fn from_config(cfg: &LegatusConfig) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("legatus/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let mut map = BTreeMap::new();
        for (name, pcfg) in &cfg.providers {
            let backend: Arc<dyn ModelBackend> = match pcfg.kind {
                ProviderKind::GrokCli => {
                    Arc::new(grok_cli::GrokCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::ClaudeCli => {
                    Arc::new(claude_cli::ClaudeCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::CodexCli => {
                    Arc::new(codex_cli::CodexCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::AgyCli => {
                    Arc::new(agy_cli::AgyCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::MuseCli => {
                    Arc::new(muse_cli::MuseCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::HermesCli => {
                    Arc::new(hermes_cli::HermesCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::OpencodeCli => {
                    Arc::new(opencode_cli::OpenCodeCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::CustomCli => {
                    Arc::new(custom_cli::CustomCliBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::OpenAi => Arc::new(openai::OpenAiBackend::new(
                    name.clone(),
                    pcfg.clone(),
                    http.clone(),
                )),
                ProviderKind::Anthropic => Arc::new(anthropic::AnthropicBackend::new(
                    name.clone(),
                    pcfg.clone(),
                    http.clone(),
                )),
                ProviderKind::Gemini => Arc::new(gemini::GeminiBackend::new(
                    name.clone(),
                    pcfg.clone(),
                    http.clone(),
                )),
                ProviderKind::Ollama => Arc::new(ollama::OllamaBackend::new(
                    name.clone(),
                    pcfg.clone(),
                    http.clone(),
                )),
                ProviderKind::Drill => {
                    Arc::new(drill::DrillBackend::new(name.clone(), pcfg.clone()))
                }
                ProviderKind::Mock => {
                    Arc::new(mock::MockBackend::new(name.clone(), pcfg.clone()))
                }
            };

            map.insert(
                name.clone(),
                RegisteredBackend {
                    config: pcfg.clone(),
                    backend,
                },
            );
        }

        Self {
            backends: Arc::new(map),
        }
    }

    pub fn get(&self, name: &str) -> Option<&RegisteredBackend> {
        self.backends.get(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.backends.keys().cloned().collect()
    }

    pub fn statuses(&self) -> Vec<ProviderStatus> {
        self.backends
            .iter()
            .map(|(name, reg)| {
                let (ready, detail) = if !reg.config.enabled {
                    (false, "disabled in config".to_string())
                } else {
                    reg.backend.check_ready()
                };
                ProviderStatus {
                    name: name.clone(),
                    kind: reg.config.kind,
                    enabled: reg.config.enabled,
                    ready,
                    default_model: reg.backend.default_model().map(String::from),
                    max_concurrency: reg.config.max_concurrency,
                    is_cli_agent: reg.backend.is_cli_agent(),
                    detail,
                }
            })
            .collect()
    }
}

pub fn estimate_cost_usd(
    input_tokens: u64,
    output_tokens: u64,
    input_per_million: f64,
    output_per_million: f64,
) -> f64 {
    (input_tokens as f64 / 1_000_000.0) * input_per_million
        + (output_tokens as f64 / 1_000_000.0) * output_per_million
}
