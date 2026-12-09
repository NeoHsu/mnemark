//! Store revisions: tokens that change with every write to what a derived
//! view is built from.
//!
//! Triggers in `memory.db` replace a revision with a fresh random token inside
//! the transaction of the write itself, so no write path can skip it. The
//! search index and the graph projection record the revision they were built
//! from. A mismatch means the view is stale, whatever made it so: a command
//! that changed memories, a crash between the SQLite commit and the view
//! update, or a `git pull` that replaced `memory.db`.

use super::*;

use crate::error;

/// Changes with every write to a memory column that a search document holds.
pub const MEMORIES_REVISION_KEY: &str = "memories_revision";
/// Changes with every write to a table the graph projection is built from.
pub const GRAPH_REVISION_KEY: &str = "graph_revision";

/// `memories` columns a derived view reads. The rest, `access_count` and
/// `last_accessed_at`, change on `mem query --touch` and leave both revisions
/// as they are. A test checks that the two lists name every column.
pub(crate) const TRACKED_MEMORY_COLUMNS: &[&str] = &[
    "id",
    "type",
    "name",
    "description",
    "content",
    "tags",
    "scope",
    "source",
    "confidence",
    "protected",
    "created_at",
    "updated_at",
    "expires_at",
    "valid_until",
    "superseded_by",
    "version",
    "origin",
    "origin_ref",
    "user_confirmed_at",
];

/// Tables besides `memories` that the graph projection reads.
const GRAPH_SOURCE_TABLES: &[&str] = &["graph_semantic_edges", "workflow_runs"];

/// Every revision trigger as `(name, CREATE TRIGGER statement)`.
pub(crate) fn revision_triggers() -> Vec<(String, String)> {
    let both = format!("'{MEMORIES_REVISION_KEY}', '{GRAPH_REVISION_KEY}'");
    let graph = format!("'{GRAPH_REVISION_KEY}'");
    let tracked = format!("UPDATE OF {}", TRACKED_MEMORY_COLUMNS.join(", "));
    let mut triggers = vec![
        revision_trigger("memories", "insert", "INSERT", &both),
        revision_trigger("memories", "update", &tracked, &both),
        revision_trigger("memories", "delete", "DELETE", &both),
    ];
    for table in GRAPH_SOURCE_TABLES {
        triggers.push(revision_trigger(table, "insert", "INSERT", &graph));
        triggers.push(revision_trigger(table, "update", "UPDATE", &graph));
        triggers.push(revision_trigger(table, "delete", "DELETE", &graph));
    }
    triggers
}

fn revision_trigger(table: &str, action: &str, event: &str, keys: &str) -> (String, String) {
    let name = format!("revise_on_{table}_{action}");
    let sql = format!(
        "CREATE TRIGGER {name} AFTER {event} ON {table} \
         BEGIN UPDATE metadata SET value = lower(hex(randomblob(16))) WHERE key IN ({keys}); END"
    );
    (name, sql)
}

/// Add the revision keys and triggers a store lacks. Existing ones are kept.
pub(crate) fn install_revision_tracking(conn: &Connection) -> Result<()> {
    for key in [MEMORIES_REVISION_KEY, GRAPH_REVISION_KEY] {
        conn.execute(
            "INSERT INTO metadata (key, value, updated_at)
             VALUES (?1, lower(hex(randomblob(16))), CURRENT_TIMESTAMP)
             ON CONFLICT(key) DO NOTHING",
            params![key],
        )?;
    }
    for (name, sql) in revision_triggers() {
        if !trigger_exists(conn, &name)? {
            conn.execute_batch(&sql)
                .with_context(|| format!("create revision trigger {name}"))?;
        }
    }
    Ok(())
}

