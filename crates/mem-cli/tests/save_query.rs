use rusqlite::Connection;
use std::fs;

use crate::support::{TestRepo, TestRuntimeStore};

#[test]
fn save_query_and_version_conflict() {
    let repo = TestRepo::new("save-query");
    repo.run(&["init"]);
    let saved = repo.run(&[
        "save",
        "--type",
        "feedback",
        "--name",
        "no_emoji",
        "--scope",
        "global",
        "--source",
        "manual",
        "--user-confirmed",
        "--tags",
        r#"["style:no-emoji"]"#,
        "--content",
        "不要使用 emoji",
    ]);
    assert!(saved.contains(r#""status":"saved""#));

    let query = repo.run(&["query", "使用"]);
    assert!(query.contains("no_emoji"));

    let conflict = repo.run(&[
        "update",
        "no_emoji",
        "--expected-version",
        "99",
        "--source",
        "manual",
        "--user-confirmed",
        "--content",
        "不要使用 emoji",
    ]);
    assert!(conflict.contains("version_conflict"));
}

#[test]
fn lifecycle_mutations_increment_versions_for_optimistic_concurrency() {
    let repo = TestRepo::new("lifecycle-versions");
    repo.run(&["init"]);
    let deleted: serde_json::Value = serde_json::from_str(&repo.run(&[
        "save",
        "--name",
        "delete_me",
        "--tags",
        "[\"test:version\"]",
        "--content",
        "delete lifecycle version probe",
        "--force",
    ]))
    .expect("delete probe save json");
    let deleted_id = deleted["id"].as_str().expect("delete probe id");
    repo.run(&["delete", "delete_me", "--expected-version", "1"]);

    repo.run(&[
        "save",
        "--name",
        "old_version",
        "--tags",
        "[\"test:version\"]",
        "--content",
        "supersede lifecycle version probe",
        "--force",
    ]);
    repo.run(&[
        "supersede",
        "old_version",
        "new_version",
        "--expected-version",
        "1",
        "--content",
        "replacement lifecycle version probe",
    ]);

    let conn = Connection::open(repo.join("memory.db")).expect("open memory db");
    let deleted_version: i64 = conn
        .query_row(
            "SELECT version FROM memories WHERE id = ?1",
            [deleted_id],
            |row| row.get(0),
        )
        .expect("deleted version");
    let superseded_version: i64 = conn
        .query_row(
            "SELECT version FROM memories WHERE name = 'old_version'",
            [],
            |row| row.get(0),
        )
        .expect("superseded version");
    assert_eq!(deleted_version, 2);
    assert_eq!(superseded_version, 2);
    drop(conn);

    let conflict = repo.run(&[
        "update",
        &format!("id:{deleted_id}"),
        "--expected-version",
        "1",
        "--content",
        "stale update must not be accepted",
    ]);
    assert!(conflict.contains("version_conflict"));
}

#[test]
fn ambiguity_soft_delete_increments_memory_version() {
    let repo = TestRepo::new("ambiguity-lifecycle-version");
    repo.run(&["init"]);
    let keep: serde_json::Value = serde_json::from_str(&repo.run(&[
        "save",
        "--name",
        "ambiguity_keep",
        "--content",
        "keep this ambiguity candidate",
        "--force",
    ]))
    .expect("keep save json");
    let drop_memory: serde_json::Value = serde_json::from_str(&repo.run(&[
        "save",
        "--name",
        "ambiguity_drop",
        "--content",
        "drop this ambiguity candidate",
        "--force",
    ]))
    .expect("drop save json");
    let memory_ids = serde_json::to_string(&vec![
        keep["id"].as_str().expect("keep id"),
        drop_memory["id"].as_str().expect("drop id"),
    ])
    .expect("memory ids");
    let ambiguity: serde_json::Value = serde_json::from_str(&repo.run(&[
        "ambiguity",
        "add",
        "--query",
        "choose lifecycle candidate",
        "--memory-ids",
        &memory_ids,
    ]))
    .expect("ambiguity json");
    let ambiguity_id = ambiguity["id"].as_i64().expect("ambiguity id").to_string();
    repo.run(&[
        "ambiguity",
        "resolve",
        &ambiguity_id,
        "--keep",
        "ambiguity_keep",
        "--soft-delete-others",
    ]);

    let conn = Connection::open(repo.join("memory.db")).expect("open memory db");
    let version: i64 = conn
        .query_row(
            "SELECT version FROM memories WHERE name = 'ambiguity_drop'",
            [],
            |row| row.get(0),
        )
        .expect("ambiguity soft-delete version");
    assert_eq!(version, 2);
}

#[test]
fn query_rejects_result_limits_above_candidate_safety_bound() {
    let repo = TestRepo::new("query-result-hard-limit");
    repo.run(&["init"]);
    let error = repo.run_fail(&["query", "bounded", "--limit", "10001"]);
    assert!(error.contains("query --limit cannot exceed 10000"));
}

#[test]
fn query_treats_punctuation_as_literal_text() {
    let repo = TestRepo::new("literal-query");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "project_scope",
        "--content",
        "Use project:NeoHsu/mnemark as the portable memory scope",
        "--force",
    ]);

    let query = repo.run(&["query", "project:NeoHsu/mnemark"]);
    assert!(query.contains("project_scope"));
}

