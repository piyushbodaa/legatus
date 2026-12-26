use legatus::board::extract_mentions;
use legatus::config::{LegatusConfig, LoadBalanceStrategy, ProviderConfig, ProviderKind, RouteConfig};
use legatus::models::{
    BoardAgentState, BoardDetail, CreateBoardRequest, CreateMissionRequest, EnlistAgentRequest,
    MissionStatus, PostBoardMessageRequest, SwarmGraph, TaskNodeSpec, TaskStatus, Topology,
    UsageStats,
};
use legatus::orchestrator::OrchestratorEngine;
use legatus::orchestrator::dag::validate_dag;
use legatus::providers::agy_cli::parse_agy_stream_line;
use legatus::providers::claude_cli::parse_claude_stream_line;
use legatus::providers::cli::Usage;
use legatus::providers::codex_cli::parse_codex_jsonl_line;
use legatus::providers::grok_cli::parse_grok_stream_line;
use legatus::providers::hermes_cli::parse_hermes_stream_line;
use legatus::providers::muse_cli::{MuseCliBackend, parse_muse_jsonl_line};
use legatus::providers::{BackendRequest, ModelBackend};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

fn base_request(objective: &str, topology: Topology) -> CreateMissionRequest {
    CreateMissionRequest {
        objective: objective.to_string(),
        title: None,
        topology,
        working_dir: None,
        commander_route: Some("commander".to_string()),
        worker_route: Some("legionnaire".to_string()),
        critic_route: Some("critic".to_string()),
        max_concurrency: Some(16),
        swarm_size: None,
        council_rounds: None,
        enable_critic: false,
        max_revisions: Some(2),
        task_timeout_secs: Some(30),
        use_worktree: None,
        allow_dynamic_spawning: false,
        max_dynamic_tasks: None,
        agents: Vec::new(),
        tasks: Vec::new(),
        initial_blackboard: HashMap::new(),
        metadata: HashMap::new(),
    }
}

fn total(usage: Option<Usage>) -> UsageStats {
    match usage {
        Some(Usage::Total(total)) => total,
        other => panic!("expected a total, got {other:?}"),
    }
}

#[test]
fn test_claude_cli_stream_json_parser() {
    let init = r#"{"type":"system","subtype":"init","session_id":"sess-abc","model":"claude-sonnet-4-5"}"#;
    let ev = parse_claude_stream_line(init).expect("should parse init");
    assert_eq!(ev.session_id.as_deref(), Some("sess-abc"));
    assert_eq!(ev.model.as_deref(), Some("claude-sonnet-4-5"));

    let assistant_tool = r#"{"type":"assistant","session_id":"sess-abc","message":{"model":"claude-sonnet-4-5","content":[{"type":"text","text":"Checking repo"},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#;
    let ev = parse_claude_stream_line(assistant_tool).expect("should parse assistant");
    assert_eq!(ev.words(), Some("Checking repo"));
    assert_eq!(ev.tools.first().map(|t| t.name.as_str()), Some("Bash"));

    let result_ok = r#"{"type":"result","subtype":"success","is_error":false,"result":"All tasks complete","session_id":"sess-abc","total_cost_usd":0.0425,"num_turns":3,"usage":{"input_tokens":1200,"output_tokens":450,"cache_read_input_tokens":300}}"#;
    let ev = parse_claude_stream_line(result_ok).expect("should parse result");
    assert!(ev.error.is_none());
    assert_eq!(ev.final_text.as_deref(), Some("All tasks complete"));
    let u = total(ev.usage);
    assert_eq!(u.input_tokens, 1200);
    assert_eq!(u.output_tokens, 450);
    assert_eq!(u.cached_tokens, 300);
    assert_eq!(u.num_turns, 3);

    let result_err = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"Rate limit 429 exceeded"}"#;
    let ev = parse_claude_stream_line(result_err).expect("should parse error result");
    assert_eq!(ev.error.as_deref(), Some("Rate limit 429 exceeded"));
}

#[test]
fn test_codex_cli_jsonl_parser() {
    let started = r#"{"type":"thread.started","thread_id":"thr-999"}"#;
    let ev = parse_codex_jsonl_line(started).expect("should parse thread.started");
    assert_eq!(ev.session_id.as_deref(), Some("thr-999"));

    let cmd = r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"git status"}}"#;
    let ev = parse_codex_jsonl_line(cmd).expect("should parse command");
    assert_eq!(ev.tools[0].name, "command_execution");
    assert_eq!(ev.tools[0].summary, "git status");
    assert!(ev.tools[0].done.is_none());

    let msg = r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Implemented auth module."}}"#;
    let ev = parse_codex_jsonl_line(msg).expect("should parse agent_message");
    assert_eq!(ev.words(), Some("Implemented auth module."));

    let turn_done = r#"{"type":"turn.completed","usage":{"input_tokens":2048,"cached_input_tokens":512,"output_tokens":384}}"#;
    let ev = parse_codex_jsonl_line(turn_done).expect("should parse turn.completed");
    let u = match ev.usage {
        Some(Usage::Step(step)) => step,
        other => panic!("expected a step, got {other:?}"),
    };
    assert_eq!(u.input_tokens, 2048);
    assert_eq!(u.cached_tokens, 512);
    assert_eq!(u.output_tokens, 384);

    let fail = r#"{"type":"turn.failed","error":{"message":"sandbox denied"}}"#;
    let ev = parse_codex_jsonl_line(fail).expect("should parse turn.failed");
    assert_eq!(ev.error.as_deref(), Some("sandbox denied"));
}

