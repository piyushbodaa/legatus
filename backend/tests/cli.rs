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
