use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::util::now;

pub(crate) const SCHEMA_VERSION: i64 = 7;

pub fn supported_schema_version() -> i64 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub r#type: String,
    pub name: String,
    pub description: Option<String>,
    pub content: Option<String>,
    pub tags: String,
    pub scope: String,
    pub source: String,
    pub confidence: String,
    pub protected: bool,
    pub created_at: String,
    pub updated_at: String,
    pub expires_at: Option<String>,
    pub valid_until: Option<String>,
    pub superseded_by: Option<String>,
    pub version: i64,
    pub access_count: i64,
    pub last_accessed_at: Option<String>,
    pub origin: String,
    pub origin_ref: Option<String>,
    pub user_confirmed_at: Option<String>,
}

mod actor;
mod ambiguity;
mod changelog;
mod introspection;
mod memory;
mod metadata;
mod migration;
mod read_only;
mod reporting;
mod revision;
mod security;
mod workflow_runs;

// The items mem-cli uses are public; the rest serve only mem-core.
pub(crate) use actor::trusted_actor;
pub use actor::{MAX_ACTOR_LEN, session_actor, set_session_actor, validate_actor};
pub(crate) use ambiguity::resolve_ambiguity_record;
pub use ambiguity::{add_ambiguity_record, ambiguity_by_id, ambiguity_rows};
pub(crate) use changelog::log_change;
pub(crate) use introspection::{column_exists, table_exists};
pub use memory::{
    ACTIVE_MEMORY_SQL, MemoryListFilter, MemoryListOrder, active_memory_count, all_memories,
    all_memories_compatible, all_workflows, curation_candidates, list_memories_filtered,
    memories_by_ids, memory_by_id, memory_by_name_in_scope, memory_count, memory_is_active,
    ranked_prime_memories, resolve_memory_ref_in_scopes, unique_memory_id,
    workflow_by_ref_in_scopes,
};
pub(crate) use memory::{
    active_expired_memories, gc_candidate_memories, graph_memories, insert_memory_record,
    memory_by_name, update_memory_from_merge,
};
pub(crate) use metadata::{ensure_store_id, new_event_uid, store_id};
pub(crate) use migration::migrate_schema;
pub use migration::schema_compatibility_required;
pub(crate) use read_only::attach_read_only_database;
pub use read_only::open_read_only_database;
pub use reporting::{grouped_count, query_json_rows};
pub(crate) use revision::{
    GRAPH_REVISION_KEY, MEMORIES_REVISION_KEY, capture_memory_changes, install_revision_tracking,
    revision, revision_triggers, take_changed_memory_ids,
};
pub use security::{redact_store_secrets, validate_store_schema_objects, validate_store_secrets};
pub use workflow_runs::{log_workflow_run, workflow_run_counts, workflow_run_stats};

