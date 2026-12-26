use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

/// High-level orchestration topology for a mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum Topology {
    /// Hierarchical Roman Legion:
    /// Legatus (Commander) plans DAG -> Parallel Cohorts execute -> Optional Tribune/Critic verifies -> Commander synthesizes.
    #[default]
    Legion,
    /// Parallel Swarm (Map-Reduce / Fan-Out):
    /// Spawn N agents (or custom squad / sharded tasks) concurrently -> Share blackboard -> Synthesizer aggregates.
    Swarm,
    /// Multi-round Adversarial Council / Debate:
    /// Heterogeneous models/CLIs propose, cross-critique over K rounds, then reach consensus.
    Council,
    /// Deterministic Explicit DAG:
    /// Execute a caller-supplied dependency graph with per-node routes/providers/workspaces.
    Dag,
}

impl Topology {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legion => "legion",
            Self::Swarm => "swarm",
            Self::Council => "council",
            Self::Dag => "dag",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "legion" => Self::Legion,
            "swarm" => Self::Swarm,
            "council" => Self::Council,
            "dag" => Self::Dag,
            _ => Self::Legion,
        }
    }
}


/// Lifecycle state of a mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionStatus {
    Pending,
    Planning,
    Running,
    Synthesizing,
    Completed,
    /// There is a report, but some of the work was not done. `error` says what.
    Partial,
    Failed,
    Cancelled,
}

impl MissionStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Partial | Self::Failed | Self::Cancelled)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Planning => "planning",
            Self::Running => "running",
            Self::Synthesizing => "synthesizing",
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "planning" => Self::Planning,
            "running" => Self::Running,
            "synthesizing" => Self::Synthesizing,
            "completed" => Self::Completed,
            "partial" => Self::Partial,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// Lifecycle state of an individual task node inside a mission DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Ready,
    Running,
    Verifying,
    Completed,
    Failed,
    Skipped,
    Cancelled,
}

impl TaskStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Skipped | Self::Cancelled
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "ready" => Self::Ready,
            "running" => Self::Running,
            "verifying" => Self::Verifying,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// Token telemetry returned by CLI agents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageStats {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub num_turns: u32,
}

impl UsageStats {
    pub fn add_assign(&mut self, other: &UsageStats) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(other.cached_tokens);
        self.num_turns = self.num_turns.saturating_add(other.num_turns);
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

/// Optional per-agent specification for Swarm or Council missions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSpec {
    pub name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// Route name (e.g. "legionnaire", "commander") OR direct provider name (e.g. "claude-cli", "codex-cli").
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub model_override: Option<String>,
    /// Optional task/shard prompt override for this specific agent.
    #[serde(default)]
    pub task_prompt: Option<String>,
    /// Optional working directory override for CLI agents.
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Whether CLI agents should run in an isolated git worktree.
    #[serde(default)]
    pub use_worktree: Option<bool>,
}

/// Explicit task node specification for `Topology::Dag` or planner output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNodeSpec {
    /// Logical key within the mission (e.g., "plan_api", "impl_auth", "write_tests").
    pub key: String,
    pub title: String,
    pub description: String,
    #[serde(default = "default_worker_role")]
    pub role: String,
    /// Route or direct provider name. Without one, it goes to whoever works on the mission.
    #[serde(default)]
    pub route: String,
    #[serde(default)]
    pub model_override: Option<String>,
    /// Keys of upstream tasks that must complete before this task runs.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Optional quality verification rubric for critic review.
    #[serde(default)]
    pub verification_criteria: Option<String>,
    /// Optional system prompt override.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// Optional working directory for CLI agents.
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Optional git worktree isolation override for CLI agents.
    #[serde(default)]
    pub use_worktree: Option<bool>,
    /// Priority (higher runs first when multiple tasks are ready).
    #[serde(default)]
    pub priority: i32,
}

fn default_worker_role() -> String {
    "legionnaire".to_string()
}

fn default_legionnaire_route() -> String {
    "legionnaire".to_string()
}

