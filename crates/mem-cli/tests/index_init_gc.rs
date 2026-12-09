use std::fs;
use std::process::{Command, Stdio};

#[cfg(unix)]
use std::os::unix::fs::symlink;

use rusqlite::{Connection, params};

use crate::support::{TestRepo, TestRuntimeStore, mem_bin, temp_path};

const INDEX_VERSION_MARKER: &str = "index/search/.mnemark-index-version";
// Mirrors `INDEX_SCHEMA_VERSION` in `mem-core`; a tokenizer change bumps both.
const CURRENT_INDEX_VERSION_MARKER: &str = "6\n";

fn canonical_display(path: impl AsRef<std::path::Path>) -> String {
    fs::canonicalize(path)
        .expect("canonical path")
        .display()
        .to_string()
}

fn shown_root(shown: &serde_json::Value) -> String {
    canonical_display(shown["root"].as_str().expect("root string"))
}

/// Make the index stale the way a crash or another writer would: the store
/// moves to a revision the index never saw.
fn mark_index_dirty(repo: &TestRepo) {
    let conn = Connection::open(repo.join("memory.db")).expect("open memory db");
    conn.execute(
        "UPDATE metadata SET value = 'revision-the-index-never-saw' WHERE key = 'memories_revision'",
        params![],
    )
    .expect("move the memories revision");
}

fn corrupt_memories_for_reindex(repo: &TestRepo) {
    let conn = Connection::open(repo.join("memory.db")).expect("open memory db");
    // Dropping the table drops its revision triggers; keep them, so the
    // store still passes its schema checks and the failure is the rebuild.
    let triggers = conn
        .prepare("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'memories'")
        .expect("trigger query")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("triggers")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("trigger sql");
    conn.execute_batch(
        "DROP TABLE memories;
        CREATE TABLE memories (
            id TEXT PRIMARY KEY,
            type TEXT,
            name TEXT,
            description TEXT,
            content TEXT,
            tags TEXT,
            scope TEXT,
            source TEXT,
            confidence TEXT,
            protected TEXT,
            created_at TEXT,
            updated_at TEXT,
            expires_at TEXT,
            valid_until TEXT,
            superseded_by TEXT,
            version TEXT,
            access_count TEXT,
            last_accessed_at TEXT
        );
        INSERT INTO memories
        (id, type, name, content, tags, scope, source, confidence, protected, created_at, updated_at, version, access_count)
        VALUES ('bad_reindex', 'reference', 'bad_reindex', 'bad reindex content', '[]', 'global', 'manual', 'high', 'not-bool', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'not-an-int', '0');",
    )
    .expect("corrupt memories table");
    for sql in triggers {
        conn.execute_batch(&sql).expect("restore revision trigger");
    }
}