#[test]
fn raw_query_supports_tantivy_field_syntax() {
    let repo = TestRepo::new("raw-query");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "raw_target",
        "--content",
        "raw query target content",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "raw_other",
        "--content",
        "different content",
        "--force",
    ]);

    let query = repo.run(&["query", "name:raw_target", "--raw-query"]);
    assert!(query.contains("raw_target"));
    assert!(!query.contains("raw_other"));
}

#[test]
fn fuzzy_query_matches_multiple_typo_terms() {
    let repo = TestRepo::new("fuzzy-multi-term");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "release_runbook",
        "--content",
        "release workflow checklist",
        "--force",
    ]);

    let query = repo.run(&["query", "releaze workflo", "--fuzzy", "--no-touch"]);

    assert!(query.contains("release_runbook"));
}

#[test]
fn chinese_query_uses_the_index_multilingual_tokenizer() {
    let repo = TestRepo::new("query-chinese-tokenizer");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "deployment_workflow",
        "--content",
        "正式環境部署流程與回滾檢查清單",
        "--force",
    ]);

    let query = repo.run(&["query", "部署流程", "--no-touch"]);

    assert!(query.contains("deployment_workflow"));
}

#[test]
fn fuzzy_query_tokenizes_chinese_and_english_before_matching() {
    let repo = TestRepo::new("fuzzy-chinese-tokenizer");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "mixed_release_workflow",
        "--content",
        "release 部署流程 checklist",
        "--force",
    ]);

    let query = repo.run(&["query", "releaze 部署流成", "--fuzzy", "--no-touch"]);

    assert!(query.contains("mixed_release_workflow"));
}

#[test]
fn query_supports_table_and_compact_formats() {
    let repo = TestRepo::new("query-formats");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "human_readable",
        "--tags",
        r#"["ui:format"]"#,
        "--content",
        "human readable output content",
        "--force",
    ]);

    let table = repo.run(&["query", "human readable", "--format", "table", "--no-touch"]);
    assert!(table.contains("name"));
    assert!(table.contains("human_readable"));
    assert!(!table.trim_start().starts_with('['));

    let compact = repo.run(&[
        "query",
        "human readable",
        "--format",
        "compact",
        "--no-touch",
    ]);
    assert!(compact.contains("human_readable [reference]"));
    assert!(compact.contains("tags=ui:format"));
}

#[test]
fn query_uses_store_config_default_scope() {
    let repo = TestRepo::new("query-config-scope");
    repo.run(&["init"]);
    fs::write(
        repo.join("config.toml"),
        "[query]\ndefault_scope = \"project:NeoHsu/mnemark\"\n",
    )
    .expect("write config");
    repo.run(&[
        "save",
        "--name",
        "config_global",
        "--scope",
        "global",
        "--content",
        "config scope needle global",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "config_project",
        "--scope",
        "project:NeoHsu/mnemark",
        "--content",
        "config scope needle project",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "config_other_project",
        "--scope",
        "project:Other/repo",
        "--content",
        "config scope needle other",
        "--force",
    ]);

    let query = repo.run(&["query", "config scope needle", "--no-touch"]);

    assert!(query.contains("config_global"));
    assert!(query.contains("config_project"));
    assert!(!query.contains("config_other_project"));
}

