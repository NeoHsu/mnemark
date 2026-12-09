//! Deterministic graph rebuild and source extraction.

mod artifact;
mod memory;
mod support;
mod workflow;

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;

use crate::artifact::ArtifactManifest;
use crate::db::graph_memories;

use super::model::*;
use super::projection_db::{
    attach_for_read, attach_for_write, built_from, create_in_temp, current_sources, record_build,
};
use super::semantic::materialize_semantic_edges;
use super::store::{count_edges_by_origin, count_table};
use super::{DETERMINISTIC, GRAPH_SCHEMA_VERSION};
use artifact::add_artifact_manifest;
use memory::{add_claim_edges, add_memory_metadata};
use support::memory_is_active;
use workflow::{add_workflow_edges, add_workflow_run_edges};

/// Rebuild the projection in `index/graph.db` from the store. `memory.db` is
/// only read.
pub fn rebuild(conn: &Connection, root: &Path) -> Result<GraphRebuildReport> {
    attach_for_write(conn, root)?;
    let manifest = ArtifactManifest::load(root)?;
    in_projection_transaction(conn, |conn| {
        // The first statement takes the projection's write lock, so a second
        // rebuild waits here instead of interleaving with this one.
        conn.execute("DELETE FROM graph_edges", [])?;
        conn.execute("DELETE FROM graph_nodes", [])?;
        let sources = current_sources(conn, root)?;
        let report = build(conn, manifest.as_ref())?;
        record_build(conn, &sources)?;
        Ok(report)
    })
}

/// Where a command that only reads finds the projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionView {
    /// `index/graph.db`, built from the current store.
    Persisted,
    /// A projection built in the connection's TEMP schema, because the one in
    /// `index/graph.db` is stale or missing.
    Derived,
}

/// Make the projection readable on `conn` without writing any file, for a
/// command that only reads it. A projection in `index/graph.db` that was
/// built from the current store is attached as it is. Otherwise the
/// projection is built in the connection's TEMP schema, where graph queries
/// find it first, and is dropped with the connection. A read-only connection
/// can do either.
pub fn prepare_read(conn: &Connection, root: &Path) -> Result<ProjectionView> {
    if attach_for_read(conn, root)? && built_from(conn, &current_sources(conn, root)?)? {
        return Ok(ProjectionView::Persisted);
    }
    let manifest = ArtifactManifest::load(root)?;
    create_in_temp(conn)?;
    in_projection_transaction(conn, |conn| build(conn, manifest.as_ref()))?;
    Ok(ProjectionView::Derived)
}

/// Fill the empty `graph_nodes` and `graph_edges` that `conn` resolves first
/// with the projection of the store.
fn build(conn: &Connection, manifest: Option<&ArtifactManifest>) -> Result<GraphRebuildReport> {
    let memories = graph_memories(conn)?;
    let memory_index = memories
        .iter()
        .map(|memory| (memory.id.clone(), memory.clone()))
        .collect::<HashMap<_, _>>();

    for memory in &memories {
        add_memory_metadata(conn, memory, &memory_index)?;
    }
    for memory in &memories {
        if !memory_is_active(memory) {
            continue;
        }
        add_claim_edges(conn, memory)?;
        if memory.r#type == "workflow" {
            add_workflow_edges(conn, memory)?;
        }
    }
    if let Some(manifest) = manifest {
        add_artifact_manifest(conn, manifest)?;
    }
    add_workflow_run_edges(conn, &memory_index)?;
    let semantic_edges = materialize_semantic_edges(conn)?;

    let nodes = count_table(conn, "graph_nodes")?;
    let edges = count_table(conn, "graph_edges")?;
    let deterministic_edges = count_edges_by_origin(conn, DETERMINISTIC)?;
    Ok(GraphRebuildReport {
        status: "rebuilt".to_string(),
        schema_version: GRAPH_SCHEMA_VERSION,
        nodes,
        edges,
        deterministic_edges,
        semantic_edges,
    })
}

/// Rebuild the projection unless it was built from the current store.
pub fn ensure_fresh(conn: &Connection, root: &Path) -> Result<Option<GraphRebuildReport>> {
    attach_for_write(conn, root)?;
    if built_from(conn, &current_sources(conn, root)?)? {
        return Ok(None);
    }
    rebuild(conn, root).map(Some)
}

/// A deferred transaction: `memory.db` is read under a snapshot while only
/// the projection, persisted or in TEMP, is written.
fn in_projection_transaction<T>(
    conn: &Connection,
    build: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    conn.execute_batch("BEGIN DEFERRED TRANSACTION;")?;
    match build(conn) {
        Ok(value) => match conn.execute_batch("COMMIT;") {
            Ok(()) => Ok(value),
            Err(error) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(error.into())
            }
        },
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(error)
        }
    }
}