#[test]
fn test_agy_cli_stream_json_parser() {
    let init = r#"{"event":"init","conversation_id":"conv-agy-1","init":{"cwd":"/repo","model":"Gemini 4 Neon (High)","permission_mode":"request-review"}}"#;
    let ev = parse_agy_stream_line(init).expect("parse agy init");
    assert_eq!(ev.session_id.as_deref(), Some("conv-agy-1"));
    assert_eq!(ev.model.as_deref(), Some("Gemini 4 Neon (High)"));

    let tool = r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo check"}}}}"#;
    let ev = parse_agy_stream_line(tool).expect("parse agy tool");
    assert_eq!(ev.tools.first().map(|t| t.name.as_str()), Some("run_command"));

    let delta = r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello from agy"}}"#;
    let ev = parse_agy_stream_line(delta).expect("parse agy delta");
    assert_eq!(ev.words(), Some("Hello from agy"));

    let result = r#"{"event":"result","result":{"conversation_id":"conv-agy-1","status":"SUCCESS","response":"Final agy answer","num_turns":2,"usage":{"input_tokens":5000,"output_tokens":320,"cache_read_tokens":2000}}}"#;
    let ev = parse_agy_stream_line(result).expect("parse agy result");
    assert_eq!(ev.final_text.as_deref(), Some("Final agy answer"));
    let u = total(ev.usage);
    assert_eq!(u.input_tokens, 5000);
    assert_eq!(u.output_tokens, 320);
    assert_eq!(u.cached_tokens, 2000);
    assert_eq!(u.num_turns, 2);
}

#[test]
fn test_muse_cli_jsonl_parser() {
    let usage_line = r#"{"schema_version":1,"stream":{"kind":"session","id":"muse-sess-1"},"payload_type":"run.usage","payload":{"kind":"run_usage","models":[{"model":"muse-spark-1.2","input_tokens":800,"cached_tokens":100,"output_tokens":250}],"calls":2}}"#;
    let ev = parse_muse_jsonl_line(usage_line).expect("parse muse usage");
    assert_eq!(ev.session_id.as_deref(), Some("muse-sess-1"));
    assert_eq!(ev.model.as_deref(), Some("muse-spark-1.2"));
    let u = total(ev.usage);
    assert_eq!(u.input_tokens, 800);
    assert_eq!(u.output_tokens, 250);
    assert_eq!(u.cached_tokens, 100);
    assert_eq!(u.num_turns, 2);

    let done_line = r#"{"schema_version":1,"stream":{"kind":"session","id":"muse-sess-1"},"payload_type":"run.terminal.completed","payload":{"kind":"run_terminal","terminal":"completed","text":"Muse finished analysis","reason":null}}"#;
    let ev = parse_muse_jsonl_line(done_line).expect("parse muse terminal");
    assert_eq!(ev.final_text.as_deref(), Some("Muse finished analysis"));

    let fail_line = r#"{"schema_version":1,"stream":{"kind":"session","id":"muse-sess-1"},"payload_type":"run.terminal.failed","payload":{"reason":"API quota exhausted"}}"#;
    let ev = parse_muse_jsonl_line(fail_line).expect("parse muse fail");
    assert_eq!(ev.error.as_deref(), Some("API quota exhausted"));
}

#[test]
fn test_hermes_cli_stream_json_parser() {
    let init = r#"{"type":"system","subtype":"init","model":"anthropic/claude-sonnet-4","session_id":"hermes-42","timestamp":1700000000000}"#;
    let ev = parse_hermes_stream_line(init).expect("parse hermes init");
    assert_eq!(ev.model.as_deref(), Some("anthropic/claude-sonnet-4"));
    assert_eq!(ev.session_id.as_deref(), Some("hermes-42"));

    let delta = r#"{"type":"text","text":"Working on task...","timestamp":1700000000010}"#;
    let ev = parse_hermes_stream_line(delta).expect("parse hermes text");
    assert_eq!(ev.words(), Some("Working on task..."));

    let tool = r#"{"type":"tool_use","name":"terminal","input":{"cmd":"pytest"},"timestamp":1700000000020}"#;
    let ev = parse_hermes_stream_line(tool).expect("parse hermes tool");
    assert_eq!(ev.tools.first().map(|t| t.name.as_str()), Some("terminal"));

    let res = r#"{"type":"result","session_id":"hermes-42","exit_code":0,"text":"Hermes complete","tokens":{"input":900,"output":180,"total":1080,"cache_read":120},"duration_ms":420}"#;
    let ev = parse_hermes_stream_line(res).expect("parse hermes result");
    assert_eq!(ev.final_text.as_deref(), Some("Hermes complete"));
    let u = total(ev.usage);
    assert_eq!(u.input_tokens, 900);
    assert_eq!(u.output_tokens, 180);
    assert_eq!(u.cached_tokens, 120);
}