#[test]
fn query_uses_store_config_default_limit() {
    let repo = TestRepo::new("query-config-limit");
    repo.run(&["init"]);
    fs::write(repo.join("config.toml"), "[query]\ndefault_limit = 1\n").expect("write config");
    repo.run(&[
        "save",
        "--name",
        "config_limit_one",
        "--content",
        "config limit first",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "config_limit_two",
        "--content",
        "config limit second",
        "--force",
    ]);

    let query = repo.run(&["query"]);
    let rows: serde_json::Value = serde_json::from_str(&query).expect("query json");

    assert_eq!(rows.as_array().expect("query array").len(), 1);
}

#[test]
fn filtered_query_is_not_crowded_out_before_filtering() {
    let repo = TestRepo::new("filtered-query-crowding");
    repo.run(&["init"]);
    for index in 0..25 {
        let name = format!("needle_ref_{index}");
        let content = format!("needle needle needle reference crowd {index}");
        repo.insert_raw_memory(name.as_str(), name.as_str(), content.as_str());
    }
    repo.run(&[
        "save",
        "--type",
        "workflow",
        "--name",
        "needle_workflow",
        "--tags",
        r#"["workflow:test"]"#,
        "--content",
        "schema_version: 1\ngoal: needle workflow\ntriggers:\n  - needle\nsteps:\n  - id: check\n    manual: needle\nstop_conditions:\n  - stop\n",
        "--force",
    ]);
    repo.run(&["reindex"]);

    let query = repo.run(&[
        "query",
        "needle",
        "--type",
        "workflow",
        "--limit",
        "1",
        "--no-touch",
    ]);

    assert!(query.contains("needle_workflow"));
}

#[test]
fn query_relevance_rerank_is_transparent_and_prefers_trusted_sources() {
    let repo = TestRepo::new("query-rerank");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "trusted_candidate",
        "--source",
        "manual",
        "--user-confirmed",
        "--confidence",
        "high",
        "--content",
        "shared deterministic retrieval payload",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "retro_candidate",
        "--source",
        "weekly_retro",
        "--confidence",
        "low",
        "--content",
        "shared deterministic retrieval payload",
        "--force",
    ]);

    let output: serde_json::Value = serde_json::from_str(&repo.run(&[
        "query",
        "shared deterministic retrieval payload",
        "--explain-score",
    ]))
    .expect("explained query json");
    let rows = output.as_array().expect("query rows");
    assert_eq!(rows[0]["name"], "trusted_candidate");
    assert!(rows[0]["retrieval_score"]["lexical"].is_number());
    assert!(rows[0]["retrieval_score"]["source_trust"].is_number());
    assert!(rows[0]["retrieval_score"]["confidence"].is_number());
    assert!(rows[0]["retrieval_score"]["scope_specificity"].is_number());
    assert!(rows[0]["retrieval_score"]["recency"].is_number());
    assert!(
        rows[0]["retrieval_score"]["total"].as_f64() > rows[1]["retrieval_score"]["total"].as_f64()
    );
}

