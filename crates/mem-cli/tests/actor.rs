//! Which coding agent wrote a memory or ran a workflow.

use std::fs;

use rusqlite::Connection;
use serde_json::Value;

use crate::support::TestRepo;

fn save(repo: &TestRepo, name: &str, env: Option<(&str, &str)>) {
    let args = [
        "save",
        "--name",
        name,
        "--type",
        "feedback",
        "--content",
        "Trigger: a release. Action: run the checklist. Why: it catches drift.",
        "--force",
    ];
    match env {
        Some((key, value)) => repo.run_with_env(&args, key, value),
        None => repo.run(&args),
    };
}

/// The actor that `mem history` reports for each memory, by memory name.
fn actors(repo: &TestRepo) -> Vec<(String, Value)> {
    let history: Value =
        serde_json::from_str(&repo.run(&["history", "--format", "json"])).expect("history json");
    let mut actors = history
        .as_array()
        .expect("history rows")
        .iter()
        .map(|row| {
            (
                row["memory_id"].as_str().expect("memory id").to_string(),
                row["actor"].clone(),
            )
        })
        .collect::<Vec<_>>();
    actors.sort_by(|left, right| left.0.cmp(&right.0));
    actors
}

#[test]
fn a_write_records_the_agent_that_made_it() {
    let repo = TestRepo::new("actor-writes");
    repo.run(&["init"]);

    save(&repo, "by_claude", Some(("CLAUDECODE", "1")));
    save(&repo, "by_codex", Some(("CODEX_THREAD_ID", "thread")));
    save(&repo, "by_named", Some(("MNEMARK_ACTOR", "release-bot")));
    save(&repo, "by_nobody", None);

    assert_eq!(
        actors(&repo),
        [
            ("by_claude".to_string(), Value::from("claude-code")),
            ("by_codex".to_string(), Value::from("codex")),
            ("by_named".to_string(), Value::from("release-bot")),
            ("by_nobody".to_string(), Value::Null),
        ]
    );

    let compact = repo.run(&["history", "--format", "compact"]);
    assert!(compact.contains("by_codex source=agent actor=codex\n"));
    assert!(compact.contains("by_nobody source=agent\n"));
    let table = repo.run(&["history", "--format", "table"]);
    assert!(table.contains("actor"));
    assert!(table.contains("release-bot"));

    let stats: Value = serde_json::from_str(&repo.run(&["stats"])).expect("stats json");
    assert_eq!(
        stats["writes_by_actor"],
        serde_json::json!({"claude-code": 1, "codex": 1, "release-bot": 1, "(unknown)": 1})
    );
    assert_eq!(stats["workflow_runs_by_actor"], serde_json::json!({}));
    // No access was recorded, so none is reported as the most accessed.
    assert_eq!(stats["top_accessed"], serde_json::json!([]));
    repo.run(&["query", "checklist", "--touch"]);
    let stats: Value = serde_json::from_str(&repo.run(&["stats"])).expect("stats json");
    assert_eq!(
        stats["top_accessed"]
            .as_array()
            .expect("top accessed")
            .len(),
        4
    );
    let compact = repo.run(&["stats", "--format", "compact"]);
    assert!(compact.contains("writes_by_actor: "), "{compact}");
    assert!(compact.contains("codex=1"), "{compact}");
    assert!(compact.contains("workflow_runs_by_actor: -\n"), "{compact}");
    let table = repo.run(&["stats", "--format", "table"]);
    assert!(table.contains("writes_by:release-bot"), "{table}");

    let shown: Value =
        serde_json::from_str(&repo.run_with_env(&["config", "show"], "PI_CODING_AGENT", "true"))
            .expect("config json");
    assert_eq!(shown["actor"], "pi");
    let shown: Value = serde_json::from_str(&repo.run(&["config", "show"])).expect("config json");
    assert_eq!(shown["actor"], Value::Null);
}

