use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use legatus::api::build_router;
use legatus::board::extract_mentions;
use legatus::config::{LegatusConfig, LoadBalanceStrategy, ProviderConfig, ProviderKind, RouteConfig};
use legatus::models::{
    BoardAgentState, BoardDetail, CreateBoardRequest, CreateMissionRequest, EnlistAgentRequest,
    MissionDetail, MissionStatus, SwarmGraph, TaskNodeSpec, TaskStatus, Topology,
};
use legatus::orchestrator::OrchestratorEngine;
use legatus::orchestrator::dag::validate_dag;
use legatus::providers::agy_cli::parse_agy_stream_line;
use legatus::providers::claude_cli::parse_claude_stream_line;
use legatus::providers::codex_cli::parse_codex_jsonl_line;
use legatus::providers::grok_cli::parse_grok_stream_line;
use legatus::providers::hermes_cli::parse_hermes_stream_line;
use legatus::providers::muse_cli::{MuseCliBackend, parse_muse_jsonl_line};
use legatus::providers::{BackendRequest, ModelBackend};
use legatus::tui::handle_key_event;
use legatus::tui::state::{ActiveTab, GraphScope, Modal, TuiApp};
use legatus::tui::views;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tower::ServiceExt;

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
        max_budget_usd: None,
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

#[test]
fn test_claude_cli_stream_json_parser() {
    let init = r#"{"type":"system","subtype":"init","session_id":"sess-abc","model":"claude-sonnet-4-5"}"#;
    let ev = parse_claude_stream_line(init).expect("should parse init");
    assert_eq!(ev.session_id.as_deref(), Some("sess-abc"));
    assert_eq!(ev.model.as_deref(), Some("claude-sonnet-4-5"));

    let assistant_tool = r#"{"type":"assistant","session_id":"sess-abc","message":{"model":"claude-sonnet-4-5","content":[{"type":"text","text":"Checking repo"},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#;
    let ev = parse_claude_stream_line(assistant_tool).expect("should parse assistant");
    assert_eq!(ev.text_delta.as_deref(), Some("Checking repo"));
    assert_eq!(ev.tool_use.as_ref().map(|t| t.0.as_str()), Some("Bash"));

    let result_ok = r#"{"type":"result","subtype":"success","is_error":false,"result":"All tasks complete","session_id":"sess-abc","total_cost_usd":0.0425,"num_turns":3,"usage":{"input_tokens":1200,"output_tokens":450,"cache_read_input_tokens":300}}"#;
    let ev = parse_claude_stream_line(result_ok).expect("should parse result");
    assert!(!ev.is_error);
    assert_eq!(ev.final_result.as_deref(), Some("All tasks complete"));
    let u = ev.usage.expect("usage present");
    assert_eq!(u.input_tokens, 1200);
    assert_eq!(u.output_tokens, 450);
    assert_eq!(u.cached_tokens, 300);
    assert_eq!(u.num_turns, 3);
    assert!((u.cost_usd - 0.0425).abs() < 1e-6);

    let result_err = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"Rate limit 429 exceeded"}"#;
    let ev = parse_claude_stream_line(result_err).expect("should parse error result");
    assert!(ev.is_error);
    assert_eq!(ev.error_message.as_deref(), Some("Rate limit 429 exceeded"));
}

