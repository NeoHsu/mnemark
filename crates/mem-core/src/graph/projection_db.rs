//! The graph projection database: derived state in `index/graph.db`.
//!
//! The projection is attached to a `memory.db` connection as the schema
//! `projection`. `memory.db` has no table of the same name, so graph queries
//! name `graph_nodes` and `graph_edges` without a schema. The projection
//! records the graph revision and the artifact manifest it was built from,
//! and is fresh only while both still match. A command that only reads
//! builds a stale projection in its connection's TEMP schema instead, which
//! SQLite searches first for a name without a schema, and so writes no
//! file. `git` and bundles, which leave `index/` behind, never carry it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::artifact::manifest_digest;
use crate::db::{GRAPH_REVISION_KEY, attach_read_only_database, revision};
use crate::error;
use crate::util::now;

use super::GRAPH_SCHEMA_VERSION;

/// How long a refresh waits for another process that is rebuilding.
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

const SCHEMA_VERSION_KEY: &str = "schema_version";
const BUILT_FROM_REVISION_KEY: &str = "graph_revision";
const BUILT_FROM_MANIFEST_KEY: &str = "manifest_digest";
const LAST_REBUILT_AT_KEY: &str = "last_rebuilt_at";

/// The projection's tables and indexes, created in `schema`.
fn projection_tables(schema: &str) -> String {
    format!(
        "
    CREATE TABLE IF NOT EXISTS {schema}.projection_meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS {schema}.graph_nodes (
        id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        label TEXT NOT NULL,
        ref_table TEXT,
        ref_id TEXT,
        scope TEXT,
        metadata TEXT NOT NULL DEFAULT '{{}}' CHECK (json_valid(metadata) AND json_type(metadata) = 'object'),
        origin TEXT NOT NULL CHECK (origin IN ('deterministic', 'semantic')),
        created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
        updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );
    CREATE TABLE IF NOT EXISTS {schema}.graph_edges (
        id TEXT PRIMARY KEY,
        source_node_id TEXT NOT NULL,
        target_node_id TEXT NOT NULL,
        relation TEXT NOT NULL,
        confidence TEXT NOT NULL CHECK (confidence IN ('EXTRACTED', 'INFERRED', 'AMBIGUOUS')),
        status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'pending', 'rejected', 'superseded')),
        evidence TEXT,
        source_ref TEXT,
        scope TEXT,
        weight REAL NOT NULL DEFAULT 1.0,
        origin TEXT NOT NULL CHECK (origin IN ('deterministic', 'semantic')),
        metadata TEXT NOT NULL DEFAULT '{{}}' CHECK (json_valid(metadata) AND json_type(metadata) = 'object'),
        created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
        updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
        FOREIGN KEY(source_node_id) REFERENCES graph_nodes(id),
        FOREIGN KEY(target_node_id) REFERENCES graph_nodes(id)
    );
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_nodes_kind ON graph_nodes(kind);
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_nodes_label ON graph_nodes(label);
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_edges_source ON graph_edges(source_node_id);
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_edges_target ON graph_edges(target_node_id);
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_edges_relation ON graph_edges(relation);
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_edges_status ON graph_edges(status);
    CREATE INDEX IF NOT EXISTS {schema}.idx_graph_edges_confidence ON graph_edges(confidence);"
    )
}

/// Where a store keeps its graph projection.
pub fn projection_path(root: &Path) -> PathBuf {
    root.join("index").join("graph.db")
}

/// What a projection is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProjectionSources {
    graph_revision: String,
    manifest_digest: String,
}

pub(super) fn current_sources(conn: &Connection, root: &Path) -> Result<ProjectionSources> {
    Ok(ProjectionSources {
        graph_revision: revision(conn, GRAPH_REVISION_KEY)?,
        manifest_digest: manifest_digest(root)?,
    })
}

/// Attach the projection to `conn`, creating it first when it is missing.
/// The connection must be able to write.
pub(super) fn attach_for_write(conn: &Connection, root: &Path) -> Result<()> {
    if has_temp_tables(conn)? {
        // Graph writes name the tables without a schema, so they would fill
        // the TEMP projection instead.
        anyhow::bail!(
            "the graph projection was built in memory on this connection; \
             write index/graph.db from another connection"
        );
    }
    if !is_attached(conn)? {
        let path = checked_path(root)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        attach(conn, &path)?;
    }
    let complete = has_tables(conn)?;
    conn.execute_batch("PRAGMA projection.journal_mode = WAL;")?;
    conn.execute_batch(&projection_tables("projection"))
        .context("create the graph projection tables")?;
    if !complete {
        // Recreated tables are empty: forget what the old ones were built
        // from, so the next freshness check rebuilds them.
        conn.execute("DELETE FROM projection.projection_meta", [])?;
    }
    Ok(())
}

