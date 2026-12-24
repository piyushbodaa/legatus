use crate::error::{LegatusError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegatusConfig {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub orchestrator: OrchestratorConfig,
    #[serde(default)]
    pub circuit_breaker: CircuitBreakerConfig,
    #[serde(default = "default_routes")]
    pub routes: BTreeMap<String, RouteConfig>,
    #[serde(default = "default_providers")]
    pub providers: BTreeMap<String, ProviderConfig>,
}

impl Default for LegatusConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            storage: StorageConfig::default(),
            orchestrator: OrchestratorConfig::default(),
            circuit_breaker: CircuitBreakerConfig::default(),
            routes: default_routes(),
            providers: default_providers(),
        }
    }
}

impl LegatusConfig {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut cfg = match path {
            Some(p) => {
                let raw = std::fs::read_to_string(p).map_err(|e| {
                    LegatusError::Config(format!("failed reading config '{}': {e}", p.display()))
                })?;
                toml::from_str::<LegatusConfig>(&raw).map_err(|e| {
                    LegatusError::Config(format!("failed parsing TOML '{}': {e}", p.display()))
                })?
            }
            None => {
                let default_path = Path::new("legatus.toml");
                if default_path.exists() {
                    let raw = std::fs::read_to_string(default_path).map_err(|e| {
                        LegatusError::Config(format!("failed reading legatus.toml: {e}"))
                    })?;
                    toml::from_str::<LegatusConfig>(&raw).map_err(|e| {
                        LegatusError::Config(format!("failed parsing legatus.toml: {e}"))
                    })?
                } else {
                    Self::default()
                }
            }
        };

        // Environment variable overrides
        if let Ok(host) = std::env::var("LEGATUS_HOST") {
            cfg.server.host = host;
        }
        if let Ok(port) = std::env::var("LEGATUS_PORT")
            && let Ok(parsed) = port.parse::<u16>() {
                cfg.server.port = parsed;
            }
        if let Ok(db) = std::env::var("LEGATUS_DB_PATH") {
            cfg.storage.database_path = db;
        }
        if let Ok(ollama_host) = std::env::var("OLLAMA_HOST")
            && let Some(p) = cfg.providers.get_mut("ollama") {
                p.base_url = Some(ollama_host);
                p.enabled = true;
            }

        Ok(cfg)
    }

    /// Returns a self-contained configuration using only the in-process mock simulator (ideal for tests).
    pub fn mock_only(db_path: impl Into<String>) -> Self {
        let mut providers = BTreeMap::new();
        providers.insert(
            "mock".to_string(),
            ProviderConfig {
                kind: ProviderKind::Mock,
                enabled: true,
                model: Some("legatus-sim-v1".to_string()),
                max_concurrency: 64,
                simulated_latency_ms: Some(15),
                ..Default::default()
            },
        );
        providers.insert(
            "mock-fast".to_string(),
            ProviderConfig {
                kind: ProviderKind::Mock,
                enabled: true,
                model: Some("legatus-sim-fast".to_string()),
                max_concurrency: 64,
                simulated_latency_ms: Some(10),
                ..Default::default()
            },
        );

        let mut routes = BTreeMap::new();
        for (name, targets, lb) in [
            ("commander", vec!["mock"], LoadBalanceStrategy::Priority),
            ("centurion", vec!["mock", "mock-fast"], LoadBalanceStrategy::LeastBusy),
            (
                "legionnaire",
                vec!["mock", "mock-fast"],
                LoadBalanceStrategy::RoundRobin,
            ),
            ("critic", vec!["mock"], LoadBalanceStrategy::Priority),
            ("mock", vec!["mock"], LoadBalanceStrategy::Priority),
        ] {
            routes.insert(
                name.to_string(),
                RouteConfig {
                    description: format!("{name} mock route"),
                    load_balance: lb,
                    targets: targets.into_iter().map(String::from).collect(),
                    max_retries: 1,
                },
            );
        }

        Self {
            server: ServerConfig::default(),
            storage: StorageConfig {
                database_path: db_path.into(),
            },
            orchestrator: OrchestratorConfig {
                max_global_concurrency: 64,
                default_mission_concurrency: 16,
                default_task_timeout_secs: 60,
                default_max_revisions: 2,
                default_max_budget_usd: 0.0,
            },
            circuit_breaker: CircuitBreakerConfig::default(),
            routes,
            providers,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_cors")]
    pub cors_origins: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            cors_origins: default_cors(),
        }
    }
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    7700
}

