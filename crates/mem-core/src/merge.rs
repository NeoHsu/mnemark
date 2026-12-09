//! Merging another store's durable records into this one: memories,
//! ambiguities, semantic edges and their revisions, workflow runs, and the
//! changelog.
//!
//! [`open_merge_source`] validates the other store before anything is
//! written. [`merge_store`] runs inside the caller's transaction; the caller
//! holds the store lock, keeps the graph projection fresh for endpoint
//! resolution, and updates the derived views after the commit.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::db::{
    Memory, all_memories_compatible, open_read_only_database, supported_schema_version,
    validate_store_secrets,
};
use crate::error;
use crate::graph::GraphSemanticMergeReport;

mod ambiguities;
mod events;
mod memory;
mod report;
mod sanitize;
mod semantic;

pub use memory::MemoryMergeState;
pub use report::DurableEventMergeReport;

/// The largest store file a merge reads.
const MAX_MERGE_SOURCE_BYTES: u64 = 4_294_967_296;

/// Another store, opened read-only and checked, ready to merge.
pub struct MergeSource {
    pub path: PathBuf,
    pub conn: Connection,
    /// The other store's identity, which namespaces what it brings.
    pub store_key: String,
    pub memories: Vec<Memory>,
}

/// Open the store file at `path` for a merge. It must be a store of a schema
/// this release reads, pass SQLite's quick check, and hold no secret-like
/// value unless `allow_secret_redaction` lets the merge redact them.
pub fn open_merge_source(path: &Path, allow_secret_redaction: bool) -> Result<MergeSource> {
    if !path.exists() {
        return Err(error::not_found(format!(
            "merge database not found: {}",
            path.display()
        )));
    }
    if fs::metadata(path)?.len() > MAX_MERGE_SOURCE_BYTES {
        return Err(error::usage(format!(
            "merge database exceeds {MAX_MERGE_SOURCE_BYTES} bytes"
        )));
    }
    let conn = open_read_only_database(path)
        .with_context(|| format!("open merge database {} read-only", path.display()))?;
    let schema: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let supported = supported_schema_version();
    if !(1..=supported).contains(&schema) {
        return Err(error::compatibility(format!(
            "merge database schema v{schema} is unsupported; expected v1 through v{supported}"
        )));
    }
    let quick_check: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if quick_check != "ok" {
        return Err(error::integrity(format!(
            "merge database failed SQLite quick_check: {quick_check}"
        )));
    }
    if !allow_secret_redaction {
        validate_store_secrets(&conn)?;
    }
    let store_key = events::incoming_store_key(&conn)?;
    let memories = all_memories_compatible(&conn)?;
    Ok(MergeSource {
        path: path.to_path_buf(),
        conn,
        store_key,
        memories,
    })
}

/// How a merge treats what the other store brings.
#[derive(Debug, Clone, Copy, Default)]
pub struct MergeOptions {
    /// Let a higher-trust incoming version replace a conflicting local one.
    pub prefer_trusted: bool,
    /// Redact secret-like values instead of rejecting the merge.
    pub allow_secret_redaction: bool,
}

/// What a merge brought in.
#[derive(Debug)]
pub struct StoreMerge {
    pub memories: MemoryMergeState,
    pub semantic_edges: GraphSemanticMergeReport,
    pub durable_events: DurableEventMergeReport,
}

/// Merge everything `source` holds into `conn`, inside the caller's
/// transaction. Semantic edge endpoints resolve against the graph projection
/// attached to `conn`; an edge whose endpoint does not resolve waits for
/// review.
pub fn merge_store(
    conn: &Connection,
    source: MergeSource,
    options: MergeOptions,
) -> Result<StoreMerge> {
    let MergeSource {
        path,
        conn: theirs,
        store_key,
        memories: incoming,
    } = source;
    let memories = memory::merge_memories(
        conn,
        &path,
        &store_key,
        incoming,
        options.prefer_trusted,
        options.allow_secret_redaction,
    )?;
    let (ambiguity_id_map, mut durable_events) = ambiguities::merge_ambiguities(
        conn,
        &theirs,
        &store_key,
        &memories.memory_id_map,
        options.allow_secret_redaction,
    )?;
    let semantic_edges = crate::graph::merge_semantic_edges(
        conn,
        &theirs,
        &memories.memory_id_map,
        &ambiguity_id_map,
        &memories.review_memory_ids,
        options.prefer_trusted,
        options.allow_secret_redaction,
    )?;
    events::merge_workflow_runs(
        conn,
        &theirs,
        &store_key,
        &memories.memory_id_map,
        options.allow_secret_redaction,
        &mut durable_events,
    )?;
    events::merge_changelog(
        conn,
        &theirs,
        &store_key,
        &memories.memory_id_map,
        options.allow_secret_redaction,
        &mut durable_events,
    )?;
    semantic::merge_semantic_revisions(
        conn,
        &theirs,
        &store_key,
        &semantic_edges.edge_id_map,
        &memories.memory_id_map,
        options.allow_secret_redaction,
        &mut durable_events,
    )?;
    Ok(StoreMerge {
        memories,
        semantic_edges,
        durable_events,
    })
}