/// Attach an existing projection to `conn` for reading. Returns false, and
/// leaves `conn` as it was, when the store has no projection yet.
pub(super) fn attach_for_read(conn: &Connection, root: &Path) -> Result<bool> {
    if is_attached(conn)? {
        return has_tables(conn);
    }
    let path = checked_path(root)?;
    if !path.exists() {
        return Ok(false);
    }
    // A store served read-only can still show its last projection.
    attach_read_only_database(conn, &path, "projection")
        .with_context(|| format!("open the graph projection {}", path.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    has_tables(conn)
}

fn attach(conn: &Connection, path: &Path) -> Result<()> {
    conn.execute(
        "ATTACH DATABASE ?1 AS projection",
        params![path.to_string_lossy()],
    )
    .with_context(|| format!("open the graph projection {}", path.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(())
}

/// Attach an empty in-memory projection, for tests that build nodes by hand.
#[cfg(test)]
pub(crate) fn attach_in_memory(conn: &Connection) -> Result<()> {
    conn.execute("ATTACH DATABASE ':memory:' AS projection", [])?;
    conn.execute_batch(&projection_tables("projection"))?;
    Ok(())
}

/// Give `conn` empty projection tables in its TEMP schema, for a command
/// that only reads. A projection attached to `conn` is detached first, so
/// that nothing reads the stale one.
pub(super) fn create_in_temp(conn: &Connection) -> Result<()> {
    if is_attached(conn)? {
        conn.execute_batch("DETACH DATABASE projection;")?;
    }
    conn.execute_batch(&projection_tables("temp"))
        .context("create the graph projection tables in memory")?;
    conn.execute_batch("DELETE FROM temp.graph_edges; DELETE FROM temp.graph_nodes;")?;
    Ok(())
}

/// Whether `conn` has a projection to read: one built in its TEMP schema, or
/// one attached with its tables.
pub(super) fn is_available(conn: &Connection) -> Result<bool> {
    Ok(has_temp_tables(conn)? || (is_attached(conn)? && has_tables(conn)?))
}

fn has_temp_tables(conn: &Connection) -> Result<bool> {
    let tables: i64 = conn.query_row(
        "SELECT COUNT(*) FROM temp.sqlite_master
         WHERE type = 'table' AND name IN ('graph_nodes', 'graph_edges')",
        [],
        |row| row.get(0),
    )?;
    Ok(tables == 2)
}

fn is_attached(conn: &Connection) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name = 'projection')",
        [],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn has_tables(conn: &Connection) -> Result<bool> {
    let tables: i64 = conn.query_row(
        "SELECT COUNT(*) FROM projection.sqlite_master
         WHERE type = 'table' AND name IN ('projection_meta', 'graph_nodes', 'graph_edges')",
        [],
        |row| row.get(0),
    )?;
    Ok(tables == 3)
}

/// The projection path, refused when a symlink would move it out of the store.
fn checked_path(root: &Path) -> Result<PathBuf> {
    let path = projection_path(root);
    for candidate in [path.parent(), Some(path.as_path())].into_iter().flatten() {
        if let Ok(metadata) = fs::symlink_metadata(candidate)
            && metadata.file_type().is_symlink()
        {
            return Err(error::safety_violation(format!(
                "refusing unsafe graph projection path: {}",
                candidate.display()
            )));
        }
    }
    Ok(path)
}

/// Whether the attached projection was built by this version from `sources`.
pub(super) fn built_from(conn: &Connection, sources: &ProjectionSources) -> Result<bool> {
    Ok(
        meta_value(conn, SCHEMA_VERSION_KEY)? == Some(GRAPH_SCHEMA_VERSION.to_string())
            && meta_value(conn, BUILT_FROM_REVISION_KEY)?.as_deref()
                == Some(sources.graph_revision.as_str())
            && meta_value(conn, BUILT_FROM_MANIFEST_KEY)?.as_deref()
                == Some(sources.manifest_digest.as_str()),
    )
}

pub(super) fn record_build(conn: &Connection, sources: &ProjectionSources) -> Result<()> {
    for (key, value) in [
        (SCHEMA_VERSION_KEY, GRAPH_SCHEMA_VERSION.to_string()),
        (BUILT_FROM_REVISION_KEY, sources.graph_revision.clone()),
        (BUILT_FROM_MANIFEST_KEY, sources.manifest_digest.clone()),
        (LAST_REBUILT_AT_KEY, now()),
    ] {
        conn.execute(
            "INSERT INTO projection.projection_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
    }
    Ok(())
}

pub(super) fn last_rebuilt_at(conn: &Connection) -> Result<Option<String>> {
    meta_value(conn, LAST_REBUILT_AT_KEY)
}

fn meta_value(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM projection.projection_meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}