#[test]
fn init_uses_user_config_knowledge_home_when_env_is_absent() {
    let install_dir = temp_path("config-install");
    let run_dir = temp_path("config-run");
    let config_root = temp_path("config-root");
    let knowledge_home = temp_path("config-home");
    fs::create_dir_all(&install_dir).expect("install dir");
    fs::create_dir_all(&run_dir).expect("run dir");
    fs::create_dir_all(config_root.join("mnemark")).expect("config dir");
    let installed_mem = install_dir.join("mem");
    fs::copy(mem_bin(), &installed_mem).expect("copy mem binary");
    let knowledge_home_toml = serde_json::to_string(&knowledge_home.display().to_string())
        .expect("serialize knowledge home");
    let config = format!("knowledge_home = {knowledge_home_toml}\n");
    fs::write(config_root.join("mnemark/config.toml"), config).expect("write config");

    let output = Command::new(&installed_mem)
        .current_dir(&run_dir)
        .env("XDG_CONFIG_HOME", &config_root)
        .env_remove("MNEMARK_HOME")
        .arg("init")
        .output()
        .expect("run installed mem init");
    assert!(
        output.status.success(),
        "config init failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(knowledge_home.join("memory.db").exists());
    assert!(knowledge_home.join("index").exists());
    assert!(!run_dir.join("memory.db").exists());

    let shown_output = Command::new(&installed_mem)
        .current_dir(&run_dir)
        .env("XDG_CONFIG_HOME", &config_root)
        .env_remove("MNEMARK_HOME")
        .args(["config", "show"])
        .output()
        .expect("run config show");
    assert!(shown_output.status.success(), "config show failed");
    let shown: serde_json::Value =
        serde_json::from_slice(&shown_output.stdout).expect("config show json");
    assert_eq!(shown["store_source"], "user_config");
    assert_eq!(shown_root(&shown), canonical_display(&knowledge_home));

    fs::remove_dir_all(install_dir).ok();
    fs::remove_dir_all(run_dir).ok();
    fs::remove_dir_all(config_root).ok();
    fs::remove_dir_all(knowledge_home).ok();
}

#[test]
fn cli_home_overrides_current_directory_store() {
    let repo = TestRepo::new("cli-home-repo");
    let cli_home = temp_path("cli-home-store");
    let config_root = temp_path("cli-home-config");
    fs::create_dir_all(&config_root).expect("config root");

    let output = Command::new(mem_bin())
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", &config_root)
        .env_remove("MNEMARK_HOME")
        .args(["--home", cli_home.to_str().expect("cli home path"), "init"])
        .output()
        .expect("run mem init with cli home");
    assert!(
        output.status.success(),
        "cli home init failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(cli_home.join("memory.db").exists());
    assert!(!repo.join("memory.db").exists());

    let shown_output = Command::new(mem_bin())
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", &config_root)
        .env_remove("MNEMARK_HOME")
        .args([
            "--home",
            cli_home.to_str().expect("cli home path"),
            "config",
            "show",
        ])
        .output()
        .expect("run config show with cli home");
    assert!(shown_output.status.success(), "config show failed");
    let shown: serde_json::Value =
        serde_json::from_slice(&shown_output.stdout).expect("config show json");
    assert_eq!(shown["store_source"], "cli");
    assert_eq!(shown_root(&shown), canonical_display(&cli_home));

    fs::remove_dir_all(cli_home).ok();
    fs::remove_dir_all(config_root).ok();
}

#[test]
fn query_help_does_not_advertise_embedding_search() {
    let output = Command::new(mem_bin())
        .args(["query", "--help"])
        .output()
        .expect("run query help");
    assert!(output.status.success(), "query help failed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("--semantic"));

    let rejected = Command::new(mem_bin())
        .args(["query", "--semantic"])
        .output()
        .expect("run removed semantic option");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("unexpected argument '--semantic'"));
}

#[test]
fn context_without_detect_points_to_next_steps() {
    let repo = TestRepo::new("context-help");

    let output = repo.run_fail(&["context"]);

    assert!(output.contains("mem context --detect"));
    assert!(output.contains("mem context --help"));
}

#[test]
fn write_rebuilds_a_missing_index_instead_of_creating_a_partial_one() {
    let repo = TestRepo::new("write-missing-index");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "retained_index_memory",
        "--content",
        "Action: retain this memory across index rebuilds.",
        "--force",
    ]);
    fs::remove_dir_all(repo.join("index")).expect("remove index");
    repo.run(&[
        "save",
        "--name",
        "new_index_memory",
        "--content",
        "Action: trigger a complete index rebuild.",
        "--force",
    ]);

    assert!(
        repo.run(&["query", "retain this memory", "--no-touch"])
            .contains("retained_index_memory")
    );
    assert!(
        repo.run(&["query", "complete index rebuild", "--no-touch"])
            .contains("new_index_memory")
    );
}

#[cfg(unix)]
#[test]
fn init_rejects_symlinked_database_path() {
    let repo = TestRepo::new("init-symlink-db");
    let outside = temp_path("init-symlink-db-outside");
    symlink(&outside, repo.join("memory.db")).expect("create database symlink");

    let error = repo.run_fail(&["init"]);
    assert!(error.contains("refusing unsafe database path"));
    assert!(!outside.exists(), "init followed the database symlink");
}