#[test]
fn query_is_no_touch_by_default_and_touch_is_explicit() {
    let repo = TestRepo::new("query-no-touch");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "quiet_query",
        "--content",
        "quiet query access tracking",
        "--force",
    ]);

    repo.run(&["query", "quiet"]);
    let untouched = repo.run(&["export", "--format", "json"]);
    assert!(untouched.contains(r#""access_count": 0"#));

    repo.run(&["query", "quiet", "--touch"]);
    let touched = repo.run(&["export", "--format", "json"]);
    assert!(touched.contains(r#""access_count": 1"#));
}

#[test]
fn tag_filter_uses_exact_json_membership() {
    let repo = TestRepo::new("tag-filter");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "no_emoji",
        "--tags",
        r#"["style:no-emoji"]"#,
        "--content",
        "不要使用 emoji",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "lifestyle",
        "--tags",
        r#"["lifestyle"]"#,
        "--content",
        "Lifestyle reference",
        "--force",
    ]);

    let style = repo.run(&["query", "--tags", "style"]);
    assert!(!style.contains("no_emoji"));
    assert!(!style.contains("lifestyle"));

    let exact = repo.run(&["query", "--tags", "style:no-emoji"]);
    assert!(exact.contains("no_emoji"));
    assert!(!exact.contains("lifestyle"));
}

#[test]
fn save_regenerates_colliding_slug_ids() {
    let repo = TestRepo::new("slug-collision");
    repo.run(&["init"]);
    let first = repo.run(&[
        "save",
        "--name",
        "a b",
        "--content",
        "first unique content",
        "--force",
    ]);
    let second = repo.run(&[
        "save",
        "--name",
        "a_b",
        "--content",
        "second unique content",
        "--force",
    ]);

    assert!(first.contains(r#""id":"a_b""#));
    assert!(second.contains(r#""id":"a_b_2""#));
}

#[test]
fn lower_trust_source_cannot_force_overwrite_manual_memory() {
    let repo = TestRepo::new("source-priority");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "manual_preference",
        "--source",
        "manual",
        "--user-confirmed",
        "--content",
        "manual value",
        "--force",
    ]);

    let rejected = repo.run(&[
        "save",
        "--name",
        "manual_preference",
        "--source",
        "agent",
        "--content",
        "agent replacement",
        "--force",
    ]);
    assert!(rejected.contains("lower_trust_source_cannot_overwrite"));

    let exported = repo.run(&["export", "--format", "json"]);
    assert!(exported.contains("manual value"));
    assert!(!exported.contains("agent replacement"));
}

#[test]
fn query_matches_regardless_of_letter_case() {
    let repo = TestRepo::new("query-letter-case");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "commit_style",
        "--content",
        "Use the GitHub CLI and Conventional Commits for every CHECKLIST item.",
        "--force",
    ]);

    for query in [
        "cli",
        "CLI",
        "github",
        "GITHUB",
        "conventional commits",
        "checklist",
        "Checklist",
    ] {
        let output = repo.run(&["query", query]);
        assert!(output.contains("commit_style"), "query {query:?}: {output}");
    }
    let fuzzy = repo.run(&["query", "GITHB", "--fuzzy"]);
    assert!(fuzzy.contains("commit_style"));
}

#[test]
fn operator_words_in_plain_queries_are_searched_as_text() {
    let repo = TestRepo::new("query-operator-words");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "no_emoji",
        "--content",
        "Do NOT use emoji in release notes.",
        "--force",
    ]);

    for query in ["do NOT use emoji", "emoji AND release", "NOT emoji"] {
        let output = repo.run(&["query", query]);
        assert!(output.contains("no_emoji"), "query {query:?}: {output}");
    }
    // A dangling operator word is ordinary text, not a syntax error.
    for query in [
        "AND",
        "OR",
        "NOT",
        "IN",
        "emoji AND",
        "release OR",
        "IN PROGRESS",
    ] {
        repo.run(&["query", query]);
        repo.run(&["query", query, "--fuzzy"]);
    }
    let focused = repo.run(&["prime", "--focus", "emoji AND", "--scope", "global"]);
    assert!(focused.contains("no_emoji"));
}

#[test]
fn raw_query_keeps_operator_syntax_and_reports_usage_errors() {
    let repo = TestRepo::new("query-raw-operators");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "no_emoji",
        "--content",
        "Do NOT use emoji in release notes.",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "emoji_checklist",
        "--content",
        "Emoji review checklist.",
        "--force",
    ]);

    let excluded = repo.run(&["query", "emoji NOT checklist", "--raw-query"]);
    assert!(excluded.contains("no_emoji"));
    assert!(!excluded.contains("emoji_checklist"));

    let output = repo.run_fail(&["--json-errors", "query", "emoji AND", "--raw-query"]);
    let error: serde_json::Value = serde_json::from_str(output.trim()).expect("json error");
    assert_eq!(error["code"], "usage");
    assert_eq!(error["exit_code"], 2);
    assert!(
        error["message"]
            .as_str()
            .expect("message")
            .contains("invalid --raw-query syntax")
    );
}

