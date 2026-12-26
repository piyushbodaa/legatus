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

/// Run Legatus with a stand-in for Claude Code, so nothing real is started.
#[cfg(unix)]
fn with_agent(dir: &TempDir, script: &str, args: &[&str]) -> Output {
    use std::os::unix::fs::PermissionsExt;
    let agent = dir.path().join("agent.sh");
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let settings = format!("[providers.claude-cli]\nkind = \"claude_cli\"\nbinary = {agent:?}\n");
    let more = std::fs::read_to_string(dir.path().join("more.toml")).unwrap_or_default();
    std::fs::write(dir.path().join("agent.toml"), settings + &more).unwrap();
    Command::new(env!("CARGO_BIN_EXE_legatus"))
        .current_dir(dir)
        .args(["--db", "records.db", "--config", "agent.toml", "-C", "repo"])
        .args(args)
        .output()
        .unwrap()
}

#[cfg(unix)]
fn git(folder: &std::path::Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"];
    let output = Command::new("git").current_dir(folder).args(who).args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[cfg(unix)]
#[test]
fn work_in_worktrees_builds_on_itself_and_ends_up_on_one_branch() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    std::fs::write(repo.join("start.txt"), "start").unwrap();
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "-m", "start"]);
    let plan = json!({
        "objective": "Make two files",
        "enable_critic": true,
        "tasks": [
            {"key": "one", "title": "One", "description": "MAKE_ONE"},
            {"key": "two", "title": "Two", "description": "MAKE_TWO", "depends_on": ["one"]}
        ]
    });
    std::fs::write(dir.path().join("plan.json"), plan.to_string()).unwrap();
    // The second part only works if it can see the first. The tribune only approves of a
    // change it can see, both in the message and in the folder it is started in.
    let script = r#"#!/bin/sh
said=$(cat)
answer() { printf '{"type":"result","subtype":"success","session_id":"s","result":"%s","usage":{"input_tokens":1,"output_tokens":1}}\n' "$1"; }
case "$said" in
  *"What Was Really Changed"*"+made by one"*) [ -f one.txt ] && answer '{\"approved\": true, \"score\": 1, \"feedback\": \"good\"}' ;;
  *"What Was Really Changed"*) answer '{\"approved\": false, \"score\": 0, \"feedback\": \"no change\"}' ;;
  *MAKE_TWO*"Your Folder"*) cat one.txt > two.txt; answer two ;;
  *MAKE_ONE*"Your Folder"*) echo "made by one" > one.txt; answer one ;;
  *) answer "The report" ;;
esac
"#;
    let plan = dir.path().join("plan.json");
    let result = json_output(with_agent(&dir, script, &["march", plan.to_str().unwrap(), "--worktrees", "--json"]), true);
    assert_eq!(result["mission"]["status"], "completed", "{result:#}");
    // Worktrees that the settings ask for are the same ones.
    std::fs::write(dir.path().join("more.toml"), "use_worktree = true\n").unwrap();
    let by_settings = json_output(with_agent(&dir, script, &["march", plan.to_str().unwrap(), "--json"]), true);
    assert_eq!(by_settings["mission"]["status"], "completed", "{by_settings:#}");
    let id = result["mission"]["id"].as_str().unwrap();
    let branch = format!("legatus/{}", &id[..8]);
    let report = result["mission"]["final_output"].as_str().unwrap();
    assert!(report.contains(&format!("git merge {branch}")), "{report}");
    assert_eq!(git(&repo, &["show", &format!("{branch}:two.txt")]), "made by one");
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert!(!repo.join("one.txt").exists(), "your own files are left alone");
    let inspected = json_output(with_agent(&dir, script, &["inspect", id, "--json"]), true);
    let folder = inspected["tasks"][0]["working_dir"].as_str().unwrap();
    assert!(folder.contains("worktrees"), "the records say where the work is: {folder}");
}

