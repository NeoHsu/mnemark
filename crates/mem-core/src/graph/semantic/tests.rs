use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::validation::{
    MAX_EVIDENCE_CHARS, MAX_RATIONALE_CHARS, MAX_SOURCE_SPANS_BYTES, MAX_TAGS,
};
use super::*;
use crate::graph::{GRAPH_SCHEMA_VERSION, GraphIngestOptions};

fn initialized_connection() -> Connection {
    let conn = Connection::open_in_memory().expect("open in-memory database");
    conn.execute_batch(include_str!("../../../../../schema/memory-schema.sql"))
        .expect("apply schema");
    crate::db::migrate_schema(&conn).expect("initialize metadata");
    crate::graph::projection_db::attach_in_memory(&conn).expect("attach projection");
    conn
}

fn options(source: &str, user_confirmed: bool) -> GraphIngestOptions {
    GraphIngestOptions {
        pending_inferred: false,
        source: source.to_string(),
        user_confirmed,
        allow_secret_redaction: false,
    }
}

fn edge(
    id: Option<&str>,
    source: &str,
    target: &str,
    relation: &str,
    confidence: &str,
    evidence: &str,
) -> Value {
    json!({
        "id": id,
        "source": source,
        "target": target,
        "relation": relation,
        "confidence": confidence,
        "evidence": evidence,
        "rationale": null,
        "source_spans": [],
        "tags": [],
        "valid_until": null
    })
}

fn ingest_one(conn: &Connection, input: Value, options: GraphIngestOptions) -> GraphIngestReport {
    ingest_semantic_edges(
        conn,
        json!({"schema_version": GRAPH_SCHEMA_VERSION, "edges": [input]}),
        options,
    )
    .expect("ingest semantic edge")
}

#[test]
fn ingest_rejects_invalid_payloads_edges_and_unredacted_secrets() {
    let conn = initialized_connection();

    let version_error = ingest_semantic_edges(
        &conn,
        json!({"schema_version": GRAPH_SCHEMA_VERSION + 1, "edges": []}),
        options("agent", false),
    )
    .expect_err("unsupported schema version");
    assert!(
        version_error
            .to_string()
            .contains("unsupported semantic edge")
    );

    let too_many = vec![
        edge(
            None,
            "concept:a",
            "concept:b",
            "related_to",
            "EXTRACTED",
            "evidence",
        );
        1_001
    ];
    let size_error = ingest_semantic_edges(
        &conn,
        json!({"schema_version": GRAPH_SCHEMA_VERSION, "edges": too_many}),
        options("agent", false),
    )
    .expect_err("oversized payload");
    assert!(size_error.to_string().contains("cannot exceed 1000 edges"));

    let report = ingest_semantic_edges(
        &conn,
        json!({
            "schema_version": GRAPH_SCHEMA_VERSION,
            "edges": [
                edge(Some("bad_relation"), "concept:a", "concept:b", "owns", "EXTRACTED", "evidence"),
                edge(Some("bad_confidence"), "concept:a", "concept:b", "related_to", "CERTAIN", "evidence"),
                edge(Some("empty_evidence"), "concept:a", "concept:b", "related_to", "EXTRACTED", ""),
                edge(Some("unknown_endpoint"), "memory:missing", "concept:b", "related_to", "EXTRACTED", "evidence")
            ]
        }),
        options("agent", false),
    )
    .expect("reject invalid edges");
    assert_eq!(report.rejected, 4);
    assert!(
        report
            .results
            .iter()
            .all(|result| result.status == "rejected")
    );

    let manual = ingest_one(
        &conn,
        edge(
            Some("manual_without_confirmation"),
            "concept:a",
            "concept:b",
            "related_to",
            "EXTRACTED",
            "evidence",
        ),
        options("manual", false),
    );
    assert_eq!(manual.rejected, 1);
    assert!(
        manual.results[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("explicit user confirmation"))
    );

    let malformed_tags = json!({
        "schema_version": GRAPH_SCHEMA_VERSION,
        "edges": [{
            "id": "malformed_tags",
            "source": "concept:a",
            "target": "concept:b",
            "relation": "related_to",
            "confidence": "EXTRACTED",
            "evidence": "evidence",
            "source_spans": [],
            "tags": ["ok", 1]
        }]
    });
    let report = ingest_semantic_edges(&conn, malformed_tags, options("agent", false))
        .expect("a malformed edge is rejected on its own");
    assert_eq!(report.rejected, 1);
    assert_eq!(
        report.results[0].reason.as_deref(),
        Some("tags must be an array of strings")
    );

    let malformed_spans = json!({
        "schema_version": GRAPH_SCHEMA_VERSION,
        "edges": [{
            "id": "malformed_spans",
            "source": "concept:a",
            "target": "concept:b",
            "relation": "related_to",
            "confidence": "EXTRACTED",
            "evidence": "evidence",
            "source_spans": {"path": "README.md"},
            "tags": []
        }]
    });
    let report = ingest_semantic_edges(&conn, malformed_spans, options("agent", false))
        .expect("a malformed edge is rejected on its own");
    assert_eq!(report.rejected, 1);
    assert_eq!(
        report.results[0].reason.as_deref(),
        Some("source_spans must be an array")
    );

    let secret = ["token", ": ", "abcdefgh", "12345678"].concat();
    let secret_input = edge(
        Some("secret_edge"),
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        &secret,
    );
    assert!(
        ingest_semantic_edges(
            &conn,
            json!({"schema_version": GRAPH_SCHEMA_VERSION, "edges": [secret_input.clone()]}),
            options("agent", false),
        )
        .expect_err("secret must be rejected")
        .to_string()
        .contains("secret-like value")
    );
    let mut redacting = options("agent", false);
    redacting.allow_secret_redaction = true;
    let redacted = ingest_one(&conn, secret_input, redacting);
    assert_eq!(redacted.inserted, 1);
    let evidence: String = conn
        .query_row(
            "SELECT evidence FROM graph_semantic_edges WHERE id = 'secret_edge'",
            [],
            |row| row.get(0),
        )
        .expect("redacted evidence");
    assert_eq!(evidence, "[REDACTED]");
}