fn default_cors() -> Vec<String> {
    vec!["*".to_string()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    #[serde(default = "default_db_path")]
    pub database_path: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            database_path: default_db_path(),
        }
    }
}

fn default_db_path() -> String {
    "./data/legatus.db".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorConfig {
    #[serde(default = "default_global_concurrency")]
    pub max_global_concurrency: usize,
    #[serde(default = "default_mission_concurrency")]
    pub default_mission_concurrency: usize,
    #[serde(default = "default_timeout_secs")]
    pub default_task_timeout_secs: u64,
    #[serde(default = "default_max_revisions")]
    pub default_max_revisions: u32,
    #[serde(default)]
    pub default_max_budget_usd: f64,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            max_global_concurrency: default_global_concurrency(),
            default_mission_concurrency: default_mission_concurrency(),
            default_task_timeout_secs: default_timeout_secs(),
            default_max_revisions: default_max_revisions(),
            default_max_budget_usd: 0.0,
        }
    }
}

fn default_global_concurrency() -> usize {
    32
}

fn default_mission_concurrency() -> usize {
    8
}

fn default_timeout_secs() -> u64 {
    600
}

fn default_max_revisions() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitBreakerConfig {
    #[serde(default = "default_failure_threshold")]
    pub failure_threshold: u32,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default = "default_half_open_probes")]
    pub half_open_max_probes: u32,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: default_failure_threshold(),
            cooldown_secs: default_cooldown_secs(),
            half_open_max_probes: default_half_open_probes(),
        }
    }
}

fn default_failure_threshold() -> u32 {
    3
}

fn default_cooldown_secs() -> u64 {
    30
}