/// Request payload to create and launch a new mission.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "CreateMissionRequestWire")]
pub struct CreateMissionRequest {
    pub objective: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub topology: Topology,
    /// Optional working directory passed to CLI agents (`claude`, `codex`, `custom_cli`).
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Route or provider for Commander (planning & synthesis).
    #[serde(default)]
    pub commander_route: Option<String>,
    /// Default route or provider for worker Legionnaires.
    #[serde(default)]
    pub worker_route: Option<String>,
    /// Optional route or provider for Tribune/Critic verification.
    #[serde(default)]
    pub critic_route: Option<String>,
    /// Maximum concurrent agents for this mission.
    #[serde(default)]
    pub max_concurrency: Option<usize>,
    /// Number of agents to spawn in Swarm mode (when `agents` is empty).
    #[serde(default)]
    pub swarm_size: Option<usize>,
    /// Number of debate rounds in Council mode (default: 2).
    #[serde(default)]
    pub council_rounds: Option<usize>,
    /// Enable critic verification & automatic revision loop on worker outputs.
    #[serde(default)]
    pub enable_critic: bool,
    /// Maximum revision cycles per task if critic rejects output.
    #[serde(default)]
    pub max_revisions: Option<u32>,
    /// Per-agent timeout override in seconds.
    #[serde(default)]
    pub task_timeout_secs: Option<u64>,
    /// Whether CLI workers should run in isolated git worktrees.
    #[serde(default)]
    pub use_worktree: Option<bool>,
    /// Allow workers in Legion/DAG mode to dynamically spawn sub-tasks (up to `max_dynamic_tasks`).
    #[serde(default)]
    pub allow_dynamic_spawning: bool,
    /// Cap on dynamically spawned tasks to prevent runaway recursion.
    #[serde(default)]
    pub max_dynamic_tasks: Option<usize>,
    /// Custom squad roster for Swarm or Council topologies.
    #[serde(default)]
    pub agents: Vec<AgentSpec>,
    /// Explicit DAG nodes for `Topology::Dag`.
    #[serde(default)]
    pub tasks: Vec<TaskNodeSpec>,
    /// Initial key-value seed entries placed on the shared blackboard before launch.
    #[serde(default)]
    pub initial_blackboard: HashMap<String, Value>,
    /// Arbitrary metadata tags attached to the mission.
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

#[derive(Deserialize)]
struct CreateMissionRequestWire {
    objective: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    topology: Topology,
    #[serde(default)]
    working_dir: Option<String>,
    #[serde(default)]
    commander_route: Option<String>,
    #[serde(default)]
    worker_route: Option<String>,
    #[serde(default)]
    critic_route: Option<String>,
    #[serde(default)]
    max_concurrency: Option<usize>,
    #[serde(default)]
    swarm_size: Option<usize>,
    #[serde(default)]
    council_rounds: Option<usize>,
    #[serde(default)]
    enable_critic: bool,
    #[serde(default)]
    max_revisions: Option<u32>,
    #[serde(default)]
    max_budget_usd: Option<f64>,
    #[serde(default)]
    task_timeout_secs: Option<u64>,
    #[serde(default)]
    use_worktree: Option<bool>,
    #[serde(default)]
    allow_dynamic_spawning: bool,
    #[serde(default)]
    max_dynamic_tasks: Option<usize>,
    #[serde(default)]
    agents: Vec<AgentSpec>,
    #[serde(default)]
    tasks: Vec<TaskNodeSpec>,
    #[serde(default)]
    initial_blackboard: HashMap<String, Value>,
    #[serde(default)]
    metadata: HashMap<String, Value>,
}

impl TryFrom<CreateMissionRequestWire> for CreateMissionRequest {
    type Error = String;