#[cfg(unix)]
#[test]
fn a_quiet_agent_is_stopped_once_and_a_busy_one_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("repo")).unwrap();
    let plan = |quiet: bool| {
        let plan = json!({"objective": "Wait", "task_timeout_secs": 2, "tasks": [
            {"key": "a", "title": "Wait", "description": if quiet { "STAY_QUIET" } else { "KEEP_TALKING" }}]});
        std::fs::write(dir.path().join("plan.json"), plan.to_string()).unwrap();
        dir.path().join("plan.json").display().to_string()
    };
    let script = r#"#!/bin/sh
said=$(cat)
case "$said" in
  *STAY_QUIET*) echo started >> tries.txt; sleep 20 ;;
  *KEEP_TALKING*) for i in 1 2 3 4 5 6; do sleep 0.6
    printf '{"type":"assistant","session_id":"s","message":{"content":[{"type":"tool_use","id":"t%s","name":"Bash","input":{"command":"make"}}]}}\n' $i; done ;;
esac
printf '{"type":"result","subtype":"success","session_id":"s","result":"done","usage":{"input_tokens":1,"output_tokens":1}}\n'
"#;
    let result = json_output(with_agent(&dir, script, &["march", &plan(false), "--json"]), true);
    assert_eq!(result["mission"]["status"], "completed");
    let result = json_output(with_agent(&dir, script, &["march", &plan(true), "--json"]), false);
    let why = result["tasks"][0]["error"].as_str().unwrap();
    assert!(why.contains("no sign of life for 2s"), "{why}");
    let tries = std::fs::read_to_string(dir.path().join("repo/tries.txt")).unwrap();
    assert_eq!(tries.lines().count(), 1, "it is not started over on top of half the work");
}