#[test]
fn test_grok_cli_stream_json_parser() {
    let init = r#"{"type":"system","session_id":"grok-s1","model":"grok-build"}"#;
    let ev = parse_grok_stream_line(init).expect("parse grok init");
    assert_eq!(ev.session_id.as_deref(), Some("grok-s1"));
    assert_eq!(ev.model.as_deref(), Some("grok-build"));

    let delta = r#"{"type":"stream_event","event":{"delta":{"text":"Building module..."}}}"#;
    let ev = parse_grok_stream_line(delta).expect("parse grok delta");
    assert_eq!(ev.words(), Some("Building module..."));

    let tool = r#"{"type":"tool_use","name":"bash","input":{"cmd":"cargo test"}}"#;
    let ev = parse_grok_stream_line(tool).expect("parse grok tool");
    assert_eq!(ev.tools.first().map(|t| t.name.as_str()), Some("bash"));

    let done = r#"{"type":"result","session_id":"grok-s1","is_error":false,"result":"Shipped cleanly","total_cost_usd":0.015,"usage":{"input_tokens":1400,"output_tokens":310,"cache_read_input_tokens":400}}"#;
    let ev = parse_grok_stream_line(done).expect("parse grok result");
    assert!(ev.error.is_none());
    assert_eq!(ev.final_text.as_deref(), Some("Shipped cleanly"));
    let u = total(ev.usage);
    assert_eq!(u.input_tokens, 1400);
    assert_eq!(u.output_tokens, 310);
    assert_eq!(u.cached_tokens, 400);
}

#[tokio::test]
async fn test_live_muse_echo_cli_execution_if_installed() {
    if which::which("muse").is_err() {
        return;
    }
    let backend = MuseCliBackend::new(
        "muse-echo-test".into(),
        ProviderConfig {
            kind: ProviderKind::MuseCli,
            enabled: true,
            binary: Some("muse".into()),
            cli_provider: Some("echo".into()),
            no_session_persistence: true,
            ..Default::default()
        },
    );
    let resp = backend
        .execute(BackendRequest {
            agent_name: "probe".into(),
            phase: "board_turn".into(),
            prompt: "hello legatus muse driver".into(),
            ..Default::default()
        })
        .await
        .expect("live muse echo execution should succeed");
    assert!(
        resp.content.contains("hello legatus muse driver"),
        "unexpected muse echo output: {}",
        resp.content
    );
    assert!(resp.session_id.is_some());
}

#[test]
fn test_board_mention_extraction() {
    let mentions = extract_mentions(
        "Hey @architect and @codex-eng, cc @all (ignore foo@example.com and @self_sender)",
        "self_sender",
    );
    assert_eq!(mentions, vec!["architect", "codex-eng", "all"]);
}

#[tokio::test]
async fn test_message_board_reactive_swarm_and_communication_graph() {
    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");

    // Create a persistent Message Board with 3 enlisted agents and an opening @mention!
    let created = engine
        .boards
        .create_board(CreateBoardRequest {
            name: "Core Product".into(),
            department: "EPD".into(),
            goal: "Ship authentication v2".into(),
            working_dir: None,
            max_concurrency: Some(8),
            max_messages: Some(50),
            max_hops: Some(3),
            agents: vec![
                EnlistAgentRequest {
                    handle: "architect".into(),
                    role: "Lead Architect".into(),
                    department: Some("EPD".into()),
                    route: "mock".into(),
                    model_override: None,
                    system_prompt: None,
                    working_dir: None,
                    use_worktree: None,
                    initial_brief: None,
                },
                EnlistAgentRequest {
                    handle: "backend".into(),
                    role: "Backend Engineer".into(),
                    department: Some("EPD".into()),
                    route: "mock-fast".into(),
                    model_override: None,
                    system_prompt: None,
                    working_dir: None,
                    use_worktree: None,
                    initial_brief: None,
                },
                EnlistAgentRequest {
                    handle: "reviewer".into(),
                    role: "Security Reviewer".into(),
                    department: Some("Security".into()),
                    route: "mock".into(),
                    model_override: None,
                    system_prompt: None,
                    working_dir: None,
                    use_worktree: None,
                    initial_brief: None,
                },
            ],
            initial_message: Some("@architect please design auth v2 and coordinate the team".into()),
        })
        .expect("board creation should succeed");

    // Wait for the multi-hop @architect -> @backend + @reviewer -> @architect cascade to settle!
    let settled: BoardDetail = engine
        .boards
        .wait_until_idle(&created.board.id, Duration::from_secs(10))
        .await
        .expect("wait_until_idle");

    assert!(
        settled.messages.len() >= 4,
        "expected cascading board messages, got {}",
        settled.messages.len()
    );
    // All agents must return to `waiting` when idle
    assert!(
        settled
            .agents
            .iter()
            .all(|a| a.state == BoardAgentState::Waiting)
    );
    // Every agent persisted its session_id and exchanged messages
    assert!(settled.agents.iter().all(|a| a.session_id.is_some()));
    assert!(settled.agents.iter().all(|a| a.messages_sent >= 1));

    // Verify global communication graph across boards
    let graph: SwarmGraph = engine.boards.graph(None).expect("graph build");
    assert_eq!(graph.totals.total_boards, 1);
    assert_eq!(graph.totals.total_agents, 3);
    assert_eq!(graph.totals.waiting_agents, 3);
    assert!(graph.totals.total_messages >= 4);
    assert!(
        graph
            .edges
            .iter()
            .any(|e| e.source == "architect" && e.target == "backend"),
        "expected architect -> backend edge in {:?}",
        graph.edges
    );
    assert!(
        graph
            .edges
            .iter()
            .any(|e| e.source == "architect" && e.target == "reviewer"),
        "expected architect -> reviewer edge in {:?}",
        graph.edges
    );
}