#[cfg(unix)]
#[test]
fn query_rejects_symlinked_index_path() {
    let repo = TestRepo::new("query-symlink-index");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "symlink_index_probe",
        "--content",
        "Action: never follow a symlinked search index.",
        "--force",
    ]);
    fs::remove_dir_all(repo.join("index")).expect("remove real index");
    let outside = temp_path("query-symlink-index-outside");
    fs::create_dir_all(&outside).expect("outside index directory");
    fs::write(outside.join("sentinel"), "unchanged").expect("outside sentinel");
    symlink(&outside, repo.join("index")).expect("create index symlink");

    let error = repo.run_fail(&["query", "symlink", "--no-touch"]);
    assert!(error.contains("refusing unsafe search index path"));
    assert_eq!(
        fs::read_to_string(outside.join("sentinel")).expect("sentinel"),
        "unchanged"
    );
    fs::remove_dir_all(outside).ok();
}

#[test]
fn config_show_reports_effective_paths_and_defaults() {
    let repo = TestRepo::new("config-show");
    let config_root = temp_path("config-show-root");
    fs::create_dir_all(&config_root).expect("config root");
    fs::write(
        repo.join("config.toml"),
        "[query]\ndefault_scope = \"auto\"\ndefault_limit = 7\ncandidate_limit = 1234\n[workflow]\ndefault_scope = \"project:NeoHsu/mnemark\"\ndefault_limit = 3\n",
    )
    .expect("write store config");

    let output = Command::new(mem_bin())
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", &config_root)
        .env_remove("MNEMARK_HOME")
        .arg("--home")
        .arg(repo.path())
        .args(["config", "show"])
        .output()
        .expect("run config show");
    assert!(
        output.status.success(),
        "config show failed\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let shown: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("config show json");
    assert_eq!(shown_root(&shown), canonical_display(repo.path()));
    assert_eq!(shown["store_source"], "cli");
    assert_eq!(shown["store_config_exists"], true);
    assert_eq!(shown["effective"]["schema"], "embedded");
    assert_eq!(shown["effective"]["query_default_scope"], "auto");
    assert_eq!(shown["effective"]["query_default_limit"], 7);
    assert_eq!(shown["effective"]["query_candidate_limit"], 1234);
    assert_eq!(
        shown["effective"]["workflow_default_scope"],
        "project:NeoHsu/mnemark"
    );
    assert_eq!(shown["effective"]["workflow_default_limit"], 3);

    fs::remove_dir_all(config_root).ok();
}

#[test]
fn history_and_stats_support_human_formats() {
    let repo = TestRepo::new("admin-formats");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "format_target",
        "--type",
        "feedback",
        "--content",
        "format output target",
        "--force",
    ]);
    repo.run(&["query", "format output"]);

    let history_table = repo.run(&["history", "--format", "table"]);
    assert!(history_table.contains("action"));
    assert!(history_table.contains("format_target"));
    assert!(!history_table.trim_start().starts_with('['));

    let history_compact = repo.run(&["history", "--format", "compact"]);
    assert!(history_compact.contains("format_target"));
    assert!(history_compact.contains("source=agent"));

    let stats_table = repo.run(&["stats", "--format", "table"]);
    assert!(stats_table.contains("metric"));
    assert!(stats_table.contains("type:feedback"));

    let stats_compact = repo.run(&["stats", "--format", "compact"]);
    assert!(stats_compact.contains("total_active: 1"));
    assert!(stats_compact.contains("feedback=1"));
}

#[test]
fn init_uses_embedded_schema_when_runtime_root_has_no_schema_file() {
    let store = TestRuntimeStore::new("portable-runtime");

    store.run(&["init"]);

    assert!(store.home().join("memory.db").exists());
    assert!(store.home().join("index").exists());
    assert!(!store.home().join("schema/memory-schema.sql").exists());
    assert!(!store.run_dir().join("memory.db").exists());

    let shown: serde_json::Value =
        serde_json::from_str(&store.run(&["config", "show"])).expect("config json");
    assert_eq!(shown["store_source"], "environment");
    assert_eq!(shown["effective"]["schema"], "embedded");

    let conn = Connection::open(store.home().join("memory.db")).expect("open portable db");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("schema version");
    assert_eq!(version, 6);
}

