//! Merging another store's durable records into this one: memories,
//! ambiguities, semantic edges and their revisions, workflow runs, and the
//! changelog.
//!
//! [`open_merge_source`] validates the other store before anything is
//! written. [`merge_store`] runs inside the caller's transaction; the caller
//! holds the store lock, keeps the graph projection fresh for endpoint
//! resolution, and updates the derived views after the commit.
//!
//! Two stores that descend from one store, as two machines that sync through
//! Git do, also have a [`MergeBase`]: the store as it was when they last
//! agreed. With it a merge tells which side changed a memory, so a change or
//! a deletion made on one side alone is applied instead of becoming a
//! conflict or being undone. Without it every difference is a conflict.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::db::{
    Memory, all_memories_compatible, open_read_only_database, supported_schema_version,
    validate_store_secrets,
};
use crate::error;
use crate::graph::{GraphSemanticEdgeRow, GraphSemanticMergeReport, semantic_edges_by_id};

mod ambiguities;
mod events;
mod memory;
mod report;
mod sanitize;
mod semantic;
#[cfg(test)]
mod tests;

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

/// The store that both sides of a merge descend from, as it was when they
/// last agreed: for a Git sync, `memory.db` of the merge base commit.
pub struct MergeBase {
    /// Its memories by id. A memory keeps its id for as long as it exists,
    /// so one id names the same memory in the base and on both sides.
    pub(crate) memories: HashMap<String, Memory>,
    /// Its semantic edges by id.
    pub(crate) semantic_edges: HashMap<String, GraphSemanticEdgeRow>,
}

/// Read the base store at `path`. It must be a store of a schema this
/// release reads and pass SQLite's quick check. Nothing of it is written
/// anywhere, so it is not scanned for secrets.
pub fn open_merge_base(path: &Path) -> Result<MergeBase> {
    let conn = open_read_only_database(path)
        .with_context(|| format!("open merge base {} read-only", path.display()))?;
    let schema: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let supported = supported_schema_version();
    if !(1..=supported).contains(&schema) {
        return Err(error::compatibility(format!(
            "merge base schema v{schema} is unsupported; expected v1 through v{supported}"
        )));
    }
    let quick_check: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if quick_check != "ok" {
        return Err(error::integrity(format!(
            "merge base failed SQLite quick_check: {quick_check}"
        )));
    }
    let memories = all_memories_compatible(&conn)?
        .into_iter()
        .map(|memory| (memory.id.clone(), memory))
        .collect();
    let semantic_edges = semantic_edges_by_id(&conn)?;
    Ok(MergeBase {
        memories,
        semantic_edges,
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
/// transaction. With `base`, the store both sides descend from, a memory
/// that only one side changed or deleted since then takes that side's state,
/// and so does a semantic edge that only one side changed.
/// Semantic edge endpoints resolve against the graph projection attached to
/// `conn`; an edge whose endpoint does not resolve waits for review.
pub fn merge_store(
    conn: &Connection,
    source: MergeSource,
    base: Option<&MergeBase>,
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
        base,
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
        base.map(|base| &base.semantic_edges),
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