#[test]
fn test_dag_validation_and_cycle_detection() {
    let valid = vec![
        TaskNodeSpec {
            key: "a".into(),
            title: "A".into(),
            description: "Task A".into(),
            role: "legionnaire".into(),
            route: "mock".into(),
            model_override: None,
            depends_on: vec![],
            verification_criteria: None,
            system_prompt: None,
            working_dir: None,
            use_worktree: None,
            priority: 1,
        },
        TaskNodeSpec {
            key: "b".into(),
            title: "B".into(),
            description: "Task B".into(),
            role: "legionnaire".into(),
            route: "mock".into(),
            model_override: None,
            depends_on: vec!["a".into()],
            verification_criteria: None,
            system_prompt: None,
            working_dir: None,
            use_worktree: None,
            priority: 1,
        },
    ];
    assert!(validate_dag(&valid).is_ok());

    // Introduce cycle a -> b -> a
    let mut cyclic = valid.clone();
    cyclic[0].depends_on = vec!["b".into()];
    assert!(validate_dag(&cyclic).is_err());

    // Unknown dependency
    let mut missing = valid;
    missing[1].depends_on = vec!["ghost".into()];
    assert!(validate_dag(&missing).is_err());
}

#[tokio::test]
async fn test_legion_hierarchy_end_to_end() {
    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");

    let mut req = base_request("Build a distributed payment gateway in Rust", Topology::Legion);
    req.enable_critic = true;
    req.initial_blackboard
        .insert("language".into(), json!("Rust"));

    let detail = engine
        .run_mission_blocking(req)
        .await
        .expect("legion mission should succeed");

    assert_eq!(detail.mission.status, MissionStatus::Completed);
    assert_eq!(detail.tasks.len(), 5);
    assert!(
        detail
            .tasks
            .iter()
            .all(|t| t.status == TaskStatus::Completed)
    );
    assert!(detail.mission.final_output.is_some());
    assert!(detail.blackboard.iter().any(|b| b.key == "language"));
    assert!(detail.blackboard.iter().any(|b| b.key == "mission_strategy"));
    assert!(!detail.messages.is_empty());
    // 1 planner + 5 workers + 5 critics + 1 synthesizer = 12 runs
    assert_eq!(detail.runs.len(), 12);
}

#[tokio::test]
async fn test_explicit_dag_with_critic_revision_loop() {
    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");

    let mut req = base_request("Verify critic revision loop", Topology::Dag);
    req.enable_critic = true;
    req.max_revisions = Some(2);
    req.tasks = vec![
        TaskNodeSpec {
            key: "build_core".into(),
            title: "Build Core".into(),
            description: "Implement module [TEST_CRITIC_REVISE_ONCE]".into(),
            role: "engineer".into(),
            route: "mock".into(),
            model_override: None,
            depends_on: vec![],
            verification_criteria: Some("Must address critic edge cases".into()),
            system_prompt: None,
            working_dir: None,
            use_worktree: None,
            priority: 10,
        },
        TaskNodeSpec {
            key: "verify_suite".into(),
            title: "Verify Suite".into(),
            description: "Run verification on build_core".into(),
            role: "qa".into(),
            route: "mock-fast".into(),
            model_override: None,
            depends_on: vec!["build_core".into()],
            verification_criteria: None,
            system_prompt: None,
            working_dir: None,
            use_worktree: None,
            priority: 5,
        },
    ];

    let detail = engine
        .run_mission_blocking(req)
        .await
        .expect("dag mission should succeed");

    assert_eq!(detail.mission.status, MissionStatus::Completed);
    let build_task = detail
        .tasks
        .iter()
        .find(|t| t.key == "build_core")
        .expect("build_core exists");
    assert_eq!(build_task.status, TaskStatus::Completed);
    assert_eq!(build_task.revisions, 1, "critic should trigger 1 revision");
    assert_eq!(detail.messages.iter().filter(|m| m.sender == "build_core").count(), 1);
    let artifact = detail.blackboard.iter().find(|e| e.key == "artifact_build_core").unwrap();
    assert_eq!(artifact.version, 1, "only the approved revision publishes its notes");
    assert!(
        build_task
            .output
            .as_deref()
            .unwrap_or("")
            .contains("REVISION_APPLIED")
    );
}

#[tokio::test]
async fn test_large_parallel_swarm_25_agents() {
    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");

    let mut req = base_request("Analyze 25 microservices in parallel", Topology::Swarm);
    req.swarm_size = Some(25);
    req.max_concurrency = Some(16);
    // Ad-hoc comma-separated pool balancing across two providers!
    req.worker_route = Some("mock,mock-fast".to_string());

    let detail = engine
        .run_mission_blocking(req)
        .await
        .expect("25-agent swarm should succeed");

    assert_eq!(detail.mission.status, MissionStatus::Completed);
    assert_eq!(detail.tasks.len(), 25);
    assert!(
        detail
            .tasks
            .iter()
            .all(|t| t.status == TaskStatus::Completed)
    );

    let used_mock = detail
        .tasks
        .iter()
        .filter(|t| t.assigned_provider.as_deref() == Some("mock"))
        .count();
    let used_fast = detail
        .tasks
        .iter()
        .filter(|t| t.assigned_provider.as_deref() == Some("mock-fast"))
        .count();
    assert!(used_mock >= 10, "expected load distribution to mock, got {used_mock}");
    assert!(used_fast >= 10, "expected load distribution to mock-fast, got {used_fast}");
    assert_eq!(detail.blackboard.len(), 25);
}