#[test]
fn ingest_handles_identity_trust_conflicts_and_pending_reclassification() {
    let conn = initialized_connection();
    let initial = edge(
        Some("edge_one"),
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        "first evidence",
    );
    assert_eq!(
        ingest_one(&conn, initial.clone(), options("agent", false)).inserted,
        1
    );

    let duplicate = edge(
        None,
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        "first evidence",
    );
    assert_eq!(
        ingest_one(&conn, duplicate, options("agent", false)).unchanged,
        1
    );

    let updated = edge(
        Some("edge_one"),
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        "updated evidence",
    );
    assert_eq!(
        ingest_one(&conn, updated.clone(), options("agent", false)).updated,
        1
    );
    assert_eq!(
        ingest_one(&conn, updated.clone(), options("agent", false)).unchanged,
        1
    );
    assert_eq!(
        ingest_one(&conn, updated.clone(), options("daily_retro", false)).rejected,
        1
    );
    assert_eq!(
        ingest_one(&conn, updated.clone(), options("manual", true)).updated,
        1
    );

    let conflict = ingest_one(
        &conn,
        edge(
            Some("edge_conflict"),
            "concept:a",
            "concept:b",
            "related_to",
            "INFERRED",
            "competing evidence",
        ),
        options("manual", true),
    );
    assert_eq!(conflict.inserted, 1);
    assert_eq!(conflict.pending, 1);
    assert_eq!(conflict.results[0].edge_status.as_deref(), Some("pending"));
    assert_eq!(
        conflict.results[0].reason.as_deref(),
        Some("logical_edge_conflict_pending_review")
    );

    let ambiguous = edge(
        Some("edge_ambiguous"),
        "concept:c",
        "concept:d",
        "depends_on",
        "AMBIGUOUS",
        "uncertain evidence",
    );
    assert_eq!(
        ingest_one(&conn, ambiguous, options("manual", true)).pending,
        1
    );
    let reclassified = edge(
        Some("edge_ambiguous"),
        "concept:c",
        "concept:d",
        "depends_on",
        "EXTRACTED",
        "reviewed evidence",
    );
    let reclassified = ingest_one(&conn, reclassified, options("manual", true));
    assert_eq!(reclassified.updated, 1);
    assert_eq!(
        reclassified.results[0].edge_status.as_deref(),
        Some("active")
    );

    let mut inferred_options = options("agent", false);
    inferred_options.pending_inferred = true;
    let inferred = ingest_one(
        &conn,
        edge(
            Some("edge_inferred"),
            "concept:e",
            "concept:f",
            "evidence_for",
            "INFERRED",
            "inferred evidence",
        ),
        inferred_options,
    );
    assert_eq!(inferred.pending, 1);

    let resolved_ambiguities: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ambiguities WHERE resolved_at IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("resolved ambiguities");
    assert!(resolved_ambiguities >= 1);
}