#[test]
fn test_codex_cli_jsonl_parser() {
    let started = r#"{"type":"thread.started","thread_id":"thr-999"}"#;
    let ev = parse_codex_jsonl_line(started).expect("should parse thread.started");
    assert_eq!(ev.thread_id.as_deref(), Some("thr-999"));

    let cmd = r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"git status"}}"#;
    let ev = parse_codex_jsonl_line(cmd).expect("should parse command");
    assert_eq!(
        ev.tool_use,
        Some(("command_execution".to_string(), "git status".to_string()))
    );

    let msg = r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Implemented auth module."}}"#;
    let ev = parse_codex_jsonl_line(msg).expect("should parse agent_message");
    assert_eq!(ev.text_delta.as_deref(), Some("Implemented auth module."));

    let turn_done = r#"{"type":"turn.completed","usage":{"input_tokens":2048,"cached_input_tokens":512,"output_tokens":384}}"#;
    let ev = parse_codex_jsonl_line(turn_done).expect("should parse turn.completed");
    let u = ev.usage.expect("usage present");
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
    assert_eq!(ev.conversation_id.as_deref(), Some("conv-agy-1"));
    assert_eq!(ev.model.as_deref(), Some("Gemini 4 Neon (High)"));

    let tool = r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo check"}}}}"#;
    let ev = parse_agy_stream_line(tool).expect("parse agy tool");
    assert_eq!(ev.tool_use.as_ref().map(|t| t.0.as_str()), Some("run_command"));

    let delta = r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello from agy"}}"#;
    let ev = parse_agy_stream_line(delta).expect("parse agy delta");
    assert_eq!(ev.text_delta.as_deref(), Some("Hello from agy"));

    let result = r#"{"event":"result","result":{"conversation_id":"conv-agy-1","status":"SUCCESS","response":"Final agy answer","num_turns":2,"usage":{"input_tokens":5000,"output_tokens":320,"cache_read_tokens":2000}}}"#;
    let ev = parse_agy_stream_line(result).expect("parse agy result");
    assert_eq!(ev.final_response.as_deref(), Some("Final agy answer"));
    let u = ev.usage.expect("agy usage");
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
    let u = ev.usage.expect("muse usage");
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
    assert_eq!(ev.text_delta.as_deref(), Some("Working on task..."));

    let tool = r#"{"type":"tool_use","name":"terminal","input":{"cmd":"pytest"},"timestamp":1700000000020}"#;
    let ev = parse_hermes_stream_line(tool).expect("parse hermes tool");
    assert_eq!(ev.tool_use.as_ref().map(|t| t.0.as_str()), Some("terminal"));

    let res = r#"{"type":"result","session_id":"hermes-42","exit_code":0,"text":"Hermes complete","tokens":{"input":900,"output":180,"total":1080,"cache_read":120},"duration_ms":420}"#;
    let ev = parse_hermes_stream_line(res).expect("parse hermes result");
    assert_eq!(ev.final_text.as_deref(), Some("Hermes complete"));
    let u = ev.usage.expect("hermes usage");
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
    assert_eq!(ev.text_delta.as_deref(), Some("Building module..."));

    let tool = r#"{"type":"tool_use","name":"bash","input":{"cmd":"cargo test"}}"#;
    let ev = parse_grok_stream_line(tool).expect("parse grok tool");
    assert_eq!(ev.tool_use.as_ref().map(|t| t.0.as_str()), Some("bash"));

    let done = r#"{"type":"result","session_id":"grok-s1","is_error":false,"result":"Shipped cleanly","total_cost_usd":0.015,"usage":{"input_tokens":1400,"output_tokens":310,"cache_read_input_tokens":400}}"#;
    let ev = parse_grok_stream_line(done).expect("parse grok result");
    assert!(!ev.is_error);
    assert_eq!(ev.final_result.as_deref(), Some("Shipped cleanly"));
    let u = ev.usage.expect("grok usage");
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
    let app = build_router(engine.clone());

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
            max_budget_usd: None,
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
    // All agents must return to `waiting` (costing $0 when idle)
    assert!(
        settled
            .agents
            .iter()
            .all(|a| a.state == BoardAgentState::Waiting)
    );
    // Every agent persisted its session_id and exchanged messages
    assert!(settled.agents.iter().all(|a| a.session_id.is_some()));
    assert!(settled.agents.iter().all(|a| a.messages_sent >= 1));

    // Verify Replit-style global communication graph endpoint `/api/v1/graph`
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/graph")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let graph: SwarmGraph = serde_json::from_slice(&body).unwrap();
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