#[test]
fn save_accepts_operator_words_without_force() {
    let repo = TestRepo::new("save-operator-words");
    repo.run(&["init"]);

    for (name, content) in [
        (
            "sql_filter_rule",
            "Trigger: filtering rows by id. Action: write WHERE id IN (1, 2) AND status IS NOT NULL. Why: the planner uses the index.",
        ),
        ("boolean_words", "AND, OR, NOT"),
        ("status_label", "IN PROGRESS"),
        ("trailing_operator", "Stop when the queue is empty OR"),
    ] {
        let output: serde_json::Value =
            serde_json::from_str(&repo.run(&["save", "--name", name, "--content", content]))
                .expect("save json");
        assert_eq!(output["status"], "saved", "{name}: {output}");
    }
}

#[test]
fn explain_score_reports_raw_lexical_score_and_term_coverage() {
    let repo = TestRepo::new("query-explain-coverage");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "orion_release_checklist",
        "--content",
        "Review the Orion release checklist before tagging.",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--name",
        "unrelated_release_note",
        "--content",
        "Draft a short release note.",
        "--force",
    ]);

    let rows: serde_json::Value = serde_json::from_str(&repo.run(&[
        "query",
        "Orion release checklist tagging",
        "--explain-score",
    ]))
    .expect("explained query json");
    let rows = rows.as_array().expect("rows");
    assert_eq!(rows[0]["name"], "orion_release_checklist");
    assert_eq!(rows[0]["retrieval_score"]["lexical"], 1.0);
    assert_eq!(rows[0]["retrieval_score"]["term_coverage"], 1.0);
    assert_eq!(rows[1]["name"], "unrelated_release_note");
    assert_eq!(rows[1]["retrieval_score"]["term_coverage"], 0.25);
    let best_raw = rows[0]["retrieval_score"]["lexical_raw"]
        .as_f64()
        .expect("raw score");
    let other_raw = rows[1]["retrieval_score"]["lexical_raw"]
        .as_f64()
        .expect("raw score");
    assert!(best_raw > other_raw && other_raw > 0.0);

    // One weak match still normalizes to 1.0; coverage shows it is weak.
    let weak: serde_json::Value = serde_json::from_str(&repo.run(&[
        "query",
        "draft kubernetes ingress certificate rotation",
        "--explain-score",
    ]))
    .expect("explained query json");
    let weak = weak.as_array().expect("rows");
    assert_eq!(weak[0]["name"], "unrelated_release_note");
    assert_eq!(weak[0]["retrieval_score"]["lexical"], 1.0);
    assert_eq!(weak[0]["retrieval_score"]["term_coverage"], 0.2);

    let fuzzy: serde_json::Value =
        serde_json::from_str(&repo.run(&["query", "orin relase", "--fuzzy", "--explain-score"]))
            .expect("explained query json");
    assert!(fuzzy[0]["retrieval_score"]["term_coverage"].is_null());
}

fn save_status(repo: &TestRepo, name: &str, content: &str, extra: &[&str]) -> serde_json::Value {
    let mut args = vec!["save", "--name", name, "--content", content];
    args.extend_from_slice(extra);
    serde_json::from_str(&repo.run(&args)).expect("save json")
}