fn default_half_open_probes() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LoadBalanceStrategy {
    /// Always prefer the first healthy target in order, falling back on failure/circuit open.
    #[default]
    Priority,
    /// Rotate evenly across healthy targets (great for mixing Claude CLI + Codex CLI!).
    RoundRobin,
    /// Route to the healthy target with the fewest currently in-flight executions.
    LeastBusy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteConfig {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub load_balance: LoadBalanceStrategy,
    pub targets: Vec<String>,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
}

fn default_max_retries() -> u32 {
    2
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    GrokCli,
    ClaudeCli,
    CodexCli,
    AgyCli,
    MuseCli,
    HermesCli,
    CustomCli,
    OpenAi,
    Anthropic,
    Gemini,
    Ollama,
    Mock,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// CLI binary name or absolute path (for CLI providers).
    #[serde(default)]
    pub binary: Option<String>,
    /// HTTP base URL (for API providers).
    #[serde(default)]
    pub base_url: Option<String>,
    /// Direct API key (prefer `api_key_env` in config files).
    #[serde(default)]
    pub api_key: Option<String>,
    /// Name of env var holding API key (e.g. `OPENAI_API_KEY`).
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Default model alias or model ID.
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning effort level (e.g. "low", "medium", "high", "xhigh").
    #[serde(default)]
    pub effort: Option<String>,
    /// Claude CLI permission mode (e.g. "auto", "acceptEdits", "dontAsk", "plan", "bypassPermissions").
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Claude CLI allowed tools list.
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Claude CLI disallowed tools list.
    #[serde(default)]
    pub disallowed_tools: Vec<String>,
    /// Claude CLI fallback model.
    #[serde(default)]
    pub fallback_model: Option<String>,
    /// Claude CLI per-invocation max USD budget.
    #[serde(default)]
    pub max_budget_usd: Option<f64>,
    /// Claude CLI skip session persistence on disk.
    #[serde(default)]
    pub no_session_persistence: bool,
    /// Codex CLI sandbox policy ("read-only", "workspace-write", "danger-full-access").
    #[serde(default)]
    pub sandbox: Option<String>,
    /// Codex CLI allow execution outside a git repository.
    #[serde(default = "default_true")]
    pub skip_git_repo_check: bool,
    /// Codex CLI run ephemerally without saving session files.
    #[serde(default)]
    pub ephemeral: bool,
    /// Antigravity CLI (`agy`) execution mode ("auto", "accept-edits", "plan").
    #[serde(default)]
    pub agy_mode: Option<String>,
    /// Antigravity CLI (`agy`) run in OS sandbox.
    #[serde(default)]
    pub agy_sandbox: bool,
    /// Antigravity CLI (`agy`) auto-approve tool permissions in headless mode.
    #[serde(default)]
    pub dangerously_skip_permissions: bool,
    /// Antigravity CLI (`agy`) run with embedded server (`--no-server`) instead of shared server.
    #[serde(default)]
    pub no_server: bool,
    /// Muse Code CLI (`muse`) provider ("meta" | "echo") or Hermes provider override.
    #[serde(default)]
    pub cli_provider: Option<String>,
    /// Muse Code CLI (`muse`) approval mode ("untrusted" | "on-request" | "never").
    #[serde(default)]
    pub approval_mode: Option<String>,
    /// Muse / Hermes `--yolo` bypass approvals & sandbox for unattended local runs.
    #[serde(default)]
    pub yolo: bool,
    /// Hermes CLI comma-separated toolsets override.
    #[serde(default)]
    pub toolsets: Option<String>,
    /// Hermes CLI max tool-calling iterations per turn.
    #[serde(default)]
    pub max_turns: Option<u32>,
    /// Run CLI agents inside isolated git worktrees by default.
    #[serde(default)]
    pub use_worktree: bool,
    /// Extra CLI flags appended verbatim.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Custom CLI argument template supporting `{prompt}`, `{model}`, `{system_prompt}`, `{working_dir}`.
    #[serde(default)]
    pub args_template: Vec<String>,
    /// Whether custom CLI expects prompt over stdin.
    #[serde(default = "default_true")]
    pub stdin_prompt: bool,
    /// Maximum concurrent executions for this specific provider.
    #[serde(default = "default_provider_concurrency")]
    pub max_concurrency: usize,
    /// Pricing metadata for HTTP providers (USD per 1M input tokens).
    #[serde(default)]
    pub input_cost_per_million: f64,
    /// Pricing metadata for HTTP providers (USD per 1M output tokens).
    #[serde(default)]
    pub output_cost_per_million: f64,
    /// Optional extra HTTP headers (e.g. OpenRouter HTTP-Referer / X-Title).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Mock provider simulated latency in milliseconds.
    #[serde(default)]
    pub simulated_latency_ms: Option<u64>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            kind: ProviderKind::Mock,
            enabled: true,
            binary: None,
            base_url: None,
            api_key: None,
            api_key_env: None,
            model: None,
            effort: None,
            permission_mode: None,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            fallback_model: None,
            max_budget_usd: None,
            no_session_persistence: false,
            sandbox: None,
            skip_git_repo_check: true,
            ephemeral: false,
            agy_mode: None,
            agy_sandbox: false,
            dangerously_skip_permissions: false,
            no_server: false,
            cli_provider: None,
            approval_mode: None,
            yolo: false,
            toolsets: None,
            max_turns: None,
            use_worktree: false,
            extra_args: Vec::new(),
            args_template: Vec::new(),
            stdin_prompt: true,
            max_concurrency: default_provider_concurrency(),
            input_cost_per_million: 0.0,
            output_cost_per_million: 0.0,
            headers: BTreeMap::new(),
            simulated_latency_ms: None,
        }
    }
}

impl ProviderConfig {
    pub fn resolve_api_key(&self) -> Option<String> {
        if let Some(key) = &self.api_key
            && !key.trim().is_empty() {
                return Some(key.clone());
            }
        if let Some(env_name) = &self.api_key_env
            && let Ok(val) = std::env::var(env_name)
                && !val.trim().is_empty() {
                    return Some(val);
                }
        None
    }
}

fn default_true() -> bool {
    true
}

fn default_provider_concurrency() -> usize {
    8
}