#[test]
fn query_repairs_stale_index_marker() {
    let repo = TestRepo::new("stale-index");
    repo.run(&["init"]);
    repo.insert_raw_memory("raw_stale", "raw_stale", "stale repair searchable content");
    mark_index_dirty(&repo);

    let query = repo.run(&["query", "searchable", "--repair-index"]);
    assert!(query.contains("raw_stale"));
}

#[test]
fn missing_index_version_marker_triggers_rebuild() {
    let repo = TestRepo::new("missing-index-version");
    repo.run(&["init"]);
    repo.insert_raw_memory(
        "raw_missing_marker",
        "raw_missing_marker",
        "missing marker searchable content",
    );
    fs::remove_file(repo.join(INDEX_VERSION_MARKER)).expect("remove index version marker");

    let query = repo.run(&["query", "missing marker searchable", "--repair-index"]);

    assert!(query.contains("raw_missing_marker"));
    assert_eq!(
        fs::read_to_string(repo.join(INDEX_VERSION_MARKER)).expect("read marker"),
        CURRENT_INDEX_VERSION_MARKER
    );
}

#[test]
fn old_index_version_marker_triggers_rebuild() {
    let repo = TestRepo::new("old-index-version");
    repo.run(&["init"]);
    repo.insert_raw_memory(
        "raw_old_marker",
        "raw_old_marker",
        "old marker searchable content",
    );
    fs::write(repo.join(INDEX_VERSION_MARKER), "1\n").expect("write old marker");

    let query = repo.run(&["query", "old marker searchable", "--repair-index"]);

    assert!(query.contains("raw_old_marker"));
    assert_eq!(
        fs::read_to_string(repo.join(INDEX_VERSION_MARKER)).expect("read marker"),
        CURRENT_INDEX_VERSION_MARKER
    );
}

#[test]
fn invalid_index_version_marker_triggers_rebuild() {
    let repo = TestRepo::new("invalid-index-version");
    repo.run(&["init"]);
    repo.insert_raw_memory(
        "raw_invalid_marker",
        "raw_invalid_marker",
        "invalid marker searchable content",
    );
    fs::write(repo.join(INDEX_VERSION_MARKER), "not-a-version\n").expect("write invalid marker");

    let query = repo.run(&["query", "invalid marker searchable", "--repair-index"]);

    assert!(query.contains("raw_invalid_marker"));
    assert_eq!(
        fs::read_to_string(repo.join(INDEX_VERSION_MARKER)).expect("read marker"),
        CURRENT_INDEX_VERSION_MARKER
    );
}

#[test]
fn matching_index_version_marker_does_not_rebuild() {
    let repo = TestRepo::new("matching-index-version");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "visible_matching_marker",
        "--type",
        "reference",
        "--content",
        "matching marker visible content",
        "--force",
    ]);
    let meta = repo.join("index/search/meta.json");
    let before = fs::read(&meta).expect("index meta before query");

    let query = repo.run(&["query", "matching marker"]);

    assert!(query.contains("visible_matching_marker"));
    assert_eq!(
        fs::read(&meta).expect("index meta after query"),
        before,
        "a current index with a matching marker must not be rebuilt"
    );

    // A row written behind the index's back moves the memories revision, so
    // the index no longer answers as if it were complete.
    repo.insert_raw_memory(
        "raw_matching_marker",
        "raw_matching_marker",
        "matching marker hidden content",
    );
    let stale = repo.run_fail(&["query", "matching marker"]);
    assert!(stale.contains("search index is stale"), "stderr: {stale}");
    let repaired = repo.run(&["query", "matching marker", "--repair-index"]);
    assert!(repaired.contains("raw_matching_marker"));
}