#[test]
fn save_does_not_hold_back_unrelated_memories_in_the_same_format() {
    let repo = TestRepo::new("save-unrelated-format");
    repo.run(&["init"]);

    // The first two are the memories the README and getting-started guide save.
    for (name, content) in [
        (
            "concise_answers",
            "Trigger: user-facing replies. Action: answer concisely. Why: explicit preference.",
        ),
        (
            "no_emoji",
            "Trigger: user-facing replies. Action: do not use emoji. Why: explicit preference.",
        ),
        (
            "rust_tests_env",
            "Trigger: running Rust tests in this repository. Action: unset CC and CXX before cargo test. Why: the pinned C toolchain breaks native builds.",
        ),
        (
            "release_approval",
            "Trigger: publishing a production release. Action: require explicit approval after checks pass. Why: a published release cannot be withdrawn.",
        ),
        (
            "commit_scope",
            "Trigger: writing a commit message. Action: use Conventional Commits with a scope. Why: the changelog is generated from commits.",
        ),
        (
            "commit_trailers",
            "Trigger: writing a commit message. Action: never add co-author trailers. Why: the user asked for a clean history.",
        ),
        (
            "zh_gist_default",
            "Trigger: 建立 GitHub Gist 時。Action: 預設使用 secret gist。Why: 使用者明確要求。",
        ),
        (
            "zh_task_runner",
            "Trigger: 執行測試或建置時。Action: 優先使用專案的 task runner。Why: 使用者明確要求。",
        ),
    ] {
        let output = save_status(&repo, name, content, &[]);
        assert_eq!(output["status"], "saved", "{name}: {output}");
    }
}

#[test]
fn save_holds_back_a_reworded_copy_of_an_existing_memory() {
    let repo = TestRepo::new("save-similar-found");
    repo.run(&["init"]);
    let original = "Trigger: publishing a production release. Action: require explicit approval after checks pass and record who approved it. Why: a published release cannot be withdrawn from downstream mirrors.";
    assert_eq!(
        save_status(&repo, "release_approval", original, &[])["status"],
        "saved"
    );

    for (name, copy) in [
        ("same_text", original),
        (
            "reason_dropped",
            "Trigger: publishing a production release. Action: require explicit approval after checks pass and record who approved it.",
        ),
        (
            "few_words_changed",
            "Trigger: publishing a production release. Action: require WRITTEN approval after checks pass and record who approved it. Why: a shipped release cannot be withdrawn from downstream mirrors.",
        ),
    ] {
        let output = save_status(&repo, name, copy, &[]);
        assert_eq!(output["status"], "similar_found", "{name}: {output}");
        assert_eq!(output["threshold"], 0.45);
        assert_eq!(output["candidates"][0]["name"], "release_approval");
        assert!(output["candidates"][0]["score"].as_f64().expect("score") >= 0.45);
    }
    let listed = repo.run(&["query", "--scope", "all"]);
    assert!(!listed.contains("same_text"));

    // `--force` records an intentional near-duplicate.
    let forced = save_status(&repo, "same_text", original, &["--force"]);
    assert_eq!(forced["status"], "saved");
}

#[test]
fn similar_memories_are_looked_up_in_the_target_scope_only() {
    let repo = TestRepo::new("save-similar-scope");
    repo.run(&["init"]);
    let content = "Trigger: publishing a production release. Action: require explicit approval after checks pass and record who approved it. Why: a published release cannot be withdrawn from downstream mirrors.";
    // Many near-identical memories in another scope must not hide the one
    // duplicate that lives in the target scope.
    for index in 0..30 {
        let name = format!("other_scope_{index}");
        let scoped = format!("{content} Variant {index}.");
        assert_eq!(
            save_status(
                &repo,
                &name,
                &scoped,
                &["--scope", "project:acme/other", "--force"],
            )["status"],
            "saved"
        );
    }
    assert_eq!(
        save_status(&repo, "global_original", content, &["--scope", "global"])["status"],
        "saved"
    );

    let duplicate = save_status(&repo, "global_copy", content, &["--scope", "global"]);
    assert_eq!(duplicate["status"], "similar_found");
    assert_eq!(duplicate["candidates"][0]["name"], "global_original");

    // A scope that holds no similar memory saves without `--force`.
    let elsewhere = save_status(
        &repo,
        "third_scope_copy",
        content,
        &["--scope", "project:acme/third"],
    );
    assert_eq!(elsewhere["status"], "saved");
}