fn default_routes() -> BTreeMap<String, RouteConfig> {
    let mut routes = BTreeMap::new();
    routes.insert(
        "commander".to_string(),
        RouteConfig {
            description: "Strategic planner and final synthesizer".to_string(),
            load_balance: LoadBalanceStrategy::Priority,
            targets: vec![
                "grok-cli".into(),
                "claude-cli-opus".into(),
                "codex-cli-high".into(),
                "agy-cli".into(),
                "muse-cli".into(),
                "hermes-cli".into(),
                "claude-cli".into(),
                "codex-cli".into(),
                "anthropic".into(),
                "openai".into(),
                "gemini".into(),
                "openrouter".into(),
                "ollama".into(),
                "mock".into(),
            ],
            max_retries: 2,
        },
    );
    routes.insert(
        "centurion".to_string(),
        RouteConfig {
            description: "Cohort lead / complex specialist worker".to_string(),
            load_balance: LoadBalanceStrategy::LeastBusy,
            targets: vec![
                "grok-cli".into(),
                "claude-cli".into(),
                "codex-cli".into(),
                "agy-cli".into(),
                "muse-cli".into(),
                "hermes-cli".into(),
                "anthropic".into(),
                "openai".into(),
                "openrouter".into(),
                "gemini".into(),
                "ollama".into(),
                "mock".into(),
            ],
            max_retries: 2,
        },
    );
    routes.insert(
        "legionnaire".to_string(),
        RouteConfig {
            description: "High-concurrency worker pool spanning Grok Build, Codex, Claude Code, Antigravity, Muse Code, and Hermes CLIs".to_string(),
            load_balance: LoadBalanceStrategy::RoundRobin,
            targets: vec![
                "grok-cli".into(),
                "codex-cli".into(),
                "claude-cli".into(),
                "agy-cli".into(),
                "muse-cli".into(),
                "hermes-cli".into(),
                "openai".into(),
                "anthropic".into(),
                "openrouter".into(),
                "gemini".into(),
                "ollama".into(),
                "mock".into(),
            ],
            max_retries: 2,
        },
    );
    routes.insert(
        "cli-legion".to_string(),
        RouteConfig {
            description: "Pure 6-CLI swarm pool balancing across Grok Build, Codex, Claude Code, Antigravity, Muse Code, and Hermes".to_string(),
            load_balance: LoadBalanceStrategy::RoundRobin,
            targets: vec![
                "grok-cli".into(),
                "codex-cli".into(),
                "claude-cli".into(),
                "agy-cli".into(),
                "muse-cli".into(),
                "hermes-cli".into(),
            ],
            max_retries: 2,
        },
    );
    routes.insert(
        "critic".to_string(),
        RouteConfig {
            description: "Independent verification and quality review".to_string(),
            load_balance: LoadBalanceStrategy::Priority,
            targets: vec![
                "codex-cli-high".into(),
                "claude-cli".into(),
                "openai".into(),
                "anthropic".into(),
                "gemini".into(),
                "mock".into(),
            ],
            max_retries: 1,
        },
    );
    routes.insert(
        "mock".to_string(),
        RouteConfig {
            description: "Offline simulation route".to_string(),
            load_balance: LoadBalanceStrategy::Priority,
            targets: vec!["mock".into()],
            max_retries: 0,
        },
    );
    routes
}