#[test]
fn half_a_result_does_not_pass_for_a_whole_one() {
    let dir = tempfile::tempdir().unwrap();
    let plan = json!({"objective": "Do three things", "worker_route": "alpha", "commander_route": "zulu", "tasks": [
        {"key": "a", "title": "A", "description": "[MOCK_FAIL_ALWAYS]"},
        {"key": "b", "title": "B", "description": "Fine"},
        {"key": "c", "title": "C", "description": "Later", "depends_on": ["a"]}]});
    std::fs::write(dir.path().join("plan.json"), plan.to_string()).unwrap();
    let output = cli(&dir, &["march", "plan.json"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let told = String::from_utf8_lossy(&output.stderr);
    assert!(told.contains("Partly done. 2 of 3 parts were not done. Failed: a. Skipped: c."), "{told}");
    assert!(!output.stdout.is_empty(), "the report is still there");
    let campaigns = json_output(cli(&dir, &["campaigns", "--json"]), true);
    assert_eq!(campaigns[0]["status"], "partial");
    assert!(String::from_utf8_lossy(&cli(&dir, &["recall"]).stdout).contains("Nothing is running"));
}

#[test]
fn last_is_the_latest_of_this_project() {
    let dir = tempfile::tempdir().unwrap();
    for project in ["one", "two"] {
        std::fs::create_dir_all(dir.path().join(project).join(".git")).unwrap();
    }
    std::fs::create_dir(dir.path().join("one/sub")).unwrap();
    json_output(cli(&dir, &["-C", "one", "order", "First order", "--with", "zulu", "--json"]), true);
    json_output(cli(&dir, &["-C", "two", "order", "Second order", "--with", "zulu", "--json"]), true);
    let next = json_output(
        cli(&dir, &["-C", "one/sub", "order", "Go on", "--with", "zulu", "--after", "last", "--json"]),
        true,
    );
    let campaigns = json_output(cli(&dir, &["campaigns", "--json"]), true);
    let latest = campaigns.as_array().unwrap().iter().find(|c| c["latest"] == next["mission"]["id"]).unwrap();
    assert!(latest["title"].as_str().unwrap().contains("First order"), "{campaigns:#}");
}

#[test]
fn a_board_takes_the_names_that_muster_shows_and_no_others() {
    let dir = tempfile::tempdir().unwrap();
    let wrong = cli(&dir, &["board", "create", "Team", "--agents", "ada:nobody"]);
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("there is no cohort nobody. There are: "), "{wrong:?}");
    let failing = ["board", "create", "Team", "--agents", "ada:alpha", "--message", "@ada [MOCK_FAIL_ALWAYS]"];
    assert_eq!(cli(&dir, &failing).status.code(), Some(1), "nobody answered");
}

#[test]
fn boards_and_records_belong_to_a_project_too() {
    let dir = tempfile::tempdir().unwrap();
    for project in ["one", "two", "three"] {
        std::fs::create_dir_all(dir.path().join(project).join(".git")).unwrap();
    }
    let board = |project: &str| {
        let made = cli(&dir, &["-C", project, "board", "create", project, "--agents", "ada:alpha"]);
        String::from_utf8(made.stdout).unwrap().trim().to_string()
    };
    let one = board("one");
    let two = board("two");
    let stopped = cli(&dir, &["-C", "one", "board", "stop", "last"]);
    assert!(String::from_utf8_lossy(&stopped.stdout).contains("one is dismissed"), "{stopped:?}");
    let status = |id: &str| json_output(cli(&dir, &["board", "inspect", id, "--json"]), true)["board"]["status"].clone();
    assert_eq!((status(&one), status(&two)), (json!("stopped"), json!("active")));
    assert!(!cli(&dir, &["-C", "three", "board", "stop", "last"]).status.success());

    // Made without -C, it belongs to where you are.
    let here = json_output(cli(&dir, &["board", "create", "Here", "--json"]), true);
    let folder = std::path::Path::new(here["board"]["working_dir"].as_str().unwrap());
    assert_eq!(folder.canonicalize().unwrap(), dir.path().canonicalize().unwrap());

    // Records named in a project's settings are the same from everywhere in it.
    let project = dir.path().join("three");
    std::fs::create_dir(project.join("src")).unwrap();
    std::fs::write(project.join("legatus.toml"), "[storage]\ndatabase_path = \"mine.db\"\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_legatus"))
        .current_dir(project.join("src"))
        .env_remove("LEGATUS_DB_PATH")
        .args(["campaigns", "--json"])
        .output()
        .unwrap();
    json_output(output, true);
    assert!(project.join("mine.db").exists() && !project.join("src/mine.db").exists());
}

#[cfg(unix)]
#[test]
fn everybody_in_a_circle_goes_on_with_their_own_work() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["commit", "--quiet", "--allow-empty", "-m", "start"]);
    let script = r#"#!/bin/sh
said=$(cat)
case "$said" in *"Your Folder"*) echo "$PWD" >> work.txt ;; esac
printf '{"type":"result","subtype":"success","session_id":"s","result":"done","usage":{"input_tokens":1,"output_tokens":1}}\n'
"#;
    let result = json_output(
        with_agent(&dir, script, &["order", "Write it", "-f", "circle", "--with", "claude", "--worktrees", "--json"]),
        true,
    );
    let last: Vec<_> = result["tasks"].as_array().unwrap().iter().filter(|t| t["key"].as_str().unwrap().starts_with("r2_")).collect();
    assert!(last.len() > 1, "{result:#}");
    for task in last {
        let folder = task["working_dir"].as_str().unwrap();
        let lines = std::fs::read_to_string(std::path::Path::new(folder).join("work.txt")).unwrap();
        let seat = task["key"].as_str().unwrap().trim_start_matches("r2_");
        assert_eq!(lines.lines().count(), 2, "{lines}");
        assert!(lines.lines().all(|l| l.contains(seat)), "{seat}: {lines}");
    }
    let report = result["mission"]["final_output"].as_str().unwrap();
    assert!(report.contains("-r2_") && !report.contains("-r1_"), "{report}");
}