    fn try_from(wire: CreateMissionRequestWire) -> Result<Self, Self::Error> {
        reject_budget_field(wire.max_budget_usd)?;
        Ok(Self {
            objective: wire.objective,
            title: wire.title,
            topology: wire.topology,
            working_dir: wire.working_dir,
            commander_route: wire.commander_route,
            worker_route: wire.worker_route,
            critic_route: wire.critic_route,
            max_concurrency: wire.max_concurrency,
            swarm_size: wire.swarm_size,
            council_rounds: wire.council_rounds,
            enable_critic: wire.enable_critic,
            max_revisions: wire.max_revisions,
            task_timeout_secs: wire.task_timeout_secs,
            use_worktree: wire.use_worktree,
            allow_dynamic_spawning: wire.allow_dynamic_spawning,
            max_dynamic_tasks: wire.max_dynamic_tasks,
            agents: wire.agents,
            tasks: wire.tasks,
            initial_blackboard: wire.initial_blackboard,
            metadata: wire.metadata,
        })
    }
}

fn reject_budget_field(value: Option<f64>) -> Result<(), String> {
    if let Some(limit) = value
        && (!limit.is_finite() || limit != 0.0)
    {
        return Err(format!(
            "spending limit `max_budget_usd` ({limit}) is no longer supported; remove it or set it to 0 to run without a spending limit"
        ));
    }
    Ok(())
}

/// Persisted mission record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mission {
    pub id: String,
    pub title: String,
    pub objective: String,
    pub topology: Topology,
    pub status: MissionStatus,
    pub working_dir: Option<String>,
    pub commander_route: String,
    pub worker_route: String,
    pub critic_route: Option<String>,
    pub max_concurrency: usize,
    pub enable_critic: bool,
    pub max_revisions: u32,
    pub final_output: Option<String>,
    pub error: Option<String>,
    pub usage: UsageStats,
    pub config_json: Value,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Persisted task node belonging to a mission.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNode {
    pub id: String,
    pub mission_id: String,
    pub key: String,
    pub title: String,
    pub description: String,
    pub role: String,
    pub route: String,
    pub model_override: Option<String>,
    pub depends_on: Vec<String>,
    pub verification_criteria: Option<String>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub use_worktree: Option<bool>,
    pub priority: i32,
    pub status: TaskStatus,
    pub attempts: u32,
    pub revisions: u32,
    pub assigned_provider: Option<String>,
    pub assigned_model: Option<String>,
    pub session_id: Option<String>,
    pub output: Option<String>,
    pub critic_feedback: Option<String>,
    pub error: Option<String>,
    pub usage: UsageStats,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

impl TaskNode {
    pub fn from_spec(mission_id: &str, spec: TaskNodeSpec) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            mission_id: mission_id.to_string(),
            key: spec.key,
            title: spec.title,
            description: spec.description,
            role: spec.role,
            route: spec.route,
            model_override: spec.model_override,
            depends_on: spec.depends_on,
            verification_criteria: spec.verification_criteria,
            system_prompt: spec.system_prompt,
            working_dir: spec.working_dir,
            use_worktree: spec.use_worktree,
            priority: spec.priority,
            status: TaskStatus::Pending,
            attempts: 0,
            revisions: 0,
            assigned_provider: None,
            assigned_model: None,
            session_id: None,
            output: None,
            critic_feedback: None,
            error: None,
            usage: UsageStats::default(),
            created_at: Utc::now(),
            started_at: None,
            completed_at: None,
        }
    }
}

/// Record of an individual model/CLI invocation (including retries, critic reviews, planning, synthesis).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    pub id: String,
    pub mission_id: String,
    pub task_id: Option<String>,
    pub agent_name: String,
    pub phase: String,
    pub route: String,
    pub provider: String,
    pub model: String,
    pub session_id: Option<String>,
    pub status: String,
    pub duration_ms: u64,
    pub usage: UsageStats,
    pub output_preview: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Shared key-value entry on a mission's Blackboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlackboardEntry {
    pub mission_id: String,
    pub key: String,
    pub value: Value,
    pub author: String,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

/// Agent-to-agent message on a mission's shared message bus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMessage {
    pub id: String,
    pub mission_id: String,
    pub sender: String,
    pub recipient: String, // "*" for broadcast to entire legion
    pub topic: String,
    pub content: String,
    pub created_at: DateTime<Utc>,
}

