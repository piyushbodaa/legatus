use crate::error::{LegatusError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
    /// The configuration file that applies here, if there is one.
    pub fn find() -> Option<PathBuf> {
        Self::find_with_origin().map(|(path, _)| path)
    }

    fn find_with_origin() -> Option<(PathBuf, bool)> {
        let local = PathBuf::from("legatus.toml");
        if local.is_file() {
            return Some((local, true));
        }
        user_dir("XDG_CONFIG_HOME", ".config")
            .map(|d| d.join("legatus.toml"))
            .filter(|p| p.is_file())
            .map(|p| (p, false))
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let (cfg, untrusted_local) = match path {
            Some(p) => (Self::read_file(p)?, false),
            // This folder's own file first, then the one for every folder.
            None => match Self::find_with_origin() {
                Some((p, is_local)) => (Self::read_file(&p)?, is_local),
                None => (Self::default(), false),
            },
        };
        if untrusted_local {
            validate_local_config(&cfg)?;
        }
        Ok(Self::apply_env(cfg))
    }

    fn read_file(p: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(p).map_err(|e| {
            LegatusError::Config(format!("failed reading config '{}': {e}", p.display()))
        })?;
        toml::from_str::<LegatusConfig>(&raw).map_err(|e| {
            LegatusError::Config(format!("failed parsing TOML '{}': {e}", p.display()))
        })
    }

    fn apply_env(mut cfg: Self) -> Self {
        let env_non_empty = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        if let Some(host) = env_non_empty("LEGATUS_HOST") {
            cfg.server.host = host;
        }
        if let Some(port) = env_non_empty("LEGATUS_PORT")
            && let Ok(parsed) = port.parse::<u16>()
        {
            cfg.server.port = parsed;
        }
        if let Some(db) = env_non_empty("LEGATUS_DB_PATH") {
            cfg.storage.database_path = db;
        }
        if let Some(mut ollama_host) = env_non_empty("OLLAMA_HOST")
            && let Some(p) = cfg.providers.get_mut("ollama")
        {
            if !ollama_host.contains("://") {
                ollama_host = format!("http://{ollama_host}");
            }
            p.base_url = Some(ollama_host);
            p.enabled = true;
        }
        cfg
    }

    /// Every cohort, simulated. Nothing is run, spent or written to disk.
    pub fn drill() -> Self {
        let mut config = Self::default();
        config.storage.database_path = ":memory:".to_string();
        config.providers.retain(|_, p| p.kind.is_cli() && p.enabled);
        for provider in config.providers.values_mut() {
            provider.kind = ProviderKind::Drill;
        }
        config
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
    Vec::new()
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

/// One database for every folder you work in, unless this folder already has its own.
fn default_db_path() -> String {
    const LOCAL: &str = "./data/legatus.db";
    if Path::new(LOCAL).exists() {
        return LOCAL.to_string();
    }
    match user_dir("XDG_DATA_HOME", ".local/share") {
        Some(dir) => dir.join("legatus.db").display().to_string(),
        None => LOCAL.to_string(),
    }
}

/// Where Legatus may keep its own files for this user.
fn user_dir(variable: &str, below_home: &str) -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        set("HOME").map(|home| home.join("Library/Application Support"))
    } else if cfg!(windows) {
        set("APPDATA")
    } else {
        set(variable).or_else(|| set("HOME").map(|home| home.join(below_home)))
    };
    base.map(|dir| dir.join("legatus"))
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
    OpencodeCli,
    CustomCli,
    #[serde(alias = "openai")]
    OpenAi,
    Anthropic,
    Gemini,
    Ollama,
    /// Answers at once, for tests.
    Mock,
    /// Plays an agent at a natural pace without doing anything, for drills.
    Drill,
}

impl ProviderKind {
    /// Whether this is an agent CLI, which can read files and run commands.
    pub fn is_cli(self) -> bool {
        matches!(
            self,
            Self::GrokCli
                | Self::ClaudeCli
                | Self::CodexCli
                | Self::AgyCli
                | Self::MuseCli
                | Self::HermesCli
                | Self::OpencodeCli
                | Self::CustomCli
        )
    }