/// True when a store lacks a revision key or trigger.
pub(crate) fn revision_tracking_missing(conn: &Connection) -> Result<bool> {
    for key in [MEMORIES_REVISION_KEY, GRAPH_REVISION_KEY] {
        let present: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM metadata WHERE key = ?1 AND value <> '')",
            params![key],
            |row| row.get(0),
        )?;
        if !present {
            return Ok(true);
        }
    }
    for (name, _) in revision_triggers() {
        if !trigger_exists(conn, &name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn trigger_exists(conn: &Connection, name: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = ?1)",
        params![name],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

/// The current value of a revision key.
pub fn revision(conn: &Connection, key: &str) -> Result<String> {
    conn.query_row(
        "SELECT value FROM metadata WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .filter(|value| !value.is_empty())
    .ok_or_else(|| {
        error::compatibility(format!(
            "store metadata has no {key}; run `mem migrate --dry-run`, then `mem migrate`"
        ))
    })
}

/// Collect, on this connection only, the ids of the memories that later
/// statements insert, change, or delete. The table and triggers are TEMP: they
/// live with the connection and never reach `memory.db`.
pub(crate) fn capture_memory_changes(conn: &Connection) -> Result<()> {
    let tracked = TRACKED_MEMORY_COLUMNS.join(", ");
    conn.execute_batch(&format!(
        "CREATE TEMP TABLE IF NOT EXISTS changed_memory_ids (id TEXT PRIMARY KEY) WITHOUT ROWID;
         CREATE TEMP TRIGGER IF NOT EXISTS capture_memory_insert AFTER INSERT ON main.memories
         BEGIN INSERT OR IGNORE INTO changed_memory_ids (id) VALUES (NEW.id); END;
         CREATE TEMP TRIGGER IF NOT EXISTS capture_memory_update
         AFTER UPDATE OF {tracked} ON main.memories
         BEGIN
             INSERT OR IGNORE INTO changed_memory_ids (id) VALUES (OLD.id);
             INSERT OR IGNORE INTO changed_memory_ids (id) VALUES (NEW.id);
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS capture_memory_delete AFTER DELETE ON main.memories
         BEGIN INSERT OR IGNORE INTO changed_memory_ids (id) VALUES (OLD.id); END;"
    ))
    .context("collect changed memory ids")
}

/// Return and forget the memory ids collected since the last call.
pub(crate) fn take_changed_memory_ids(conn: &Connection) -> Result<Vec<String>> {
    let ids = {
        let mut stmt = conn.prepare("SELECT id FROM temp.changed_memory_ids ORDER BY id")?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    conn.execute("DELETE FROM temp.changed_memory_ids", [])?;
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const UNTRACKED_MEMORY_COLUMNS: &[&str] = &["access_count", "last_accessed_at"];

    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(include_str!("../../../../schema/memory-schema.sql"))
            .expect("schema");
        install_revision_tracking(&conn).expect("revision tracking");
        conn
    }

    fn insert(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO memories (id, type, name, content, scope, source)
             VALUES (?1, 'reference', ?1, 'content', 'global', 'agent')",
            params![id],
        )
        .expect("insert memory");
    }

    #[test]
    fn every_memory_column_is_tracked_or_named_as_untracked() {
        let conn = store();
        let columns = conn
            .prepare("SELECT name FROM pragma_table_info('memories')")
            .expect("table info")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("columns")
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .expect("column names");
        let named = TRACKED_MEMORY_COLUMNS
            .iter()
            .chain(UNTRACKED_MEMORY_COLUMNS)
            .map(|column| (*column).to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            columns, named,
            "a new memories column must be added to TRACKED_MEMORY_COLUMNS (or, if no view \
             reads it, to UNTRACKED_MEMORY_COLUMNS here) and the revision triggers migrated"
        );
    }

    #[test]
    fn writes_to_view_sources_change_the_revisions_and_touches_do_not() {
        let conn = store();
        let memories = || revision(&conn, MEMORIES_REVISION_KEY).expect("memories revision");
        let graph = || revision(&conn, GRAPH_REVISION_KEY).expect("graph revision");

        let (m0, g0) = (memories(), graph());
        insert(&conn, "a");
        let (m1, g1) = (memories(), graph());
        assert_ne!(m0, m1, "an insert must change the memories revision");
        assert_ne!(g0, g1, "an insert must change the graph revision");

        conn.execute(
            "UPDATE memories SET access_count = access_count + 1, last_accessed_at = 'now' WHERE id = 'a'",
            [],
        )
        .expect("touch");
        assert_eq!(
            (memories(), graph()),
            (m1.clone(), g1.clone()),
            "a touch is not a change"
        );

        conn.execute("UPDATE memories SET content = 'changed' WHERE id = 'a'", [])
            .expect("update");
        let (m2, g2) = (memories(), graph());
        assert_ne!(m1, m2);
        assert_ne!(g1, g2);

        conn.execute(
            "INSERT INTO workflow_runs (uid, memory_id, result)
             VALUES ('store:workflow-run:1', 'a', 'success')",
            [],
        )
        .expect("record run");
        assert_eq!(
            memories(),
            m2,
            "a workflow run is not part of a search document"
        );
        assert_ne!(
            graph(),
            g2,
            "a workflow run is part of the graph projection"
        );

        conn.execute("DELETE FROM memories WHERE id = 'a'", [])
            .expect("delete");
        assert_ne!(memories(), m2);
    }

    #[test]
    fn captured_ids_cover_every_kind_of_memory_write() {
        let conn = store();
        capture_memory_changes(&conn).expect("capture");
        insert(&conn, "a");
        insert(&conn, "b");
        assert_eq!(
            take_changed_memory_ids(&conn).expect("take"),
            vec!["a".to_string(), "b".to_string()]
        );
        conn.execute("UPDATE memories SET access_count = 3 WHERE id = 'a'", [])
            .expect("touch");
        assert!(take_changed_memory_ids(&conn).expect("take").is_empty());
        conn.execute("UPDATE memories SET id = 'c' WHERE id = 'a'", [])
            .expect("rename id");
        conn.execute("DELETE FROM memories WHERE id = 'b'", [])
            .expect("delete");
        assert_eq!(
            take_changed_memory_ids(&conn).expect("take"),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
    }

    #[test]
    fn tracking_reports_what_is_missing_and_installs_it_once() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(include_str!("../../../../schema/memory-schema.sql"))
            .expect("schema");
        assert!(revision_tracking_missing(&conn).expect("check"));
        install_revision_tracking(&conn).expect("install");
        assert!(!revision_tracking_missing(&conn).expect("check"));
        let first = revision(&conn, MEMORIES_REVISION_KEY).expect("revision");
        install_revision_tracking(&conn).expect("install again");
        assert_eq!(
            revision(&conn, MEMORIES_REVISION_KEY).expect("revision"),
            first,
            "installing again must keep the current revision"
        );
        conn.execute("DROP TRIGGER revise_on_memories_update", [])
            .expect("drop trigger");
        assert!(revision_tracking_missing(&conn).expect("check"));
    }
}