#[tokio::test]
async fn test_adversarial_council_multi_round() {
    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");

    let mut req = base_request("Should we use Raft or Paxos for metadata?", Topology::Council);
    req.council_rounds = Some(2);

    let detail = engine
        .run_mission_blocking(req)
        .await
        .expect("council should succeed");

    assert_eq!(detail.mission.status, MissionStatus::Completed);
    // Default 3 seats * 2 rounds = 6 debate tasks
    assert_eq!(detail.tasks.len(), 6);
    assert!(
        detail
            .tasks
            .iter()
            .all(|t| t.status == TaskStatus::Completed)
    );
    let r2_tasks: Vec<_> = detail
        .tasks
        .iter()
        .filter(|t| t.key.starts_with("r2_"))
        .collect();
    assert_eq!(r2_tasks.len(), 3);
    for t in r2_tasks {
        assert_eq!(t.depends_on.len(), 3, "round 2 must depend on all 3 round 1 positions");
    }
}

#[tokio::test]
async fn test_router_automatic_failover_and_circuit_breaker() {
    let mut cfg = LegatusConfig::mock_only(":memory:");
    // Add a broken custom CLI provider before mock in a custom route
    cfg.providers.insert(
        "bad-cli".into(),
        ProviderConfig {
            kind: ProviderKind::CustomCli,
            enabled: true,
            binary: Some("false".into()),
            stdin_prompt: false,
            max_concurrency: 4,
            ..Default::default()
        },
    );
    cfg.routes.insert(
        "resilient".into(),
        RouteConfig {
            description: "fails over from bad-cli to mock".into(),
            load_balance: LoadBalanceStrategy::Priority,
            targets: vec!["bad-cli".into(), "mock".into()],
            max_retries: 0,
        },
    );

    let engine = OrchestratorEngine::new(cfg).expect("engine init");
    let mut req = base_request("Test failover resilience", Topology::Dag);
    req.tasks = vec![TaskNodeSpec {
        key: "failover_unit".into(),
        title: "Failover Unit".into(),
        description: "Execute across resilient route".into(),
        role: "legionnaire".into(),
        route: "resilient".into(),
        model_override: None,
        depends_on: vec![],
        verification_criteria: None,
        system_prompt: None,
        working_dir: None,
        use_worktree: None,
        priority: 1,
    }];

    let detail = engine
        .run_mission_blocking(req)
        .await
        .expect("failover mission should succeed");

    assert_eq!(detail.mission.status, MissionStatus::Completed);
    assert_eq!(
        detail.tasks[0].assigned_provider.as_deref(),
        Some("mock"),
        "should have failed over seamlessly to mock"
    );
    let events = engine
        .store
        .list_events(&detail.mission.id, 100)
        .expect("events");
    assert!(
        events
            .iter()
            .any(|e| e.kind == legatus::models::SwarmEventKind::ProviderFallback),
        "expected ProviderFallback event"
    );
}

/// Simulated agents that take as long as real ones, with records in a file.
fn slow_engine(records: &std::path::Path) -> OrchestratorEngine {
    let mut cfg = LegatusConfig::drill();
    cfg.storage.database_path = records.display().to_string();
    OrchestratorEngine::new(cfg).expect("engine init")
}

fn message(content: &str) -> PostBoardMessageRequest {
    PostBoardMessageRequest {
        sender: "human".into(),
        sender_kind: "human".into(),
        content: content.into(),
    }
}