#[test]
fn failed_automatic_index_rebuild_returns_actionable_error() {
    let repo = TestRepo::new("failed-index-rebuild");
    repo.run(&["init"]);
    fs::write(repo.join(INDEX_VERSION_MARKER), "1\n").expect("write old marker");
    corrupt_memories_for_reindex(&repo);

    let output = repo.run_fail(&["query", "bad reindex", "--repair-index"]);

    assert!(output.contains("index schema version mismatch"));
    assert!(output.contains("explicit rebuild failed"));
    assert!(output.contains("mem reindex"));
}

#[test]
fn reindex_clears_stale_marker_and_indexes_raw_rows() {
    let repo = TestRepo::new("reindex-stale");
    repo.run(&["init"]);
    repo.insert_raw_memory(
        "raw_reindex",
        "raw_reindex",
        "manual reindex searchable content",
    );
    mark_index_dirty(&repo);

    let reindexed = repo.run(&["reindex"]);
    assert!(reindexed.contains(r#""status":"reindexed""#));

    let query = repo.run(&["query", "manual reindex"]);
    assert!(query.contains("raw_reindex"));
}

#[test]
fn concurrent_saves_are_serialized_by_lock() {
    let repo = TestRepo::new("concurrent-save");
    repo.run(&["init"]);

    let mut children = Vec::new();
    for index in 0..4 {
        let name = format!("concurrent_{index}");
        let content = format!("concurrent unique payload {index}");
        let child = Command::new(mem_bin())
            .current_dir(repo.path())
            .arg("--home")
            .arg(repo.path())
            .args([
                "save",
                "--name",
                name.as_str(),
                "--content",
                content.as_str(),
                "--force",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn concurrent save");
        children.push((name, child));
    }

    for (name, child) in children {
        let output = child.wait_with_output().expect("wait concurrent save");
        assert!(
            output.status.success(),
            "save {name} failed\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let exported = repo.run(&["export", "--format", "json"]);
    for index in 0..4 {
        assert!(exported.contains(&format!("concurrent_{index}")));
    }
}

#[test]
fn init_sets_schema_version_and_constraints() {
    let repo = TestRepo::new("schema-version");
    repo.run(&["init"]);

    let conn = Connection::open(repo.join("memory.db")).expect("open memory db");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("schema version");
    assert_eq!(version, 6);
    let metadata_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'metadata'",
            [],
            |row| row.get(0),
        )
        .expect("metadata table count");
    assert_eq!(metadata_count, 1);

    let invalid_tags = conn.execute(
        "INSERT INTO memories
        (id, type, name, content, tags, scope, source, confidence, protected)
        VALUES ('bad_tags', 'reference', 'bad_tags', 'content', 'not-json', 'global', 'manual', 'high', 1)",
        [],
    );
    assert!(invalid_tags.is_err());
}

#[test]
fn init_migrates_v1_database_and_allows_workflow_type() {
    let repo = TestRepo::new("schema-migrate-v1");
    let conn = Connection::open(repo.join("memory.db")).expect("open memory db");
    conn.execute_batch(
        "CREATE TABLE memories (
            id TEXT PRIMARY KEY,
            type TEXT NOT NULL CHECK (type IN ('user', 'feedback', 'project', 'reference', 'preference')),
            name TEXT NOT NULL UNIQUE,
            description TEXT,
            content TEXT,
            tags TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags) AND json_type(tags) = 'array'),
            scope TEXT DEFAULT 'global',
            source TEXT NOT NULL CHECK (source IN ('manual', 'agent', 'daily_retro', 'weekly_retro')),
            confidence TEXT DEFAULT 'medium' CHECK (confidence IN ('high', 'medium', 'low')),
            protected BOOLEAN DEFAULT FALSE CHECK (protected IN (0, 1)),
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            expires_at DATETIME,
            valid_until DATETIME,
            superseded_by TEXT,
            version INTEGER DEFAULT 1 CHECK (version >= 1),
            access_count INTEGER DEFAULT 0 CHECK (access_count >= 0),
            last_accessed_at DATETIME
        );
        INSERT INTO memories
        (id, type, name, content, tags, scope, source, confidence, protected, created_at, updated_at)
        VALUES ('legacy_ref', 'reference', 'legacy_ref', 'legacy content', '[]', 'global', 'manual', 'high', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        PRAGMA user_version = 1;",
    )
    .expect("create v1 db");
    drop(conn);

    let dry_run = repo.run(&["migrate", "--dry-run"]);
    assert!(dry_run.contains("\"migration_required\": true"));
    let migrated: serde_json::Value =
        serde_json::from_str(&repo.run(&["migrate"])).expect("migration json");
    assert_eq!(migrated["status"], "migrated");
    let backup = migrated["backup"].as_str().expect("backup path");
    assert!(std::path::Path::new(backup).exists());
    let conn = Connection::open(repo.join("memory.db")).expect("open migrated db");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("schema version");
    assert_eq!(version, 6);
    let legacy_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memories WHERE name = 'legacy_ref'",
            [],
            |row| row.get(0),
        )
        .expect("legacy count");
    assert_eq!(legacy_count, 1);
    drop(conn);

    let saved = repo.run(&[
            "save",
            "--type",
            "workflow",
            "--name",
            "post_migration_workflow",
            "--tags",
            r#"["workflow:migration"]"#,
            "--content",
            "schema_version: 1\ngoal: Verify migration.\ntriggers:\n  - migration check\nsteps:\n  - id: check\n    manual: inspect migrated database\nstop_conditions:\n  - migration fails\n",
        ],
    );
    assert!(saved.contains(r#""status":"saved""#));
}

#[test]
fn migrate_repairs_pre_release_current_schema_compatibility() {
    let repo = TestRepo::new("schema-current-compatibility");
    repo.run(&["init"]);
    let conn = Connection::open(repo.join("memory.db")).expect("open store");
    conn.execute_batch(
        "DROP TRIGGER enforce_ambiguities_uid_insert;
         ALTER TABLE graph_semantic_edges DROP COLUMN user_confirmed_at;",
    )
    .expect("simulate pre-release schema v5");
    drop(conn);

    let before_dry_run = fs::read(repo.join("memory.db")).expect("db before dry-run");
    let dry_run: serde_json::Value =
        serde_json::from_str(&repo.run(&["migrate", "--dry-run"])).expect("dry-run json");
    assert_eq!(dry_run["migration_required"], true);
    assert_eq!(dry_run["compatibility_repair_required"], true);
    assert_eq!(
        fs::read(repo.join("memory.db")).expect("db after dry-run"),
        before_dry_run,
        "compatibility dry-run changed memory.db bytes"
    );

    let migrated: serde_json::Value =
        serde_json::from_str(&repo.run(&["migrate"])).expect("migration json");
    assert_eq!(migrated["status"], "migrated");
    assert!(std::path::Path::new(migrated["backup"].as_str().expect("backup path")).is_file());

    let conn = Connection::open(repo.join("memory.db")).expect("open repaired store");
    let column: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('graph_semantic_edges')
             WHERE name = 'user_confirmed_at'",
            [],
            |row| row.get(0),
        )
        .expect("compatibility column");
    let trigger: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'trigger' AND name = 'enforce_ambiguities_uid_insert'",
            [],
            |row| row.get(0),
        )
        .expect("compatibility trigger");
    assert_eq!(column, 1);
    assert_eq!(trigger, 1);
}

#[test]
fn gc_records_changelog_entries() {
    let repo = TestRepo::new("gc-history");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "old_pref",
        "--source",
        "agent",
        "--content",
        "old content",
        "--force",
    ]);
    repo.run(&[
        "supersede",
        "old_pref",
        "new_pref",
        "--source",
        "agent",
        "--content",
        "new content",
    ]);

    let gc = repo.run(&["gc", "--days=-1"]);
    assert!(gc.contains(r#""deleted":1"#));

    let history = repo.run(&["history", "--action", "gc"]);
    assert!(history.contains("old_pref") || history.contains("old_content"));
}