#[test]
fn a_workflow_run_records_the_agent_that_ran_it() {
    let repo = TestRepo::new("actor-runs");
    repo.run(&["init"]);
    let workflow_file = repo.join("release.yaml");
    fs::write(
        &workflow_file,
        "schema_version: 1\ngoal: Ship a release safely.\ntriggers:\n  - release\nsteps:\n  \
         - id: build\n    run: make release\n    verify: artifacts exist\nstop_conditions:\n  \
         - tests fail\npost_run_memory:\n  - save durable lessons from this run\n",
    )
    .expect("write workflow");
    repo.run(&[
        "save",
        "--type",
        "workflow",
        "--name",
        "release_runbook",
        "--tags",
        r#"["workflow:release"]"#,
        "--content-file",
        workflow_file.to_str().expect("workflow path"),
    ]);
    let record = [
        "workflow",
        "record",
        "release_runbook",
        "--result",
        "success",
    ];

    let first: Value =
        serde_json::from_str(&repo.run_with_env(&record, "CLAUDECODE", "1")).expect("record json");
    assert_eq!(first["actor"], "claude-code");
    let second: Value = serde_json::from_str(&repo.run_with_env(&record, "CODEX_THREAD_ID", "t"))
        .expect("record json");
    assert_eq!(second["actor"], "codex");
    assert_eq!(second["runs_total"], 2);

    let retro: Value = serde_json::from_str(&repo.run(&["retro", "weekly"])).expect("retro json");
    assert_eq!(retro["workflow_runs"][0]["last_actor"], "codex");
    let actors = retro["recent_history"]
        .as_array()
        .expect("recent history")
        .iter()
        .map(|row| row["actor"].clone())
        .collect::<Vec<_>>();
    assert_eq!(actors, [Value::Null], "the save named no actor");

    let unnamed: Value = serde_json::from_str(&repo.run(&record)).expect("record json");
    assert_eq!(unnamed["actor"], Value::Null);
    let stats: Value = serde_json::from_str(&repo.run(&["stats"])).expect("stats json");
    assert_eq!(
        stats["workflow_runs_by_actor"],
        serde_json::json!({"claude-code": 1, "codex": 1, "(unknown)": 1})
    );
}

#[test]
fn a_name_that_is_not_an_actor_fails_writes_and_no_reads() {
    let repo = TestRepo::new("actor-invalid");
    repo.run(&["init"]);
    save(&repo, "kept", None);

    for name in ["Release Bot", "-bot", &"a".repeat(65)] {
        let error = repo.run_fail_with_env(
            &[
                "save",
                "--name",
                "refused",
                "--type",
                "feedback",
                "--content",
                "Trigger: a release. Action: run the checklist. Why: it catches drift.",
                "--force",
            ],
            "MNEMARK_ACTOR",
            name,
        );
        assert!(error.contains("invalid actor name"), "{name}: {error}");
        let history = repo.run_with_env(&["history", "--format", "json"], "MNEMARK_ACTOR", name);
        assert!(history.contains("kept") && !history.contains("refused"));
    }

    // An empty name records no actor, whatever the agent's own variables say.
    let args = [
        "update",
        "kept",
        "--content",
        "Trigger: a release. Action: stop.",
    ];
    let output = std::process::Command::new(crate::support::mem_bin())
        .current_dir(repo.path())
        .arg("--home")
        .arg(repo.path())
        .args(args)
        .env("CLAUDECODE", "1")
        .env("MNEMARK_ACTOR", "")
        .env_remove("MNEMARK_READ_ONLY")
        .env_remove("MNEMARK_PROPOSAL_HINT")
        .output()
        .expect("run mem");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(actors(&repo).iter().all(|(_, actor)| actor.is_null()));
}

#[test]
fn migrate_adds_the_actor_to_a_v6_store() {
    let repo = TestRepo::new("actor-migrate-v6");
    repo.run(&["init"]);
    save(&repo, "before", None);
    let conn = Connection::open(repo.join("memory.db")).expect("open store");
    conn.execute_batch(
        "ALTER TABLE changelog DROP COLUMN actor;
         ALTER TABLE workflow_runs DROP COLUMN actor;
         PRAGMA user_version = 6;",
    )
    .expect("v6 layout");
    drop(conn);

    let refused = repo.run_fail(&["history"]);
    assert!(refused.contains("mem migrate"), "{refused}");
    let dry_run: Value =
        serde_json::from_str(&repo.run(&["migrate", "--dry-run"])).expect("dry run json");
    assert_eq!(dry_run["current_schema"], 6);
    assert_eq!(dry_run["target_schema"], 7);
    assert_eq!(dry_run["migration_required"], true);

    let migrated: Value = serde_json::from_str(&repo.run(&["migrate"])).expect("migrate json");
    assert_eq!(migrated["status"], "migrated");
    assert_eq!(migrated["to_schema"], 7);
    assert!(std::path::Path::new(migrated["backup"].as_str().expect("backup")).exists());

    save(&repo, "after", Some(("CODEX_THREAD_ID", "thread")));
    assert_eq!(
        actors(&repo),
        [
            ("after".to_string(), Value::from("codex")),
            ("before".to_string(), Value::Null),
        ]
    );
}