fn board_with(handles: &[(&str, &str)], first: &str) -> CreateBoardRequest {
    CreateBoardRequest {
        name: "Watch".into(),
        department: String::new(),
        goal: String::new(),
        working_dir: None,
        max_concurrency: None,
        max_messages: None,
        max_hops: None,
        agents: handles
            .iter()
            .map(|(handle, route)| EnlistAgentRequest {
                handle: (*handle).into(),
                role: "generalist".into(),
                department: None,
                route: (*route).into(),
                model_override: None,
                system_prompt: None,
                working_dir: None,
                use_worktree: None,
                initial_brief: None,
            })
            .collect(),
        initial_message: Some(first.into()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_process_can_stop_what_the_first_one_runs() {
    let folder = tempfile::tempdir().unwrap();
    let records = folder.path().join("legatus.db");
    let first = slow_engine(&records);
    let mut order = base_request("Something that takes a while", Topology::Legion);
    order.commander_route = Some("claude-cli".into());
    order.worker_route = Some("codex-cli".into());
    let (mission, running) = first.submit_mission(order).unwrap();
    let board = first
        .boards
        .create_board(board_with(&[("claude", "claude-cli")], "@claude take your time"))
        .unwrap()
        .board;
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Opening the records a second time must not close what the first one is doing.
    let second = slow_engine(&records);
    assert!(!second.store.get_mission(&mission.id).unwrap().status.is_terminal());
    assert_eq!(first.running_missions(), 1);
    assert_eq!(first.boards.working_agents(), 1);

    let start = Instant::now();
    second.cancel_mission(&mission.id).unwrap();
    second.boards.stop_board(&board.id).unwrap();
    running.await.unwrap();
    while first.boards.working_agents() > 0 && start.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(start.elapsed() < Duration::from_secs(3), "it took {:?}", start.elapsed());
    assert_eq!(first.store.get_mission(&mission.id).unwrap().status, MissionStatus::Cancelled);
    let agents = first.store.list_board_agents(&board.id).unwrap();
    assert!(agents.iter().all(|a| a.state == BoardAgentState::Stopped));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_crash_left_open_is_closed_the_next_time() {
    let folder = tempfile::tempdir().unwrap();
    let records = folder.path().join("legatus.db");
    let id = {
        let engine = slow_engine(&records);
        let mut order = base_request("Never finished", Topology::Legion);
        order.commander_route = Some("claude-cli".into());
        let (mission, running) = engine.submit_mission(order).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        // A crash: the work is gone, and nobody wrote down that it is.
        running.abort();
        let _ = running.await;
        mission.id
    };
    let start = Instant::now();
    loop {
        // The last pieces of the first engine may need a moment to go away.
        let mission = slow_engine(&records).store.get_mission(&id).unwrap();
        if mission.status == MissionStatus::Cancelled {
            assert_eq!(mission.error.as_deref(), Some(legatus::store::CLOSED));
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "it is still {:?}", mission.status);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_order_given_right_after_a_recall_is_not_lost() {
    let engine = OrchestratorEngine::new(LegatusConfig::drill()).expect("engine init");
    let board = engine
        .boards
        .create_board(board_with(&[("claude", "claude-cli")], "@claude take your time"))
        .unwrap()
        .board;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(engine.boards.interrupt(&board.id, None), 1);
    engine.boards.post_message(&board.id, message("@claude do this instead")).unwrap();

    let settled = engine.boards.wait_until_idle(&board.id, Duration::from_secs(20)).await.unwrap();
    let answers = settled.messages.iter().filter(|m| m.sender == "claude").count();
    assert_eq!(answers, 1, "one for the new order, and none for the old one: {:?}", settled.messages);
    assert_eq!(settled.agents[0].state, BoardAgentState::Waiting);
    assert_eq!(engine.boards.working_agents(), 0);
}

#[tokio::test]
async fn a_follow_up_belongs_to_the_same_campaign() {
    let engine = OrchestratorEngine::new(LegatusConfig::mock_only(":memory:")).expect("engine init");
    let first = engine
        .run_mission_blocking(base_request("Survey the harbour", Topology::Legion))
        .await
        .unwrap()
        .mission;
    let next = engine.follow_up(&first.id, base_request("Now repair it", Topology::Swarm)).unwrap();
    let second = engine.run_mission_blocking(next).await.unwrap().mission;
    let third = engine.follow_up(&second.id, base_request("And guard it", Topology::Council)).unwrap();
    engine.run_mission_blocking(third).await.unwrap();
    engine.run_mission_blocking(base_request("Something else", Topology::Swarm)).await.unwrap();

    let campaigns = engine.store.list_campaigns(10).unwrap();
    assert_eq!(campaigns.len(), 2);
    let harbour = campaigns.iter().find(|c| c.id == first.id).expect("named after its first order");
    assert_eq!(harbour.title, "Survey the harbour");
    assert_eq!(engine.store.campaign_missions(&first.id).unwrap().len(), 3);
    // The beginning of an id is enough, as long as only one starts with it.
    assert_eq!(engine.store.resolve_mission(&first.id[..8]).unwrap(), first.id);
    assert!(engine.store.resolve_mission("").is_err());
}

#[tokio::test]
async fn a_plan_from_a_file_goes_to_whoever_was_chosen() {
    let engine = OrchestratorEngine::new(LegatusConfig::mock_only(":memory:")).expect("engine init");
    let mut order = base_request("Carry out the plan", Topology::Dag);
    order.worker_route = Some("mock-fast".into());
    order.tasks = serde_json::from_str(
        r#"[
            {"key": "first", "title": "First", "description": "Begin."},
            {"key": "second", "title": "Second", "description": "Go on.", "depends_on": ["first"], "route": "mock"}
        ]"#,
    )
    .unwrap();
    let detail = engine.run_mission_blocking(order).await.unwrap();
    assert_eq!(detail.mission.status, MissionStatus::Completed);
    let by = |key: &str| detail.tasks.iter().find(|t| t.key == key).unwrap().assigned_provider.clone();
    assert_eq!(by("first").as_deref(), Some("mock-fast"), "it does not say who takes it");
    assert_eq!(by("second").as_deref(), Some("mock"), "it does");
}

#[tokio::test]
async fn an_order_nobody_could_carry_out_has_failed() {
    for formation in [Topology::Legion, Topology::Swarm, Topology::Council] {
        let engine = OrchestratorEngine::new(LegatusConfig::mock_only(":memory:")).expect("engine init");
        let mut order = base_request("Cross the river", formation);
        order.worker_route = Some("nobody".into());
        let detail = engine.run_mission_blocking(order).await.unwrap();
        assert_eq!(detail.mission.status, MissionStatus::Failed, "{formation:?}");
        let why = detail.mission.error.unwrap_or_default();
        assert!(why.contains("nobody could do their part") && why.contains("route 'nobody'"), "{why}");
        let reports = engine.store.list_agent_runs(&detail.mission.id).unwrap();
        assert!(reports.iter().all(|r| r.phase != "synthesize"), "{formation:?}: and no report was paid for");
    }
}

#[tokio::test]
async fn nobody_works_in_your_folder_if_you_asked_for_worktrees() {
    let mut config = LegatusConfig::mock_only(":memory:");
    let mut tool = config.providers["mock"].clone();
    // A command of your own. It would run where you are, whatever you ask for.
    tool.kind = ProviderKind::CustomCli;
    tool.binary = Some("cat".into());
    config.providers.insert("own-tool".into(), tool);
    let engine = OrchestratorEngine::new(config).expect("engine init");

    let run = |route: &str| {
        let mut order = base_request("Tidy up", Topology::Dag);
        order.use_worktree = Some(true);
        order.tasks = vec![
            serde_json::from_value(serde_json::json!({
                "key": "tidy", "title": "Tidy", "description": "Tidy up.", "route": route
            }))
            .unwrap(),
        ];
        engine.run_mission_blocking(order)
    };
    let detail = run("own-tool>mock").await.unwrap();
    assert_eq!(detail.tasks[0].assigned_provider.as_deref(), Some("mock"), "the next one steps in");

    let detail = run("own-tool").await.unwrap();
    assert_eq!(detail.mission.status, MissionStatus::Failed);
    let why = detail.mission.error.unwrap_or_default();
    assert!(why.contains("cannot work in a worktree"), "{why}");
}

#[test]
fn circuit_breaker_releases_half_open_probe_on_drop() {
    use legatus::config::CircuitBreakerConfig;
    use legatus::router::circuit_breaker::{CircuitBreaker, CircuitState};
    let cb = CircuitBreaker::new(CircuitBreakerConfig {
        failure_threshold: 1,
        cooldown_secs: 0,
        half_open_max_probes: 1,
    });
    cb.record_failure();
    assert_eq!(cb.snapshot().state, CircuitState::HalfOpen);
    {
        let probe = cb.acquire_probe().expect("probe slot should be granted after cooldown");
        assert!(cb.acquire_probe().is_none(), "second concurrent probe must be blocked");
        drop(probe);
    }
    let mut probe = cb.acquire_probe().expect("probe slot must be released when dropped on cancel/abort");
    probe.record_success();
    assert_eq!(cb.snapshot().state, CircuitState::Closed);
}

#[tokio::test]
async fn list_campaigns_groups_follow_ups_before_applying_limit() {
    let engine = OrchestratorEngine::new(LegatusConfig::mock_only(":memory:")).expect("engine init");
    let first = engine
        .run_mission_blocking(base_request("Campaign A order 1", Topology::Swarm))
        .await
        .unwrap();
    let follow = engine
        .follow_up(&first.mission.id, base_request("Campaign A order 2", Topology::Swarm))
        .unwrap();
    engine.run_mission_blocking(follow).await.unwrap();

    let second = engine
        .run_mission_blocking(base_request("Campaign B order 1", Topology::Swarm))
        .await
        .unwrap();

    let all = engine.store.list_campaigns(2).unwrap();
    assert_eq!(all.len(), 2, "must return 2 distinct campaigns, not drop Campaign A behind its follow-up");
    assert_eq!(all[0].id, second.mission.id);
    assert_eq!(all[1].id, first.mission.id);
    assert_eq!(all[1].orders, 2);
}

#[test]
fn blackboard_render_context_handles_multibyte_utf8_truncation() {
    let engine = OrchestratorEngine::new(LegatusConfig::mock_only(":memory:")).expect("engine init");
    let mission = legatus::models::Mission {
        id: "m-utf8".into(),
        title: "UTF-8 test".into(),
        objective: "Test".into(),
        topology: Topology::Legion,
        status: MissionStatus::Running,
        working_dir: None,
        commander_route: "mock".into(),
        worker_route: "mock".into(),
        critic_route: Some("mock".into()),
        max_concurrency: 1,
        enable_critic: false,
        max_revisions: 0,
        final_output: None,
        error: None,
        usage: UsageStats::default(),
        config_json: Value::Null,
        created_at: chrono::Utc::now(),
        started_at: None,
        completed_at: None,
    };
    engine.store.insert_mission(&mission).unwrap();
    let big = "漢".repeat(1200);
    engine.blackboard.set("m-utf8", "notes", json!(big), "scout").unwrap();
    let rendered = engine.blackboard.render_context("m-utf8", "worker", 2000).unwrap();
    assert!(rendered.contains("notes"));
    assert!(rendered.contains("truncated"));
}

#[test]
fn opencode_parser_reports_error_reasoning_and_nonzero_shell_exit() {
    use legatus::providers::opencode_cli::parse_opencode_line;
    let err = r#"{"type":"error","sessionID":"s1","error":{"name":"APIError","data":{"message":"quota exceeded"}}}"#;
    let ev = parse_opencode_line(err).expect("parse error");
    assert_eq!(ev.error.as_deref(), Some("quota exceeded"));

    let reason = r#"{"type":"reasoning","sessionID":"s1","part":{"text":"checking lockfile"}}"#;
    let ev = parse_opencode_line(reason).expect("parse reasoning");
    assert_eq!(ev.thinking.as_deref(), Some("checking lockfile"));

    let failed_shell = r#"{"type":"tool_use","sessionID":"s1","part":{"id":"t1","tool":"bash","state":{"status":"completed","input":{"command":"false"},"output":"failed","metadata":{"exit":1}}}}"#;
    let ev = parse_opencode_line(failed_shell).expect("parse failed shell");
    let done = ev.tools[0].done.as_ref().expect("tool done");
    assert!(!done.ok, "non-zero shell exit code must mark Run tool as failed");
}

#[tokio::test]
async fn council_inherits_mission_worktree_setting() {
    let mut config = LegatusConfig::mock_only(":memory:");
    let mut custom = config.providers["mock"].clone();
    custom.kind = ProviderKind::CustomCli;
    custom.binary = Some("cat".into());
    config.providers.insert("no-wt".into(), custom);
    let engine = OrchestratorEngine::new(config).expect("engine init");

    let mut req = base_request("Debate with worktrees", Topology::Council);
    req.use_worktree = Some(true);
    req.worker_route = Some("no-wt".into());
    let detail = engine.run_mission_blocking(req).await.unwrap();
    assert_eq!(
        detail.mission.status,
        MissionStatus::Failed,
        "Council seats must inherit mission use_worktree instead of overriding it with Some(false)"
    );
}

#[tokio::test]
async fn legacy_settings_file_with_removed_api_providers_loads_and_runs_cli_routes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("legatus.toml");
    std::fs::write(
        &cfg_path,
        r#"
[storage]
database_path = ":memory:"

[orchestrator]
default_max_budget_usd = 0.0

[server]
host = "127.0.0.1"
port = 7700

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[providers.mock]
kind = "mock"
model = "legatus-sim-v1"
simulated_latency_ms = 5

[routes.commander]
load_balance = "priority"
targets = ["anthropic", "openai", "mock"]

[routes.legionnaire]
load_balance = "round_robin"
targets = ["openai", "mock"]

[routes.critic]
load_balance = "priority"
targets = ["anthropic", "mock"]
"#,
    )
    .unwrap();

    let cfg = LegatusConfig::load(Some(&cfg_path), dir.path()).expect("legacy config file must load");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");
    let mut req = base_request("Verify legacy config runs", Topology::Dag);
    req.tasks = vec![TaskNodeSpec {
        key: "step".into(),
        title: "Step".into(),
        description: "Run step".into(),
        role: "legionnaire".into(),
        route: "legionnaire".into(),
        model_override: None,
        depends_on: vec![],
        verification_criteria: None,
        system_prompt: None,
        working_dir: None,
        use_worktree: None,
        priority: 1,
    }];
    let detail = engine.run_mission_blocking(req).await.unwrap();
    assert_eq!(detail.mission.status, MissionStatus::Completed);
    assert_eq!(detail.tasks[0].assigned_provider.as_deref(), Some("mock"));
}

#[tokio::test]
async fn legacy_budgeted_mission_replay_and_board_post_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legatus.db");
    let engine = OrchestratorEngine::new(LegatusConfig::mock_only(db_path.display().to_string()))
        .expect("engine init");

    // 1. Persisted mission whose config_json carried a legacy $4 spending limit.
    let detail = engine
        .run_mission_blocking(base_request("Earlier budgeted mission", Topology::Swarm))
        .await
        .unwrap();
    let mission_id = detail.mission.id.clone();

    // 2. Persisted board whose SQLite row carried a legacy $4 spending limit.
    let board = engine
        .boards
        .create_board(CreateBoardRequest {
            name: "Budgeted Board".into(),
            department: "EPD".into(),
            goal: "Test".into(),
            working_dir: None,
            max_concurrency: Some(2),
            max_messages: Some(20),
            max_hops: Some(2),
            agents: vec![EnlistAgentRequest {
                handle: "worker".into(),
                role: "engineer".into(),
                department: None,
                route: "mock".into(),
                model_override: None,
                system_prompt: None,
                working_dir: None,
                use_worktree: None,
                initial_brief: None,
            }],
            initial_message: None,
        })
        .unwrap()
        .board;

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let mut cfg_val = detail.mission.config_json.clone();
        cfg_val["max_budget_usd"] = json!(4.0);
        conn.execute(
            "UPDATE missions SET max_budget_usd = 4.0, config_json = ?1 WHERE id = ?2",
            rusqlite::params![cfg_val.to_string(), mission_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE boards SET max_budget_usd = 4.0 WHERE id = ?1",
            rusqlite::params![board.id],
        )
        .unwrap();
    }

    // Existing records remain readable.
    assert_eq!(engine.store.get_mission(&mission_id).unwrap().id, mission_id);
    assert_eq!(engine.store.get_board(&board.id).unwrap().id, board.id);
    assert_eq!(engine.store.list_campaigns(10).unwrap().len(), 2);

    // Replaying the budgeted mission fails closed instead of running uncapped.
    let replay_err = engine.replay_mission(&mission_id).unwrap_err().to_string();
    assert!(
        replay_err.contains("max_budget_usd") && replay_err.contains("no longer supported"),
        "unexpected replay error: {replay_err}"
    );

    // Waking agents on the budgeted board fails closed instead of running uncapped.
    let post_err = engine
        .boards
        .post_message(&board.id, message("@worker do more work"))
        .unwrap_err()
        .to_string();
    assert!(
        post_err.contains("$4.00") && post_err.contains("no longer supported"),
        "unexpected board post error: {post_err}"
    );
    assert!(engine.store.list_board_messages(&board.id, 0, 10).unwrap().is_empty());

    let enlist_err = engine
        .boards
        .enlist_agent(
            &board.id,
            EnlistAgentRequest {
                handle: "second".into(),
                role: "engineer".into(),
                department: None,
                route: "mock".into(),
                model_override: None,
                system_prompt: None,
                working_dir: None,
                use_worktree: None,
                initial_brief: Some("start working".into()),
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        enlist_err.contains("$4.00") && enlist_err.contains("no longer supported"),
        "unexpected board enlist error: {enlist_err}"
    );

    // JSON CreateBoardRequest with non-zero max_budget_usd also fails closed.
    let board_json_err = serde_json::from_str::<CreateBoardRequest>(
        r#"{"name":"Capped","max_budget_usd":4.0}"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        board_json_err.contains("max_budget_usd") && board_json_err.contains("no longer supported"),
        "unexpected board json error: {board_json_err}"
    );
}