fn default_providers() -> BTreeMap<String, ProviderConfig> {
    let mut providers = BTreeMap::new();

    providers.insert(
        "grok-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::GrokCli,
            enabled: true,
            binary: Some("grok".into()),
            effort: Some("medium".into()),
            permission_mode: Some("auto".into()),
            max_concurrency: 6,
            ..Default::default()
        },
    );

    providers.insert(
        "claude-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::ClaudeCli,
            enabled: true,
            binary: Some("claude".into()),
            model: Some("sonnet".into()),
            effort: Some("medium".into()),
            permission_mode: Some("auto".into()),
            max_concurrency: 6,
            ..Default::default()
        },
    );

    providers.insert(
        "claude-cli-opus".to_string(),
        ProviderConfig {
            kind: ProviderKind::ClaudeCli,
            enabled: true,
            binary: Some("claude".into()),
            model: Some("opus".into()),
            effort: Some("high".into()),
            permission_mode: Some("auto".into()),
            max_concurrency: 3,
            ..Default::default()
        },
    );

    providers.insert(
        "codex-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::CodexCli,
            enabled: true,
            binary: Some("codex".into()),
            effort: Some("medium".into()),
            sandbox: Some("workspace-write".into()),
            skip_git_repo_check: true,
            max_concurrency: 6,
            ..Default::default()
        },
    );

    providers.insert(
        "codex-cli-high".to_string(),
        ProviderConfig {
            kind: ProviderKind::CodexCli,
            enabled: true,
            binary: Some("codex".into()),
            effort: Some("high".into()),
            sandbox: Some("workspace-write".into()),
            skip_git_repo_check: true,
            max_concurrency: 3,
            ..Default::default()
        },
    );

    providers.insert(
        "agy-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::AgyCli,
            enabled: true,
            binary: Some("agy".into()),
            effort: Some("medium".into()),
            agy_mode: Some("auto".into()),
            agy_sandbox: false,
            dangerously_skip_permissions: false,
            no_server: false,
            max_concurrency: 6,
            ..Default::default()
        },
    );

    providers.insert(
        "muse-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::MuseCli,
            enabled: true,
            binary: Some("muse".into()),
            cli_provider: Some("meta".into()),
            effort: Some("medium".into()),
            approval_mode: Some("never".into()),
            max_concurrency: 6,
            ..Default::default()
        },
    );

    providers.insert(
        "muse-cli-echo".to_string(),
        ProviderConfig {
            kind: ProviderKind::MuseCli,
            enabled: false,
            binary: Some("muse".into()),
            cli_provider: Some("echo".into()),
            max_concurrency: 16,
            ..Default::default()
        },
    );

    providers.insert(
        "hermes-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::HermesCli,
            enabled: true,
            binary: Some("hermes".into()),
            effort: Some("medium".into()),
            yolo: false,
            max_concurrency: 6,
            ..Default::default()
        },
    );

    providers.insert(
        "openai".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAi,
            enabled: true,
            base_url: Some("https://api.openai.com/v1".into()),
            api_key_env: Some("OPENAI_API_KEY".into()),
            model: Some("gpt-4.1".into()),
            max_concurrency: 16,
            input_cost_per_million: 2.0,
            output_cost_per_million: 8.0,
            ..Default::default()
        },
    );

    providers.insert(
        "openrouter".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAi,
            enabled: true,
            base_url: Some("https://openrouter.ai/api/v1".into()),
            api_key_env: Some("OPENROUTER_API_KEY".into()),
            model: Some("anthropic/claude-sonnet-4".into()),
            max_concurrency: 16,
            ..Default::default()
        },
    );

    providers.insert(
        "anthropic".to_string(),
        ProviderConfig {
            kind: ProviderKind::Anthropic,
            enabled: true,
            base_url: Some("https://api.anthropic.com".into()),
            api_key_env: Some("ANTHROPIC_API_KEY".into()),
            model: Some("claude-sonnet-4-20250514".into()),
            max_concurrency: 12,
            input_cost_per_million: 3.0,
            output_cost_per_million: 15.0,
            ..Default::default()
        },
    );

    providers.insert(
        "gemini".to_string(),
        ProviderConfig {
            kind: ProviderKind::Gemini,
            enabled: true,
            base_url: Some("https://generativelanguage.googleapis.com".into()),
            api_key_env: Some("GEMINI_API_KEY".into()),
            model: Some("gemini-2.5-pro".into()),
            max_concurrency: 16,
            input_cost_per_million: 1.25,
            output_cost_per_million: 10.0,
            ..Default::default()
        },
    );

    providers.insert(
        "ollama".to_string(),
        ProviderConfig {
            kind: ProviderKind::Ollama,
            enabled: false,
            base_url: Some("http://127.0.0.1:11434".into()),
            model: Some("qwen2.5-coder:14b".into()),
            max_concurrency: 4,
            ..Default::default()
        },
    );

    providers.insert(
        "mock".to_string(),
        ProviderConfig {
            kind: ProviderKind::Mock,
            enabled: true,
            model: Some("legatus-sim-v1".into()),
            max_concurrency: 128,
            simulated_latency_ms: Some(60),
            ..Default::default()
        },
    );

    providers
}