pub fn with_transaction<T, F>(conn: &Connection, f: F) -> Result<T>
where
    F: FnOnce(&Connection) -> Result<T>,
{
    conn.execute_batch("BEGIN IMMEDIATE TRANSACTION;")?;
    let result = f(conn);
    match result {
        Ok(value) => match conn.execute_batch("COMMIT;") {
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(err.into())
            }
            _ => Ok(value),
        },
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initialized_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        conn.execute_batch(include_str!("../../../schema/memory-schema.sql"))
            .expect("apply schema");
        migrate_schema(&conn).expect("migrate schema");
        conn
    }

    fn memory(id: &str, name: &str) -> Memory {
        Memory {
            id: id.to_string(),
            r#type: "reference".to_string(),
            name: name.to_string(),
            description: None,
            content: Some("content".to_string()),
            tags: "[]".to_string(),
            scope: "global".to_string(),
            source: "manual".to_string(),
            confidence: "high".to_string(),
            protected: true,
            created_at: "2026-05-27T00:00:00Z".to_string(),
            updated_at: "2026-05-27T00:00:00Z".to_string(),
            expires_at: None,
            valid_until: None,
            superseded_by: None,
            version: 1,
            access_count: 0,
            last_accessed_at: None,
            origin: "direct".to_string(),
            origin_ref: None,
            user_confirmed_at: Some("2026-05-27T00:00:00Z".to_string()),
        }
    }

    #[test]
    fn migrates_v1_database_to_current_schema() {
        let conn = Connection::open_in_memory().expect("open memory db");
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
            VALUES ('legacy', 'reference', 'legacy', 'content', '[]', 'global', 'manual', 'high', 1, '2026-05-27T00:00:00Z', '2026-05-27T00:00:00Z');
            PRAGMA user_version = 1;",
        )
        .expect("create v1 schema");

        migrate_schema(&conn).expect("migrate schema");

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("schema version");
        assert_eq!(version, SCHEMA_VERSION);
        for key in [
            metadata::STORE_ID_KEY,
            MEMORIES_REVISION_KEY,
            GRAPH_REVISION_KEY,
        ] {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM metadata WHERE key = ?1",
                    [key],
                    |row| row.get(0),
                )
                .expect("metadata key count");
            assert_eq!(count, 1, "missing metadata key {key}");
        }
        for table in ["graph_semantic_edges", "graph_semantic_edge_revisions"] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .expect("graph table exists");
            assert_eq!(exists, 1, "missing {table}");
        }
        assert!(memory_by_name(&conn, "legacy").expect("legacy").is_some());
        conn.execute(
            "INSERT INTO memories
            (id, type, name, content, tags, scope, source, confidence, protected)
            VALUES ('workflow_id', 'workflow', 'workflow_name', 'content', '[]', 'global', 'manual', 'high', 1)",
            [],
        )
        .expect("workflow type allowed");
        let missing_uid = conn.execute(
            "INSERT INTO ambiguities (query, memory_ids) VALUES ('query', '[]')",
            [],
        );
        assert!(missing_uid.is_err(), "durable event UID must be required");
    }

    #[test]
    fn migrates_pre_release_v4_graph_table_without_ambiguity_column() {
        let conn = initialized_conn();
        conn.execute_batch(
            "DROP TABLE graph_semantic_edges;
             CREATE TABLE graph_semantic_edges (
                 id TEXT PRIMARY KEY,
                 source_ref TEXT NOT NULL,
                 target_ref TEXT NOT NULL,
                 relation TEXT NOT NULL,
                 confidence TEXT NOT NULL CHECK (confidence IN ('EXTRACTED', 'INFERRED', 'AMBIGUOUS')),
                 status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'rejected', 'superseded')),
                 evidence TEXT NOT NULL,
                 rationale TEXT,
                 source_spans TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(source_spans) AND json_type(source_spans) = 'array'),
                 tags TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags) AND json_type(tags) = 'array'),
                 generated_by TEXT NOT NULL DEFAULT 'agent' CHECK (generated_by IN ('agent', 'manual', 'import')),
                 source TEXT NOT NULL DEFAULT 'agent' CHECK (source IN ('manual', 'agent', 'daily_retro', 'weekly_retro')),
                 created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                 valid_until DATETIME,
                 version INTEGER DEFAULT 1 CHECK (version >= 1)
             );
             PRAGMA user_version = 4;",
        )
        .expect("create pre-release v4 graph shape");

        migrate_schema(&conn).expect("migrate pre-release v4 schema");

        let columns = conn
            .prepare("PRAGMA table_info(graph_semantic_edges)")
            .expect("graph table info")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("graph columns")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect graph columns");
        assert!(columns.iter().any(|column| column == "ambiguity_id"));
        assert!(columns.iter().any(|column| column == "user_confirmed_at"));
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("schema version");
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn migrates_legacy_user_source_to_manual() {
        let conn = Connection::open_in_memory().expect("open memory db");
        conn.execute_batch(
            "CREATE TABLE memories (
                id TEXT PRIMARY KEY,
                type TEXT NOT NULL,
                name TEXT NOT NULL UNIQUE,
                description TEXT,
                content TEXT,
                tags TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags) AND json_type(tags) = 'array'),
                scope TEXT DEFAULT 'global',
                source TEXT NOT NULL,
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
            VALUES ('legacy_user', 'preference', 'legacy_user', 'content', '[]', 'global', 'user', 'medium', 0, '2026-05-27T00:00:00Z', '2026-05-27T00:00:00Z');
            PRAGMA user_version = 1;",
        )
        .expect("create legacy schema");

        migrate_schema(&conn).expect("migrate schema");

        let source: String = conn
            .query_row(
                "SELECT source FROM memories WHERE id = 'legacy_user'",
                [],
                |row| row.get(0),
            )
            .expect("legacy source");
        assert_eq!(source, "manual");
    }

    #[test]
    fn v6_moves_the_projection_out_and_keeps_one_unique_index_per_uid() {
        let conn = Connection::open_in_memory().expect("open memory db");
        conn.execute_batch(include_str!("../../../schema/memory-schema.sql"))
            .expect("apply schema");
        // The v5 layout: projection tables, dirty flags, and a named unique
        // index beside the inline UNIQUE constraint of each event table.
        conn.execute_batch(
            "CREATE TABLE graph_nodes (id TEXT PRIMARY KEY);
             CREATE TABLE graph_edges (id TEXT PRIMARY KEY,
                 source_node_id TEXT REFERENCES graph_nodes(id));
             CREATE INDEX idx_graph_edges_source ON graph_edges(source_node_id);
             INSERT INTO metadata (key, value) VALUES
                 ('store_id', 'store'), ('graph_dirty', 'false'), ('index_dirty', 'false'),
                 ('graph_schema_version', '1'), ('graph_last_rebuilt_at', 'then');
             CREATE UNIQUE INDEX idx_ambiguities_uid ON ambiguities(uid);
             CREATE UNIQUE INDEX idx_changelog_uid ON changelog(uid);
             CREATE UNIQUE INDEX idx_workflow_runs_uid ON workflow_runs(uid);
             CREATE UNIQUE INDEX idx_graph_semantic_revisions_uid
                 ON graph_semantic_edge_revisions(uid);
             PRAGMA user_version = 5;",
        )
        .expect("create v5 layout");
        assert!(schema_compatibility_required(&conn).expect("check v5"));

        migrate_schema(&conn).expect("migrate to v6");

        assert!(!schema_compatibility_required(&conn).expect("check v6"));
        validate_store_schema_objects(&conn).expect("v6 objects are trusted");
        for table in ["graph_nodes", "graph_edges"] {
            assert!(
                !table_exists(&conn, table).expect("table check"),
                "{table} stayed"
            );
        }
        let legacy_keys: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM metadata WHERE key IN
                 ('graph_dirty', 'index_dirty', 'graph_schema_version', 'graph_last_rebuilt_at')",
                [],
                |row| row.get(0),
            )
            .expect("legacy keys");
        assert_eq!(legacy_keys, 0);
        let named_uid_indexes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'idx_%_uid'",
                [],
                |row| row.get(0),
            )
            .expect("uid indexes");
        assert_eq!(named_uid_indexes, 0, "an inline UNIQUE already indexes uid");
        let duplicate = conn.execute_batch(
            "INSERT INTO changelog (uid, memory_id, action) VALUES ('u', 'm', 'save');
             INSERT INTO changelog (uid, memory_id, action) VALUES ('u', 'm', 'save');",
        );
        assert!(duplicate.is_err(), "uid must stay unique");

        migrate_schema(&conn).expect("migrate again");
        assert!(!schema_compatibility_required(&conn).expect("check after repair"));
    }

    #[test]
    fn migrates_v6_events_to_record_their_actor() {
        let conn = initialized_conn();
        log_change(&conn, "m", "save", None, Some("before"), "agent").expect("log before");
        conn.execute_batch(
            "ALTER TABLE changelog DROP COLUMN actor;
             ALTER TABLE workflow_runs DROP COLUMN actor;
             PRAGMA user_version = 6;",
        )
        .expect("create v6 layout");

        migrate_schema(&conn).expect("migrate to v7");

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("schema version");
        assert_eq!(version, SCHEMA_VERSION);
        assert!(!schema_compatibility_required(&conn).expect("check v7"));
        validate_store_schema_objects(&conn).expect("v7 objects are trusted");

        set_session_actor(&conn, Some("codex")).expect("name the actor");
        log_change(&conn, "m", "update", Some("before"), Some("after"), "agent")
            .expect("log after");
        log_workflow_run(&conn, "m", "success", None, "agent").expect("log run");
        let actors = conn
            .prepare("SELECT actor FROM changelog ORDER BY id")
            .expect("prepare")
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .expect("query")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("actors");
        assert_eq!(actors, [None, Some("codex".to_string())]);
        let run_actor: Option<String> = conn
            .query_row("SELECT actor FROM workflow_runs", [], |row| row.get(0))
            .expect("run actor");
        assert_eq!(run_actor.as_deref(), Some("codex"));

        // The migrated column refuses what a new store refuses.
        for conn in [&conn, &initialized_conn()] {
            for (table, columns) in [
                ("changelog", "uid, memory_id, action"),
                ("workflow_runs", "uid, memory_id, result"),
            ] {
                for actor in ["", "Codex", "-codex", "two words"] {
                    let value = if table == "changelog" {
                        "save"
                    } else {
                        "success"
                    };
                    let refused = conn.execute(
                        &format!(
                            "INSERT INTO {table} ({columns}, actor) VALUES ('x', 'm', ?1, ?2)"
                        ),
                        params![value, actor],
                    );
                    assert!(refused.is_err(), "{table} accepted the actor {actor:?}");
                }
            }
        }

        migrate_schema(&conn).expect("migrate again");
        assert!(!schema_compatibility_required(&conn).expect("check after repair"));
    }

    #[test]
    fn unique_memory_id_appends_numeric_suffix() {
        let conn = initialized_conn();
        insert_memory_record(&conn, &memory("release", "release")).expect("insert release");
        insert_memory_record(&conn, &memory("release_2", "release_2")).expect("insert release_2");

        let id = unique_memory_id(&conn, "release").expect("unique id");

        assert_eq!(id, "release_3");
    }

    #[test]
    fn memories_by_ids_fetches_batch_for_caller_ordering() {
        let conn = initialized_conn();
        insert_memory_record(&conn, &memory("first", "first")).expect("insert first");
        insert_memory_record(&conn, &memory("second", "second")).expect("insert second");

        let ids = vec![
            "second".to_string(),
            "missing".to_string(),
            "first".to_string(),
        ];
        let mut by_id = memories_by_ids(&conn, &ids).expect("memories by ids");
        let ordered = ids
            .iter()
            .filter_map(|id| by_id.remove(id).map(|memory| memory.id))
            .collect::<Vec<_>>();

        assert_eq!(ordered, vec!["second", "first"]);
    }

    #[test]
    fn ambiguity_rows_parse_json_string_fields() {
        let conn = initialized_conn();
        add_ambiguity_record(
            &conn,
            "merge:test",
            &["a".to_string(), "b".to_string()],
            Some(r#"{"kind":"merge_conflict"}"#),
        )
        .expect("add ambiguity");

        let rows = ambiguity_rows(&conn, true).expect("ambiguities");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["memory_ids"], json!(["a", "b"]));
        assert_eq!(rows[0]["context"]["kind"], "merge_conflict");
    }

    #[test]
    fn filtered_lists_order_before_they_limit() {
        let conn = initialized_conn();
        for (id, created_at, access_count) in [
            ("old_busy", "2026-01-01T00:00:00Z", 9),
            ("middle", "2026-02-01T00:00:00Z", 1),
            ("newest", "2026-03-01T00:00:00Z", 0),
        ] {
            let mut row = memory(id, id);
            row.created_at = created_at.to_string();
            row.updated_at = created_at.to_string();
            row.access_count = access_count;
            insert_memory_record(&conn, &row).expect("insert memory");
        }
        let ids = |order, limit| {
            let filter = MemoryListFilter {
                order,
                limit,
                ..MemoryListFilter::default()
            };
            list_memories_filtered(&conn, &filter)
                .expect("list memories")
                .into_iter()
                .map(|memory| memory.id)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            ids(MemoryListOrder::Newest, None),
            vec!["newest", "middle", "old_busy"]
        );
        assert_eq!(
            ids(MemoryListOrder::Newest, Some(2)),
            vec!["newest", "middle"]
        );
        assert_eq!(
            ids(MemoryListOrder::MostAccessed, Some(1)),
            vec!["old_busy"]
        );
        assert_eq!(ids(MemoryListOrder::Newest, Some(usize::MAX)).len(), 3);
    }
}
