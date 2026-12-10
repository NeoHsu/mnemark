//! Public graph API and module wiring.
//!
//! Durable semantic assertions live in `memory.db`; deterministic nodes and
//! edges are a rebuildable projection in `index/graph.db`, assembled by the
//! modules below.

mod health;
mod ids;
mod materialize;
mod model;
mod projection_db;
mod query;
mod semantic;
mod store;

pub use health::graph_health;
pub use materialize::{ProjectionView, ensure_fresh, prepare_read, rebuild};
pub use model::*;
#[cfg(test)]
pub(crate) use projection_db::attach_in_memory;
pub use projection_db::projection_path;
pub use query::{
    candidates, explain, export_json, query_neighborhood, resolve_query_start_nodes, shortest_path,
};
pub use semantic::{
    ingest_semantic_edges, merge_semantic_edges, review_semantic_edges, semantic_edges_by_id,
    set_semantic_edge_status,
};
pub use store::stats;

pub const GRAPH_SCHEMA_VERSION: i64 = 1;

const DETERMINISTIC: &str = "deterministic";
const SEMANTIC: &str = "semantic";
const EXTRACTED: &str = "EXTRACTED";
const ACTIVE: &str = "active";

pub const SEMANTIC_RELATIONS: &[&str] = &[
    "same_theme",
    "refines",
    "contradicts",
    "depends_on",
    "blocks",
    "risk_for",
    "policy_for",
    "procedure_for",
    "evidence_for",
    "applies_to",
    "mentions_concept",
    "related_to",
];