#[allow(clippy::too_many_arguments)]
fn insert_semantic_edge(
    conn: &Connection,
    id: &str,
    source_ref: &str,
    target_ref: &str,
    relation: &str,
    confidence: &str,
    status: &str,
    evidence: &str,
    source: &str,
    user_confirmed_at: Option<&str>,
) {
    let generated_by = if source == "manual" {
        "manual"
    } else {
        "agent"
    };
    conn.execute(
        "INSERT INTO graph_semantic_edges
         (id, source_ref, target_ref, relation, confidence, status, evidence,
          source_spans, tags, generated_by, source, user_confirmed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '[]', '[]', ?8, ?9, ?10)",
        params![
            id,
            source_ref,
            target_ref,
            relation,
            confidence,
            status,
            evidence,
            generated_by,
            source,
            user_confirmed_at,
        ],
    )
    .expect("insert semantic edge");
}

fn merge(
    conn: &Connection,
    incoming: &Connection,
    memory_id_map: &HashMap<String, String>,
    review_memory_ids: &HashSet<String>,
    prefer_trusted: bool,
    allow_secret_redaction: bool,
) -> GraphSemanticMergeReport {
    merge_semantic_edges(
        conn,
        incoming,
        None,
        memory_id_map,
        &HashMap::new(),
        review_memory_ids,
        prefer_trusted,
        allow_secret_redaction,
    )
    .expect("merge semantic edges")
}

#[test]
fn merge_imports_identical_edges_and_applies_trust_precedence() {
    let target = initialized_connection();
    let no_graph_table = Connection::open_in_memory().expect("open bare database");
    assert!(
        !merge(
            &target,
            &no_graph_table,
            &HashMap::new(),
            &HashSet::new(),
            true,
            false,
        )
        .changed()
    );

    let incoming = initialized_connection();
    insert_semantic_edge(
        &incoming,
        "merge_edge",
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        "active",
        "agent evidence",
        "agent",
        None,
    );
    let imported = merge(
        &target,
        &incoming,
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    );
    assert_eq!(imported.imported, 1);
    assert!(imported.changed());

    let identical = merge(
        &target,
        &incoming,
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    );
    assert_eq!(identical.identical, 1);
    assert!(!identical.changed());

    incoming
        .execute(
            "UPDATE graph_semantic_edges
             SET evidence = 'trusted evidence', source = 'manual', generated_by = 'manual',
                 user_confirmed_at = '2026-08-04T00:00:00Z'
             WHERE id = 'merge_edge'",
            [],
        )
        .expect("upgrade incoming edge");
    let trusted = merge(
        &target,
        &incoming,
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    );
    assert_eq!(trusted.trusted_updates, 1);

    incoming
        .execute(
            "UPDATE graph_semantic_edges
             SET evidence = 'lower trust', source = 'daily_retro', generated_by = 'agent',
                 user_confirmed_at = NULL
             WHERE id = 'merge_edge'",
            [],
        )
        .expect("downgrade incoming edge");
    let rejected = merge(
        &target,
        &incoming,
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    );
    assert_eq!(rejected.rejected_lower_trust, 1);
}