#[tokio::test]
async fn test_tui_all_tabs_braille_graph_and_modals_render_cleanly() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");
    let mut app = TuiApp::new(engine.clone(), None);

    let backend = TestBackend::new(140, 42);
    let mut terminal = Terminal::new(backend).expect("test terminal");

    // 1. Render empty-state Welcome Hero screen (logo + 6-CLI ready dock)
    terminal
        .draw(|f| views::draw(f, &app))
        .expect("welcome hero render");
    let hero_text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(hero_text.contains("Legatus"), "welcome title missing");
    assert!(hero_text.contains("Type a message..."), "grok prompt placeholder missing");
    assert!(hero_text.contains("grok"), "grok CLI dock missing");
    assert!(hero_text.contains("codex"), "codex CLI dock missing");

    // 2. Test inline slash-command suggestion drawer + running `/demo` via direct typing!
    for ch in "/demo".chars() {
        handle_key_event(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(!app.matching_slash_commands().is_empty());
    terminal
        .draw(|f| views::draw(f, &app))
        .expect("slash suggestions drawer render");
    handle_key_event(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    for b in &app.boards.clone() {
        let _ = engine
            .boards
            .wait_until_idle(&b.id, Duration::from_secs(5))
            .await;
    }
    app.refresh_data();
    app.on_tick();

    // 3. Render all 3 redesigned tabs (Board, Graph, Fleet)
    for tab in ActiveTab::ALL {
        app.tab = *tab;
        terminal
            .draw(|f| views::draw(f, &app))
            .expect("tab render should not panic");
    }

    // 4. Verify Global Galaxy Braille graph renders Unicode Braille markers & board bubbles
    app.tab = ActiveTab::Graph;
    app.graph_scope = GraphScope::GlobalGalaxy;
    terminal
        .draw(|f| views::draw(f, &app))
        .expect("galaxy graph render");
    let buf_text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(buf_text.contains("Core Product"), "board bubble missing");
    assert!(buf_text.contains("EPD"), "department missing");
    assert!(
        buf_text.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)),
        "expected high-res Unicode Braille graph markers in rendered buffer"
    );

    // 5. Test direct @mention Tab autocomplete (always-ready prompt — no `i` needed!)
    app.tab = ActiveTab::Board;
    handle_key_event(&mut app, KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE));
    handle_key_event(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(
        app.composer_input.starts_with('@') && app.composer_input.ends_with(' '),
        "expected tab autocomplete to complete @handle, got {:?}",
        app.composer_input
    );
    handle_key_event(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // 6. Render all 3 modals (Help via `/help`, Enlist via Ctrl+E, NewBoard via Ctrl+N)
    app.modal = Modal::Help;
    terminal.draw(|f| views::draw(f, &app)).expect("help modal");
    app.modal = Modal::None;
    handle_key_event(&mut app, KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    terminal.draw(|f| views::draw(f, &app)).expect("enlist modal");
    app.modal = Modal::None;
    handle_key_event(&mut app, KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
    terminal.draw(|f| views::draw(f, &app)).expect("new board modal");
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
        "bad-openai".into(),
        ProviderConfig {
            kind: ProviderKind::OpenAi,
            enabled: true,
            base_url: Some("http://127.0.0.1:9".into()),
            api_key: Some("dummy-key".into()),
            model: Some("fake-model".into()),
            max_concurrency: 4,
            ..Default::default()
        },
    );
    cfg.routes.insert(
        "resilient".into(),
        RouteConfig {
            description: "fails over from bad-openai to mock".into(),
            load_balance: LoadBalanceStrategy::Priority,
            targets: vec!["bad-openai".into(), "mock".into()],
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

#[tokio::test]
async fn test_axum_http_api_endpoints() {
    let cfg = LegatusConfig::mock_only(":memory:");
    let engine = OrchestratorEngine::new(cfg).expect("engine init");
    let app = build_router(engine);

    // 1. GET /health
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let health_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health_json["status"], "ok");

    // 2. GET /api/v1/providers
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/providers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 3. POST /api/v1/missions?wait=true
    let payload = json!({
        "objective": "Design a zero-downtime deployment pipeline",
        "topology": "swarm",
        "swarm_size": 4,
        "commander_route": "commander",
        "worker_route": "legionnaire"
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/missions?wait=true")
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let detail: MissionDetail = serde_json::from_slice(&body).unwrap();
    assert_eq!(detail.mission.status, MissionStatus::Completed);
    assert_eq!(detail.tasks.len(), 4);

    // 4. PUT /api/v1/missions/{id}/blackboard/release_gate
    let bb_uri = format!("/api/v1/missions/{}/blackboard/release_gate", detail.mission.id);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&bb_uri)
                .header("content-type", "application/json")
                .body(Body::from(json!({"value": "approved", "author": "human"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 5. GET /api/v1/stats
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/stats")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let stats: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(stats["completed_missions"], 1);
}