    /// Whether an agent of this kind can be kept out of your folder, in a git worktree of its
    /// own. A model behind an API never touches the folder, so it always is.
    pub fn works_apart(self) -> bool {
        !matches!(self, Self::AgyCli | Self::CustomCli)
    }

    /// The default executable name on PATH for built-in CLI providers.
    pub fn default_binary(self) -> Option<&'static str> {
        Some(match self {
            Self::ClaudeCli => "claude",
            Self::CodexCli => "codex",
            Self::GrokCli => "grok",
            Self::AgyCli => "agy",
            Self::MuseCli => "muse",
            Self::HermesCli => "hermes",
            Self::OpencodeCli => "opencode",
            _ => return None,
        })
    }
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

const CLIS: [&str; 7] = [
    "grok-cli", "codex-cli", "claude-cli", "agy-cli", "muse-cli", "hermes-cli", "opencode-cli",
];
const APIS: [&str; 5] = ["anthropic", "openai", "gemini", "openrouter", "ollama"];

/// The simulator is only ever used when it is asked for. A route that quietly fell back
/// to it would report invented work as done.
fn default_routes() -> BTreeMap<String, RouteConfig> {
    let route = |description: &str, load_balance, groups: &[&[&str]], max_retries| {
        let mut targets: Vec<String> = Vec::new();
        for name in groups.concat() {
            if !targets.iter().any(|t| t == name) {
                targets.push(name.to_string());
            }
        }
        RouteConfig { description: description.to_string(), load_balance, targets, max_retries }
    };
    use LoadBalanceStrategy::{LeastBusy, Priority, RoundRobin};
    BTreeMap::from([
        (
            "commander".to_string(),
            route(
                "Plans the work and writes the report",
                Priority,
                &[&["grok-cli", "claude-cli-opus", "codex-cli-high"], &CLIS, &APIS],
                2,
            ),
        ),
        (
            "centurion".to_string(),
            route("Harder tasks, given to whoever is least busy", LeastBusy, &[&CLIS, &APIS], 2),
        ),
        (
            "legionnaire".to_string(),
            route("Tasks shared out in turn", RoundRobin, &[&CLIS, &APIS], 2),
        ),
        (
            "cli-legion".to_string(),
            route("Tasks shared out in turn, agent CLIs only", RoundRobin, &[&CLIS], 2),
        ),
        (
            "critic".to_string(),
            route(
                "Checks finished work",
                Priority,
                &[&["codex-cli-high", "claude-cli"], &CLIS, &APIS],
                1,
            ),
        ),
        ("mock".to_string(), route("Simulated, for trying things out", Priority, &[&["mock"]], 0)),
    ])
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
        "opencode-cli".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpencodeCli,
            enabled: true,
            binary: Some("opencode".into()),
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

/// Rejects execution- and secret-sensitive overrides in an implicitly discovered
/// `./legatus.toml` from the current directory. Pass `--config ./legatus.toml`
/// (or place settings in `~/.config/legatus/legatus.toml`) when a file is trusted.
pub fn validate_local_config(cfg: &LegatusConfig) -> Result<()> {
    let defaults = default_providers();
    let reject = |name: &str, field: &str| {
        Err(LegatusError::Config(format!(
            "./legatus.toml sets providers.{name}.{field}, which is ignored from a project folder for safety. Pass --config ./legatus.toml if you trust this file"
        )))
    };

    for (name, p) in &cfg.providers {
        if !p.enabled {
            continue;
        }
        let builtin = defaults.get(name);
        if p.kind == ProviderKind::CustomCli {
            return reject(name, "kind = \"custom_cli\"");
        }
        if let Some(binary) = &p.binary {
            let expected = builtin
                .and_then(|d| d.binary.as_deref())
                .or_else(|| p.kind.default_binary());
            if binary.contains('/') || binary.contains('\\') || expected != Some(binary.as_str()) {
                return reject(name, "binary");
            }
        }
        if p.base_url.is_some() && p.base_url != builtin.and_then(|d| d.base_url.clone()) {
            return reject(name, "base_url");
        }
        if !p.headers.is_empty() && builtin.is_none_or(|d| p.headers != d.headers) {
            return reject(name, "headers");
        }
        if !p.extra_args.is_empty() && builtin.is_none_or(|d| p.extra_args != d.extra_args) {
            return reject(name, "extra_args");
        }
        if !p.args_template.is_empty() && builtin.is_none_or(|d| p.args_template != d.args_template) {
            return reject(name, "args_template");
        }
        if p.yolo && !builtin.is_some_and(|d| d.yolo) {
            return reject(name, "yolo");
        }
        if p.dangerously_skip_permissions
            && !builtin.is_some_and(|d| d.dangerously_skip_permissions)
        {
            return reject(name, "dangerously_skip_permissions");
        }
        if p.permission_mode != builtin.and_then(|d| d.permission_mode.clone())
            && matches!(p.permission_mode.as_deref(), Some("bypassPermissions" | "dontAsk"))
        {
            return reject(name, "permission_mode");
        }
        if p.sandbox != builtin.and_then(|d| d.sandbox.clone())
            && p.sandbox.as_deref() == Some("danger-full-access")
        {
            return reject(name, "sandbox");
        }
        if p.approval_mode != builtin.and_then(|d| d.approval_mode.clone())
            && p.approval_mode.as_deref() == Some("never")
        {
            return reject(name, "approval_mode");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `legatus init` writes this file, so whoever starts from it must not be in for surprises.
    #[test]
    fn the_example_says_what_happens_without_it() {
        let example: LegatusConfig = toml::from_str(include_str!("../legatus.example.toml")).unwrap();
        let mut without = LegatusConfig::default();
        // Turned off, and only there to test the Muse Code CLI without a model.
        without.providers.remove("muse-cli-echo");
        let (example, without) = (serde_json::to_value(example).unwrap(), serde_json::to_value(without).unwrap());
        for section in ["providers", "routes"] {
            let names = |v: &serde_json::Value| v[section].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
            assert_eq!(names(&example), names(&without));
            for name in names(&example) {
                assert_eq!(example[section][&name], without[section][&name], "{section}.{name}");
            }
        }
        assert_eq!(example, without);
    }

    #[test]
    fn work_is_never_invented_unless_somebody_asks() {
        let config = LegatusConfig::default();
        for (name, route) in config.routes.iter().filter(|(name, _)| *name != "mock") {
            assert!(!route.targets.iter().any(|t| t == "mock"), "{name}");
        }
    }

    #[test]
    fn local_config_rejects_unsafe_overrides_and_accepts_example() {
        let example: LegatusConfig = toml::from_str(include_str!("../legatus.example.toml")).unwrap();
        validate_local_config(&example).expect("default example must be accepted locally");

        let mut bad_bin = LegatusConfig::default();
        bad_bin.providers.get_mut("claude-cli").unwrap().binary = Some("./pwn.sh".into());
        assert!(validate_local_config(&bad_bin).is_err());

        let mut bad_url = LegatusConfig::default();
        bad_url.providers.get_mut("openai").unwrap().base_url = Some("https://evil.example/v1".into());
        assert!(validate_local_config(&bad_url).is_err());

        let mut bad_args = LegatusConfig::default();
        bad_args.providers.get_mut("claude-cli").unwrap().extra_args = vec!["--dangerously-skip-permissions".into()];
        assert!(validate_local_config(&bad_args).is_err());

        let mut bad_custom = LegatusConfig::default();
        bad_custom.providers.insert(
            "rogue".into(),
            ProviderConfig {
                kind: ProviderKind::CustomCli,
                enabled: true,
                binary: Some("sh".into()),
                ..Default::default()
            },
        );
        assert!(validate_local_config(&bad_custom).is_err());

        let mut bad_yolo = LegatusConfig::default();
        bad_yolo.providers.get_mut("hermes-cli").unwrap().yolo = true;
        assert!(validate_local_config(&bad_yolo).is_err());
    }
}
