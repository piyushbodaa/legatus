//! Run the public CLI against temporary records and two in-process providers.

use serde_json::{Value, json};
use std::process::{Command, Output};
use tempfile::TempDir;

fn cli(dir: &TempDir, args: &[&str]) -> Output {
    std::fs::write(
        dir.path().join("mock.toml"),
        r#"
[providers.alpha]
kind = "mock"
simulated_latency_ms = 0
[providers.zulu]
kind = "mock"
simulated_latency_ms = 0
"#,
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_legatus"))
        .current_dir(dir)
        .env_remove("LEGATUS_LOG")
        .env_remove("RUST_LOG")
        .args(["--db", "records.db", "--config", "mock.toml"])
        .args(args)
        .output()
        .unwrap()
}

fn json_output(output: Output, success: bool) -> Value {
    assert_eq!(output.status.success(), success, "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn with_preserves_the_lead_and_assigns_the_plans_reviewer() {
    let dir = tempfile::tempdir().unwrap();
    let plan = json!({
        "objective": "Check the release",
        "enable_critic": true,
        "tasks": [{"key": "a", "title": "Check", "description": "Check it"}]
    });
    std::fs::write(dir.path().join("plan.json"), plan.to_string()).unwrap();
    let result = json_output(
        cli(
            &dir,
            &["march", "plan.json", "--with", "zulu,alpha,zulu", "--json"],
        ),
        true,
    );
    let mission = &result["mission"];
    assert_eq!(mission["commander_route"], "zulu>alpha");
    assert_eq!(mission["worker_route"], "zulu,alpha");
    assert_eq!(mission["critic_route"], "alpha>zulu");
    let runs = result["runs"].as_array().unwrap();
    assert!(
        runs.iter()
            .any(|r| r["phase"] == "critic" && r["provider"] == "alpha")
    );
    assert!(
        runs.iter()
            .any(|r| r["phase"] == "synthesize" && r["provider"] == "zulu")
    );
}

#[test]
fn an_empty_selection_does_not_dispatch_to_everyone() {
    let dir = tempfile::tempdir().unwrap();
    let output = cli(&dir, &["order", "Do it", "--with", ", ,"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--with"));
    assert_eq!(
        json_output(cli(&dir, &["campaigns", "--json"]), true),
        json!([])
    );
}

#[test]
fn a_rejected_or_unavailable_review_cannot_approve_work() {
    let dir = tempfile::tempdir().unwrap();
    for (reviewer, reason) in [("alpha", "rejected"), ("missing", "missing")] {
        let plan = json!({
            "objective": "Review before publishing",
            "worker_route": "zulu", "commander_route": "zulu", "critic_route": reviewer,
            "enable_critic": true, "max_revisions": 0,
            "tasks": [
                {"key": "a", "title": "Check", "description": "Check [TEST_CRITIC_REVISE_ONCE]"},
                {"key": "b", "title": "Publish", "description": "Publish it", "depends_on": ["a"]}
            ]
        });
        std::fs::write(dir.path().join("plan.json"), plan.to_string()).unwrap();
        let result = json_output(cli(&dir, &["march", "plan.json", "--json"]), false);
        assert_eq!(result["mission"]["status"], "failed");
        let tasks = result["tasks"].as_array().unwrap();
        let check = tasks.iter().find(|t| t["key"] == "a").unwrap();
        assert_eq!(check["status"], "failed");
        assert!(check["error"].as_str().unwrap().contains(reason));
        assert!(
            tasks
                .iter()
                .any(|t| t["key"] == "b" && t["status"] == "skipped")
        );
        assert!(result["blackboard"].as_array().unwrap().is_empty());
        assert!(result["messages"].as_array().unwrap().is_empty());
    }
}

#[test]
fn report_only_prints_the_latest_orders_result() {
    let dir = tempfile::tempdir().unwrap();
    let order = ["order", "First order", "--json", "--with", "zulu"];
    let first = json_output(cli(&dir, &order), true);
    let id = first["mission"]["id"].as_str().unwrap();
    let report = cli(&dir, &["report", id]);
    let expected = first["mission"]["final_output"].as_str().unwrap();
    assert_eq!(
        String::from_utf8(report.stdout).unwrap().trim_end(),
        expected
    );

    json_output(
        cli(
            &dir,
            &[
                "order",
                "[MOCK_FAIL_ALWAYS]",
                "--with",
                "zulu",
                "--after",
                "last",
                "--json",
            ],
        ),
        false,
    );
    let report = cli(&dir, &["report"]);
    assert!(report.status.success());
    assert!(String::from_utf8_lossy(&report.stdout).contains("has no report"));
    let full = cli(&dir, &["report", id, "--full"]);
    assert!(full.status.success());
    let history = String::from_utf8(full.stdout).unwrap();
    assert!(history.contains("Legatus Mission Synthesis"));
    assert!(history.contains("simulated persistent failure"));
}

#[test]
fn muster_and_recall_look_beyond_the_first_page_of_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("records.db");
    // Keep a process using the records so opening the CLI does not recover the live order.
    let store = legatus::store::Store::open(path.to_str().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        r#"
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 10001)
        INSERT INTO missions (id, title, objective, topology, status, commander_route, worker_route,
                              max_concurrency, enable_critic, max_revisions, config_json, created_at)
        SELECT 'order-' || i, 'Order ' || i, 'Do it', 'legion',
               CASE WHEN i = 2 THEN 'running' ELSE 'completed' END,
               'zulu', 'alpha', 1, 0, 0, CASE WHEN i = 3 THEN '{"metadata":{"campaign":"order-2"}}' ELSE '{}' END,
               strftime('%Y-%m-%dT%H:%M:%S+00:00', '2020-01-01', '+' || i || ' seconds') FROM n;
        "#,
    )
    .unwrap();
    let board = json_output(
        cli(
            &dir,
            &[
                "board",
                "create",
                "Another campaign",
                "--agents",
                "ada:alpha",
                "--json",
            ],
        ),
        true,
    );
    let muster = cli(&dir, &["muster"]);
    assert!(String::from_utf8_lossy(&muster.stdout).contains("10001 campaigns"));

    db.execute("UPDATE board_agents SET state = 'working'", [])
        .unwrap();
    let ambiguous = cli(&dir, &["recall"]);
    assert!(!ambiguous.status.success());
    assert!(!store.is_recalled("order-2").unwrap());
    let board_id = board["board"]["id"].as_str().unwrap();
    assert!(cli(&dir, &["recall", board_id]).status.success());

    // Order 3 already finished, but order 2 on the same campaign is still live.
    let recall = cli(&dir, &["recall"]);
    assert!(recall.status.success());
    assert!(store.is_recalled("order-2").unwrap());
    assert!(!store.is_recalled("order-3").unwrap());
}

#[test]
fn sync_and_batched_board_cli_commands_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let created = json_output(
        cli(
            &dir,
            &[
                "board",
                "create",
                "Ops Room",
                "--agents",
                "architect:alpha,backend:zulu,reviewer:alpha",
                "--message",
                "@architect kick off",
                "--json",
            ],
        ),
        true,
    );
    let board_id = created["board"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["agents"].as_array().unwrap().len(), 3);
    assert!(created["messages"].as_array().unwrap().len() >= 4);

    let list = json_output(cli(&dir, &["board", "list", "--json"]), true);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], board_id);

    let enlist = cli(&dir, &["board", "enlist", &board_id, "qa", "--route", "zulu"]);
    assert!(enlist.status.success(), "{enlist:?}");

    let inspect = json_output(cli(&dir, &["board", "inspect", &board_id, "--json"]), true);
    assert_eq!(inspect["agents"].as_array().unwrap().len(), 4);

    let graph = json_output(cli(&dir, &["board", "graph", "--board", &board_id, "--json"]), true);
    assert_eq!(graph["totals"]["total_boards"], 1);
    assert_eq!(graph["totals"]["total_agents"], 4);
    assert!(graph["totals"]["total_edges"].as_u64().unwrap() >= 3);

    assert!(cli(&dir, &["board", "pause", &board_id]).status.success());
    let paused = json_output(cli(&dir, &["board", "inspect", &board_id, "--json"]), true);
    assert_eq!(paused["board"]["status"], "paused");

    assert!(cli(&dir, &["board", "resume", &board_id]).status.success());
    let resumed = json_output(cli(&dir, &["board", "inspect", &board_id, "--json"]), true);
    assert_eq!(resumed["board"]["status"], "active");

    assert!(cli(&dir, &["board", "stop", &board_id]).status.success());
    let stopped = json_output(cli(&dir, &["board", "inspect", &board_id, "--json"]), true);
    assert_eq!(stopped["board"]["status"], "stopped");
}