/// Real-time telemetry event streamed to the terminal interface and CLI live view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmEvent {
    pub id: String,
    pub mission_id: String,
    pub task_id: Option<String>,
    pub agent: Option<String>,
    pub kind: SwarmEventKind,
    pub message: String,
    #[serde(default)]
    pub data: Value,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmEventKind {
    MissionCreated,
    MissionStatusChanged,
    PlanCreated,
    TaskQueued,
    TaskStarted,
    TaskSpawned,
    AgentLog,
    /// The next words of an agent's message. Sent live, not stored.
    AgentChunk,
    /// Reasoning, when the CLI shares it. Sent live, not stored.
    AgentThinking,
    /// A whole message that is not the last one: said before a tool was used, handed in for
    /// review, or broken off. The last one comes with the end of the task.
    AgentSaid,
    /// Which CLI and model took the work.
    AgentAssigned,
    AgentToolUse,
    AgentToolResult,
    TaskCompleted,
    TaskFailed,
    TaskRevisionRequested,
    CriticVerdict,
    BlackboardUpdated,
    AgentMessage,
    ProviderFallback,
    MissionCompleted,
    MissionFailed,
    MissionCancelled,
    BoardCreated,
    BoardAgentEnlisted,
    BoardAgentStateChanged,
    BoardMessagePosted,
    BoardStatusChanged,
}

impl SwarmEventKind {
    /// Live-only events are far too many to be worth storing.
    pub fn is_live_only(self) -> bool {
        matches!(self, Self::AgentChunk | Self::AgentThinking)
    }

    /// Whether the UI/follower needs a supplementary database record for this event.
    pub fn needs_extra(self) -> bool {
        matches!(
            self,
            Self::MissionCreated
                | Self::MissionCompleted
                | Self::MissionFailed
                | Self::MissionCancelled
                | Self::TaskQueued
                | Self::TaskSpawned
                | Self::TaskCompleted
                | Self::TaskFailed
                | Self::BoardMessagePosted
                | Self::BoardAgentEnlisted
                | Self::BoardAgentStateChanged
                | Self::BoardStatusChanged
        )
    }

    /// Durable milestones flush any buffered telemetry events in one transaction.
    pub fn flushes_event_buffer(self) -> bool {
        matches!(
            self,
            Self::MissionCreated
                | Self::PlanCreated
                | Self::MissionCompleted
                | Self::MissionFailed
                | Self::MissionCancelled
                | Self::TaskCompleted
                | Self::TaskFailed
                | Self::BoardCreated
                | Self::BoardMessagePosted
                | Self::BoardStatusChanged
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissionCreated => "mission_created",
            Self::MissionStatusChanged => "mission_status_changed",
            Self::PlanCreated => "plan_created",
            Self::TaskQueued => "task_queued",
            Self::TaskStarted => "task_started",
            Self::TaskSpawned => "task_spawned",
            Self::AgentLog => "agent_log",
            Self::AgentChunk => "agent_chunk",
            Self::AgentThinking => "agent_thinking",
            Self::AgentSaid => "agent_said",
            Self::AgentAssigned => "agent_assigned",
            Self::AgentToolUse => "agent_tool_use",
            Self::AgentToolResult => "agent_tool_result",
            Self::TaskCompleted => "task_completed",
            Self::TaskFailed => "task_failed",
            Self::TaskRevisionRequested => "task_revision_requested",
            Self::CriticVerdict => "critic_verdict",
            Self::BlackboardUpdated => "blackboard_updated",
            Self::AgentMessage => "agent_message",
            Self::ProviderFallback => "provider_fallback",
            Self::MissionCompleted => "mission_completed",
            Self::MissionFailed => "mission_failed",
            Self::MissionCancelled => "mission_cancelled",
            Self::BoardCreated => "board_created",
            Self::BoardAgentEnlisted => "board_agent_enlisted",
            Self::BoardAgentStateChanged => "board_agent_state_changed",
            Self::BoardMessagePosted => "board_message_posted",
            Self::BoardStatusChanged => "board_status_changed",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "mission_created" => Self::MissionCreated,
            "mission_status_changed" => Self::MissionStatusChanged,
            "plan_created" => Self::PlanCreated,
            "task_queued" => Self::TaskQueued,
            "task_started" => Self::TaskStarted,
            "task_spawned" => Self::TaskSpawned,
            "agent_log" => Self::AgentLog,
            "agent_chunk" => Self::AgentChunk,
            "agent_thinking" => Self::AgentThinking,
            "agent_said" => Self::AgentSaid,
            "agent_assigned" => Self::AgentAssigned,
            "agent_tool_use" => Self::AgentToolUse,
            "agent_tool_result" => Self::AgentToolResult,
            "task_completed" => Self::TaskCompleted,
            "task_failed" => Self::TaskFailed,
            "task_revision_requested" => Self::TaskRevisionRequested,
            "critic_verdict" => Self::CriticVerdict,
            "blackboard_updated" => Self::BlackboardUpdated,
            "agent_message" => Self::AgentMessage,
            "provider_fallback" => Self::ProviderFallback,
            "mission_completed" => Self::MissionCompleted,
            "mission_failed" => Self::MissionFailed,
            "mission_cancelled" => Self::MissionCancelled,
            "board_created" => Self::BoardCreated,
            "board_agent_enlisted" => Self::BoardAgentEnlisted,
            "board_agent_state_changed" => Self::BoardAgentStateChanged,
            "board_message_posted" => Self::BoardMessagePosted,
            "board_status_changed" => Self::BoardStatusChanged,
            _ => Self::AgentLog,
        }
    }
}