#[test]
fn merge_marks_unresolved_conflicting_and_cross_scope_edges_pending() {
    let target = initialized_connection();
    let incoming = initialized_connection();
    insert_semantic_edge(
        &incoming,
        "unattested",
        "concept:u",
        "concept:v",
        "related_to",
        "EXTRACTED",
        "active",
        "manual claim",
        "manual",
        None,
    );
    insert_semantic_edge(
        &incoming,
        "unresolved",
        "memory:missing",
        "concept:v",
        "related_to",
        "EXTRACTED",
        "active",
        "missing endpoint",
        "agent",
        None,
    );
    insert_semantic_edge(
        &target,
        "local_conflict",
        "concept:x",
        "concept:y",
        "depends_on",
        "EXTRACTED",
        "active",
        "local evidence",
        "agent",
        None,
    );
    insert_semantic_edge(
        &incoming,
        "incoming_conflict",
        "concept:x",
        "concept:y",
        "depends_on",
        "INFERRED",
        "active",
        "incoming evidence",
        "agent",
        None,
    );

    target
        .execute_batch(
            "INSERT INTO memories
                 (id, type, name, content, tags, scope, source, confidence, protected,
                  created_at, updated_at)
             VALUES
                 ('local_a', 'reference', 'A', 'A', '[]', 'project:alpha', 'agent', 'medium', 0,
                  '2026-08-04T00:00:00Z', '2026-08-04T00:00:00Z'),
                 ('local_b', 'reference', 'B', 'B', '[]', 'project:beta', 'agent', 'medium', 0,
                  '2026-08-04T00:00:00Z', '2026-08-04T00:00:00Z');
             INSERT INTO graph_nodes
                 (id, kind, label, ref_table, ref_id, scope, metadata, origin)
             VALUES
                 ('memory:local_a', 'memory', 'A', 'memories', 'local_a', 'project:alpha', '{}', 'deterministic'),
                 ('memory:local_b', 'memory', 'B', 'memories', 'local_b', 'project:beta', '{}', 'deterministic');",
        )
        .expect("insert scoped memories and graph nodes");
    insert_semantic_edge(
        &incoming,
        "cross_scope",
        "memory:remote_a",
        "memory:remote_b",
        "depends_on",
        "EXTRACTED",
        "active",
        "cross-project evidence",
        "agent",
        None,
    );
    let memory_id_map = HashMap::from([
        ("remote_a".to_string(), "local_a".to_string()),
        ("remote_b".to_string(), "local_b".to_string()),
    ]);
    let review_memory_ids = HashSet::from(["missing".to_string()]);

    let report = merge(
        &target,
        &incoming,
        &memory_id_map,
        &review_memory_ids,
        false,
        false,
    );

    assert_eq!(report.unattested_manual_downgraded, 1);
    assert_eq!(report.unresolved_endpoints, 1);
    assert_eq!(report.conflicts, 1);
    assert_eq!(report.imported, 4);
    assert_eq!(report.pending, 3);
    let pending: i64 = target
        .query_row(
            "SELECT COUNT(*) FROM graph_semantic_edges WHERE status = 'pending'",
            [],
            |row| row.get(0),
        )
        .expect("pending edges");
    assert_eq!(pending, 3);
}