#[test]
fn save_accepts_text_about_credentials_and_rejects_credentials() {
    let repo = TestRepo::new("save-secret-shapes");
    repo.run(&["init"]);

    for (name, content) in [
        (
            "token_budget",
            "Trigger: sizing a prompt. Action: keep the system prompt near token: approximately 8k. Why: the budget is shared.",
        ),
        (
            "db_password_reference",
            "Trigger: starting the local database. Action: run it with password=${DB_PASSWORD} from the shell. Why: the value stays in the environment.",
        ),
        (
            "secret_location_zh",
            "Trigger: 需要保存憑證時。Action: secret: 一律放 1Password。Why: 記憶庫會同步到 git。",
        ),
        (
            "openai_key_reference",
            "Trigger: calling the API from a script. Action: export API_KEY=$OPENAI_API_KEY first. Why: the script reads the environment.",
        ),
        (
            "absent_access_token",
            "Trigger: reading the config. Action: treat access_token: null as signed out. Why: the client omits the header.",
        ),
        (
            "bearer_flow",
            "Trigger: documenting auth. Action: describe it as Bearer authentication-with-refresh. Why: that is the name the API docs use.",
        ),
        (
            "task_runner",
            "Trigger: running checks. Action: read task-runner-configuration and risk-assessment-checklist first. Why: they list the gates.",
        ),
    ] {
        let output: serde_json::Value = serde_json::from_str(&repo.run(&[
            "save",
            "--name",
            name,
            "--content",
            content,
            "--force",
        ]))
        .expect("save json");
        assert_eq!(output["status"], "saved", "{name}: {output}");
    }

    let password = ["hun", "ter2"].concat();
    let content = format!("Trigger: staging login. Action: use password={password}. Why: shared.");
    let rejected = repo.run_fail(&[
        "--json-errors",
        "save",
        "--name",
        "staging_login",
        "--content",
        &content,
        "--force",
    ]);
    let error: serde_json::Value = serde_json::from_str(rejected.trim()).expect("json error");
    assert_eq!(error["code"], "safety_violation");
    assert_eq!(
        error["details"]["rules"],
        serde_json::json!(["keyword_assignment"])
    );
    assert!(!rejected.contains(&password));

    let redacted: serde_json::Value = serde_json::from_str(&repo.run(&[
        "save",
        "--name",
        "staging_login",
        "--content",
        &content,
        "--force",
        "--redact-secrets",
    ]))
    .expect("save json");
    assert_eq!(redacted["status"], "saved");
    let stored = repo.run(&["query", "staging login", "--format", "json"]);
    assert!(stored.contains("[REDACTED]"));
    assert!(!stored.contains(&password));
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn detected_scope(store: &TestRuntimeStore) -> String {
    let detected: serde_json::Value =
        serde_json::from_str(&store.run(&["context", "--detect"])).expect("context json");
    detected["scope"].as_str().expect("scope").to_string()
}

#[test]
fn auto_scope_is_the_same_for_every_way_to_clone_a_repository() {
    let store = TestRuntimeStore::new("scope-remote-forms");
    store.run(&["init"]);
    let checkout = store.run_dir();
    assert_eq!(detected_scope(&store), "global");

    git(checkout, &["init", "-q"]);
    assert_eq!(detected_scope(&store), "global");
    git(
        checkout,
        &[
            "remote",
            "add",
            "origin",
            "git@git.example.test:team/sub/repo.git",
        ],
    );
    assert_eq!(
        detected_scope(&store),
        "project:git.example.test/team/sub/repo"
    );
    store.run(&[
        "save",
        "--type",
        "project",
        "--name",
        "release_owner",
        "--scope",
        "auto",
        "--content",
        "the release owner rotates every week",
    ]);

    // The same repository cloned over HTTPS, with a token in the URL.
    let token = ["glpat", "0123456789abcdefghij"].join("-");
    git(
        checkout,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("https://oauth2:{token}@git.example.test:8443/team/sub/repo.git"),
        ],
    );
    let detected = store.run(&["context", "--detect"]);
    assert!(!detected.contains(&token), "{detected}");
    assert_eq!(
        detected_scope(&store),
        "project:git.example.test/team/sub/repo"
    );
    let rows: serde_json::Value =
        serde_json::from_str(&store.run(&["query", "release owner", "--scope", "auto"]))
            .expect("query json");
    assert_eq!(rows[0]["name"], "release_owner");
    assert_eq!(rows[0]["scope"], "project:git.example.test/team/sub/repo");
    let primed = store.run(&["--read-only", "prime"]);
    assert!(
        primed.contains("scope: global, project:git.example.test/team/sub/repo ==="),
        "{primed}"
    );
    assert!(primed.contains("- release_owner [project]"), "{primed}");
    assert!(!primed.contains(&token), "{primed}");

    // A repository on another host is another project, even at the same path.
    git(
        checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "https://git.other.test/team/sub/repo.git",
        ],
    );
    assert_eq!(
        detected_scope(&store),
        "project:git.other.test/team/sub/repo"
    );
    let rows: serde_json::Value =
        serde_json::from_str(&store.run(&["query", "release owner", "--scope", "auto"]))
            .expect("query json");
    assert_eq!(rows.as_array().expect("rows").len(), 0);

    // github.com keeps its short form, and a local remote names no project.
    git(
        checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@ssh.github.com:443/Example/app.git",
        ],
    );
    assert_eq!(detected_scope(&store), "project:Example/app");
    git(
        checkout,
        &["remote", "set-url", "origin", "/srv/git/repo.git"],
    );
    assert_eq!(detected_scope(&store), "global");
    let primed = store.run(&["--read-only", "prime"]);
    assert!(primed.contains("| scope: global ==="), "{primed}");
}