impl SwarmEvent {
    pub fn new(
        mission_id: impl Into<String>,
        kind: SwarmEventKind,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            mission_id: mission_id.into(),
            task_id: None,
            agent: None,
            kind,
            message: message.into(),
            data: Value::Null,
            timestamp: Utc::now(),
        }
    }

    pub fn with_task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    pub fn with_agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }
}

/// Full mission snapshot with tasks, runs, blackboard, and messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionDetail {
    pub mission: Mission,
    pub tasks: Vec<TaskNode>,
    pub runs: Vec<AgentRun>,
    pub blackboard: Vec<BlackboardEntry>,
    pub messages: Vec<AgentMessage>,
}

/// Structured output emitted by the Commander during Legion planning.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionPlan {
    #[serde(default)]
    pub strategy: String,
    pub tasks: Vec<TaskNodeSpec>,
}

/// Structured verdict emitted by the Tribune / Critic verifier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriticVerdict {
    pub approved: bool,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub feedback: String,
    #[serde(default)]
    pub required_changes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Agent Swarm x Message Board Domain Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BoardStatus {
    #[default]
    Active,
    Paused,
    Stopped,
}

impl BoardStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "active" => Self::Active,
            "paused" => Self::Paused,
            "stopped" => Self::Stopped,
            _ => Self::Active,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BoardAgentState {
    #[default]
    Waiting,
    Working,
    Paused,
    Stopped,
}

impl BoardAgentState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "waiting" => Self::Waiting,
            "working" => Self::Working,
            "paused" => Self::Paused,
            "stopped" => Self::Stopped,
            _ => Self::Waiting,
        }
    }
}

/// Persistent Swarm Message Board (chat room where persistent agents wake on `@mention`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmBoard {
    pub id: String,
    pub name: String,
    pub department: String,
    pub goal: String,
    pub working_dir: Option<String>,
    pub status: BoardStatus,
    pub max_concurrency: usize,
    pub max_messages: u64,
    pub max_hops: u32,
    pub message_count: u64,
    pub usage: UsageStats,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Persistent named agent sitting on a Swarm Message Board.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardAgent {
    pub id: String,
    pub board_id: String,
    pub handle: String,
    pub role: String,
    pub department: String,
    pub route: String,
    pub model_override: Option<String>,
    pub system_prompt: Option<String>,
    pub working_dir: Option<String>,
    pub use_worktree: Option<bool>,
    pub state: BoardAgentState,
    pub session_id: Option<String>,
    pub last_provider: Option<String>,
    pub last_model: Option<String>,
    pub last_seen_seq: u64,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub usage: UsageStats,
    pub created_at: DateTime<Utc>,
    pub last_active_at: Option<DateTime<Utc>>,
}