#[test]
fn merge_rejects_or_redacts_secrets_and_enforces_resource_limits() {
    let target = initialized_connection();
    let incoming = initialized_connection();
    let secret = ["token", ": ", "abcdefgh", "12345678"].concat();
    insert_semantic_edge(
        &incoming,
        "secret_merge",
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        "active",
        &secret,
        "agent",
        None,
    );
    incoming
        .execute(
            "UPDATE graph_semantic_edges SET rationale = ?1, source_spans = ?2, tags = ?3
             WHERE id = 'secret_merge'",
            params![
                secret,
                json!([{"path": secret}]).to_string(),
                json!([secret]).to_string(),
            ],
        )
        .expect("add secret-bearing fields");

    let error = merge_semantic_edges(
        &target,
        &incoming,
        None,
        &HashMap::new(),
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    )
    .expect_err("secret merge must fail closed");
    assert!(error.to_string().contains("secret-like value"));

    let redacted = merge(
        &target,
        &incoming,
        &HashMap::new(),
        &HashSet::new(),
        true,
        true,
    );
    assert_eq!(redacted.imported, 1);
    let fields: (String, String, String, String) = target
        .query_row(
            "SELECT evidence, rationale, source_spans, tags
             FROM graph_semantic_edges WHERE id = 'secret_merge'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("redacted fields");
    for field in [&fields.0, &fields.1, &fields.2, &fields.3] {
        assert!(field.contains("[REDACTED]"));
        assert!(!field.contains("abcdefgh"));
    }

    let oversized_target = initialized_connection();
    let oversized_incoming = initialized_connection();
    insert_semantic_edge(
        &oversized_incoming,
        "oversized",
        "concept:a",
        "concept:b",
        "related_to",
        "EXTRACTED",
        "active",
        &"x".repeat(20_001),
        "agent",
        None,
    );
    let report = merge(
        &oversized_target,
        &oversized_incoming,
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    );
    assert_eq!(report.imported, 0);
    assert_eq!(report.rejected_invalid, 1);
    assert_eq!(report.rejected_invalid_edges[0].id, "oversized");
    assert_eq!(
        report.rejected_invalid_edges[0].reason,
        "evidence exceeds 20000 characters"
    );
    let stored: i64 = oversized_target
        .query_row("SELECT COUNT(*) FROM graph_semantic_edges", [], |row| {
            row.get(0)
        })
        .expect("count edges");
    assert_eq!(stored, 0);
}

/// What ingest and merge must both do with an edge.
#[derive(Debug)]
enum Expected {
    Accepted,
    /// Only this edge is left out, for a reason that contains the text.
    Rejected(&'static str),
    /// The whole operation stops with an error that contains the text.
    Stopped(&'static str),
}

/// A store whose semantic edge table has no constraints, the way an older or
/// damaged store can hold values that ingest would never write.
fn unconstrained_incoming_store() -> Connection {
    let conn = Connection::open_in_memory().expect("open incoming database");
    conn.execute_batch(
        "CREATE TABLE graph_semantic_edges (
             id TEXT, source_ref TEXT, target_ref TEXT, relation TEXT, confidence TEXT,
             status TEXT, evidence TEXT, rationale TEXT, source_spans TEXT, tags TEXT,
             generated_by TEXT, source TEXT, user_confirmed_at TEXT, created_at TEXT,
             updated_at TEXT, valid_until TEXT, ambiguity_id INTEGER, version INTEGER
         );",
    )
    .expect("create incoming edge table");
    conn
}

fn merge_outcome(input: &Value) -> std::result::Result<GraphSemanticMergeReport, String> {
    let incoming = unconstrained_incoming_store();
    let text = |field: &str| input[field].as_str().map(str::to_string);
    incoming
        .execute(
            "INSERT INTO graph_semantic_edges
             (id, source_ref, target_ref, relation, confidence, status, evidence, rationale,
              source_spans, tags, generated_by, source, created_at, updated_at, valid_until,
              version)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?8, ?9, 'agent', 'agent',
                     '2026-08-04T00:00:00Z', '2026-08-04T00:00:00Z', ?10, 1)",
            params![
                text("id"),
                text("source"),
                text("target"),
                text("relation"),
                text("confidence"),
                text("evidence"),
                text("rationale"),
                input["source_spans"].to_string(),
                input["tags"].to_string(),
                text("valid_until"),
            ],
        )
        .expect("insert incoming edge");
    merge_semantic_edges(
        &initialized_connection(),
        &incoming,
        None,
        &HashMap::new(),
        &HashMap::new(),
        &HashSet::new(),
        true,
        false,
    )
    .map_err(|error| error.to_string())
}

#[test]
fn ingest_and_merge_accept_and_reject_the_same_edges() {
    let base = || {
        json!({
            "id": "shared_case",
            "source": "concept:alpha",
            "target": "concept:beta",
            "relation": "related_to",
            "confidence": "EXTRACTED",
            "evidence": "Both notes describe the release checklist.",
            "rationale": null,
            "source_spans": [],
            "tags": [],
            "valid_until": null
        })
    };
    let with = |field: &str, value: Value| {
        let mut edge = base();
        edge[field] = value;
        edge
    };
    let secret = ["token", ": ", "abcdefgh", "12345678"].concat();
    let assignment = ["password", "=", "Zx81kQm2", "Lp"].concat();
    let cases = [
        ("valid edge", base(), Expected::Accepted),
        (
            "evidence at its limit",
            with("evidence", json!("e".repeat(MAX_EVIDENCE_CHARS))),
            Expected::Accepted,
        ),
        (
            "tags at their limit",
            with("tags", json!(vec!["tag"; MAX_TAGS])),
            Expected::Accepted,
        ),
        (
            "an expiry",
            with("valid_until", json!("2030-01-01T00:00:00Z")),
            Expected::Accepted,
        ),
        (
            "relation outside the allowlist",
            with("relation", json!("owns")),
            Expected::Rejected("relation is not allowlisted: owns"),
        ),
        (
            "unknown confidence",
            with("confidence", json!("CERTAIN")),
            Expected::Rejected("invalid confidence: CERTAIN"),
        ),
        (
            "blank evidence",
            with("evidence", json!("   ")),
            Expected::Rejected("evidence is required"),
        ),
        (
            "evidence over its limit",
            with("evidence", json!("e".repeat(MAX_EVIDENCE_CHARS + 1))),
            Expected::Rejected("evidence exceeds 20000 characters"),
        ),
        (
            "rationale over its limit",
            with("rationale", json!("r".repeat(MAX_RATIONALE_CHARS + 1))),
            Expected::Rejected("rationale exceeds 10000 characters"),
        ),
        (
            "source spans that are not an array",
            with("source_spans", json!({"path": "README.md"})),
            Expected::Rejected("source_spans must be an array"),
        ),
        (
            "source spans over their limit",
            with(
                "source_spans",
                json!([{"path": "s".repeat(MAX_SOURCE_SPANS_BYTES)}]),
            ),
            Expected::Rejected("source_spans exceeds 100000 bytes"),
        ),
        (
            "tags over their limit",
            with("tags", json!(vec!["tag"; MAX_TAGS + 1])),
            Expected::Rejected("tags cannot exceed 100 entries"),
        ),
        (
            "a tag that is not a string",
            with("tags", json!(["ok", 1])),
            Expected::Rejected("tags must be an array of strings"),
        ),
        (
            "tags that are not an array",
            with("tags", json!("release")),
            Expected::Rejected("tags must be an array"),
        ),
        (
            "an expiry that is not a timestamp",
            with("valid_until", json!("next week")),
            Expected::Rejected("invalid valid_until"),
        ),
        (
            "an id with whitespace",
            with("id", json!("two words")),
            Expected::Rejected("whitespace"),
        ),
        (
            "a concept label that is not snake_case",
            with("source", json!("concept:Release Notes")),
            Expected::Rejected("unsafe concept endpoint"),
        ),
        (
            "a blank endpoint",
            with("target", json!(" ")),
            Expected::Rejected("target endpoint is required"),
        ),
        (
            "a secret in the evidence",
            with("evidence", json!(format!("rotate with {secret}"))),
            Expected::Stopped("secret-like value detected in semantic edge evidence"),
        ),
        (
            "a secret in the tags",
            with("tags", json!([secret])),
            Expected::Stopped("secret-like value detected in semantic edge tags"),
        ),
        (
            "a secret in the source spans",
            with("source_spans", json!([{"note": assignment}])),
            Expected::Stopped("secret-like value detected in semantic edge source_spans"),
        ),
        (
            "a secret in the relation",
            with("relation", json!(assignment)),
            Expected::Stopped("secret-like value detected in semantic edge relation"),
        ),
    ];

    for (name, input, expected) in cases {
        let ingested = ingest_semantic_edges(
            &initialized_connection(),
            json!({"schema_version": GRAPH_SCHEMA_VERSION, "edges": [input.clone()]}),
            options("agent", false),
        )
        .map_err(|error| error.to_string());
        let merged = merge_outcome(&input);
        match expected {
            Expected::Accepted => {
                let ingested = ingested.unwrap_or_else(|error| panic!("{name}: ingest {error}"));
                let merged = merged.unwrap_or_else(|error| panic!("{name}: merge {error}"));
                assert_eq!(ingested.inserted, 1, "{name}: {ingested:?}");
                assert_eq!(merged.imported, 1, "{name}: {merged:?}");
            }
            Expected::Rejected(reason) => {
                let ingested = ingested.unwrap_or_else(|error| panic!("{name}: ingest {error}"));
                let merged = merged.unwrap_or_else(|error| panic!("{name}: merge {error}"));
                assert_eq!(ingested.rejected, 1, "{name}: {ingested:?}");
                let ingest_reason = ingested.results[0].reason.as_deref().unwrap_or_default();
                assert!(ingest_reason.contains(reason), "{name}: {ingest_reason}");
                assert_eq!(merged.rejected_invalid, 1, "{name}: {merged:?}");
                assert_eq!(merged.imported, 0, "{name}: {merged:?}");
                let merge_reason = &merged.rejected_invalid_edges[0].reason;
                assert_eq!(merge_reason, ingest_reason, "{name}");
            }
            Expected::Stopped(message) => {
                let ingest_error = ingested.expect_err(name);
                let merge_error = merged.expect_err(name);
                assert!(ingest_error.contains(message), "{name}: {ingest_error}");
                assert!(merge_error.contains(message), "{name}: {merge_error}");
                assert!(!ingest_error.contains("abcdefgh12345678"), "{name}");
                assert!(!merge_error.contains("Zx81kQm2Lp"), "{name}");
            }
        }
    }
}

#[test]
fn review_and_trust_rules_are_shared() {
    // Uncertain edges wait for review unless a review already accepted them;
    // an edge between two projects waits unless a person vouched for it.
    assert!(requires_review("AMBIGUOUS", "agent", false, false));
    assert!(!requires_review("AMBIGUOUS", "agent", false, true));
    assert!(!requires_review("INFERRED", "agent", false, false));
    assert!(requires_review("EXTRACTED", "agent", true, true));
    assert!(requires_review("EXTRACTED", "daily_retro", true, false));
    assert!(!requires_review("EXTRACTED", "manual", true, false));
    assert!(requires_review("AMBIGUOUS", "manual", true, false));

    assert!(unattested_manual("manual", false));
    assert!(!unattested_manual("manual", true));
    assert!(!unattested_manual("agent", false));

    assert!(lower_trust("agent", "manual"));
    assert!(lower_trust("daily_retro", "agent"));
    assert!(!lower_trust("agent", "agent"));
    assert!(!lower_trust("manual", "weekly_retro"));
}

#[test]
fn a_redacted_secret_never_reaches_the_review_record() {
    let conn = initialized_connection();
    let secret = ["token", ": ", "abcdefgh", "12345678"].concat();
    let mut redacting = options("agent", false);
    redacting.allow_secret_redaction = true;
    let report = ingest_one(
        &conn,
        edge(
            None,
            "concept:alpha",
            "concept:beta",
            "related_to",
            "AMBIGUOUS",
            &format!("rotate with {secret}"),
        ),
        redacting,
    );
    assert_eq!(report.inserted, 1);
    assert_eq!(report.pending, 1);

    let stored: (String, String) = conn
        .query_row(
            "SELECT edge.evidence, ambiguity.context
             FROM graph_semantic_edges AS edge
             JOIN ambiguities AS ambiguity ON ambiguity.id = edge.ambiguity_id",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("pending edge and its review record");
    assert_eq!(stored.0, "rotate with [REDACTED]");
    let context: Value = serde_json::from_str(&stored.1).expect("review context");
    assert_eq!(context["evidence"], "rotate with [REDACTED]");
    assert!(!stored.1.contains("abcdefgh12345678"));
}