#[test]
fn scopes_accept_nested_paths_and_reject_remote_urls() {
    let store = TestRuntimeStore::new("scope-grammar");
    store.run(&["init"]);
    store.run(&[
        "save",
        "--type",
        "project",
        "--name",
        "nested_scope_note",
        "--scope",
        "project:gitlab.example.test/group/sub/repo",
        "--content",
        "nested group repositories keep their whole path",
    ]);
    let rows: serde_json::Value = serde_json::from_str(&store.run(&[
        "query",
        "nested group",
        "--scope",
        "project:gitlab.example.test/group/sub/repo",
    ]))
    .expect("query json");
    assert_eq!(rows[0]["name"], "nested_scope_note");

    for scope in [
        "project:repo",
        "project:git@gitlab.example.test:group/repo",
        "project:https://gitlab.example.test/group/repo",
        "project:group//repo",
    ] {
        let output = store.run_fail(&[
            "--json-errors",
            "save",
            "--type",
            "project",
            "--name",
            "bad_scope_note",
            "--scope",
            scope,
            "--content",
            "this scope is not a repository name",
        ]);
        let error: serde_json::Value = serde_json::from_str(output.trim()).expect("json error");
        assert_eq!(error["code"], "usage", "{scope}");
        assert!(
            error["message"]
                .as_str()
                .expect("message")
                .contains("project:<host>/<path>"),
            "{output}"
        );
    }
}

#[test]
fn a_textless_query_sorts_before_it_limits() {
    let store = TestRuntimeStore::new("textless-query-limit");
    store.run(&["init"]);
    for (name, word) in [
        ("first_saved", "zircon"),
        ("second_saved", "basalt"),
        ("third_saved", "quartz"),
    ] {
        store.run(&[
            "save",
            "--type",
            "reference",
            "--name",
            name,
            "--content",
            &format!("Trigger: {word} work. Action: check {word}. Why: {word} breaks."),
            "--force",
        ]);
    }
    // The middle memory is never first by time, whether or not the saves
    // share a timestamp, so only a sort applied before the limit returns it.
    store.run(&["query", "basalt", "--touch"]);

    let output = store.run(&["query", "--sort", "access-count", "--limit", "1"]);
    let rows: serde_json::Value = serde_json::from_str(&output).expect("query json");
    let names = rows
        .as_array()
        .expect("query rows")
        .iter()
        .map(|row| row["name"].as_str().expect("name"))
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["second_saved"], "query: {output}");
}