/// Durable message posted to a Swarm Message Board (by a human, external integration, or an agent).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardMessage {
    pub id: String,
    pub board_id: String,
    pub seq: u64,
    pub sender: String,
    pub sender_kind: String, // "human" | "agent" | "system" | "slack"
    pub mentions: Vec<String>,
    pub content: String,
    pub hop_depth: u32,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub duration_ms: u64,
    pub usage: UsageStats,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnlistAgentRequest {
    pub handle: String,
    #[serde(default = "default_worker_role")]
    pub role: String,
    #[serde(default)]
    pub department: Option<String>,
    /// Route or CLI provider (e.g. "codex-cli", "claude-cli", "agy-cli", "muse-cli", "hermes-cli", "mock").
    #[serde(default = "default_legionnaire_route")]
    pub route: String,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub use_worktree: Option<bool>,
    /// Optional opening assignment brief automatically posted as `@handle <brief>`.
    #[serde(default)]
    pub initial_brief: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "CreateBoardRequestWire")]
pub struct CreateBoardRequest {
    pub name: String,
    #[serde(default = "default_department")]
    pub department: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub max_concurrency: Option<usize>,
    #[serde(default)]
    pub max_messages: Option<u64>,
    #[serde(default)]
    pub max_hops: Option<u32>,
    #[serde(default)]
    pub agents: Vec<EnlistAgentRequest>,
    /// Optional opening message posted to the board immediately after enlisting agents.
    #[serde(default)]
    pub initial_message: Option<String>,
}

#[derive(Deserialize)]
struct CreateBoardRequestWire {
    name: String,
    #[serde(default = "default_department")]
    department: String,
    #[serde(default)]
    goal: String,
    #[serde(default)]
    working_dir: Option<String>,
    #[serde(default)]
    max_concurrency: Option<usize>,
    #[serde(default)]
    max_messages: Option<u64>,
    #[serde(default)]
    max_hops: Option<u32>,
    #[serde(default)]
    max_budget_usd: Option<f64>,
    #[serde(default)]
    agents: Vec<EnlistAgentRequest>,
    #[serde(default)]
    initial_message: Option<String>,
}

impl TryFrom<CreateBoardRequestWire> for CreateBoardRequest {
    type Error = String;

    fn try_from(wire: CreateBoardRequestWire) -> Result<Self, Self::Error> {
        reject_budget_field(wire.max_budget_usd)?;
        Ok(Self {
            name: wire.name,
            department: wire.department,
            goal: wire.goal,
            working_dir: wire.working_dir,
            max_concurrency: wire.max_concurrency,
            max_messages: wire.max_messages,
            max_hops: wire.max_hops,
            agents: wire.agents,
            initial_message: wire.initial_message,
        })
    }
}

fn default_department() -> String {
    "EPD".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostBoardMessageRequest {
    #[serde(default = "default_human_sender")]
    pub sender: String,
    #[serde(default = "default_human_kind")]
    pub sender_kind: String,
    pub content: String,
}

fn default_human_sender() -> String {
    "human".to_string()
}

fn default_human_kind() -> String {
    "human".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardDetail {
    pub board: SwarmBoard,
    pub agents: Vec<BoardAgent>,
    pub messages: Vec<BoardMessage>,
}

/// Communication graph snapshot (designed for Replit-style force/bubble swarm visualizations).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmGraph {
    pub boards: Vec<GraphBoardNode>,
    pub agents: Vec<GraphAgentNode>,
    pub edges: Vec<GraphEdge>,
    pub departments: Vec<DepartmentSummary>,
    pub totals: GraphTotals,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphBoardNode {
    pub id: String,
    pub name: String,
    pub department: String,
    pub status: BoardStatus,
    pub agent_count: usize,
    pub working_agents: usize,
    pub message_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphAgentNode {
    pub id: String,
    pub board_id: String,
    pub handle: String,
    pub role: String,
    pub department: String,
    pub route: String,
    pub provider: Option<String>,
    pub state: BoardAgentState,
    pub messages_sent: u64,
    pub messages_received: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub board_id: String,
    pub source: String,
    pub target: String,
    pub weight: u64,
    pub last_message_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepartmentSummary {
    pub department: String,
    pub board_count: usize,
    pub agent_count: usize,
    pub message_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphTotals {
    pub total_boards: usize,
    pub total_agents: usize,
    pub working_agents: usize,
    pub waiting_agents: usize,
    pub total_messages: u64,
    pub total_edges: usize,
}
