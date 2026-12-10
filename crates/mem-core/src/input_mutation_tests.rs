//! Mutation tests for the parsers that read outside input: JSON import
//! records, workflow YAML, semantic edge payloads, and merge source databases.
//!
//! These are property tests, not coverage-guided fuzzing. Each case edits a
//! valid input and requires the parser to return, with a value or an error;
//! a panic fails the test and proptest shrinks the input that caused it.
//! Inputs that could exhaust the stack or memory are fixed cases at the end.

use std::fs;

use proptest::prelude::*;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::db::{Memory, add_ambiguity_record, insert_memory_record, migrate_schema};
use crate::graph::{GRAPH_SCHEMA_VERSION, GraphIngestOptions, ingest_semantic_edges};
use crate::memory_domain::ImportWireV1;
use crate::merge::{MergeOptions, merge_store, open_merge_source};
use crate::workflow::validate_content;

/// Text that parsers give meaning to, spliced in beside arbitrary bytes.
const FRAGMENTS: &[&[u8]] = &[
    b"\0",
    b"\xff\xfe",
    b"{",
    b"}",
    b"[",
    b"]",
    b"\"",
    b":",
    b",",
    b"\\",
    b"-1",
    b"1e999",
    b"18446744073709551616",
    b"null",
    b"\n  - ",
    b"&anchor ",
    b"*anchor",
    b"!!binary ",
    b"\\u0000",
    b"\\ud800",
    b"../",
    b"\"manual\"",
    b"\"workflow\"",
];

/// One to five edits of `seed`, each replacing up to 24 bytes at one place
/// with arbitrary bytes or a fragment.
fn mutations_of(seed: Vec<u8>) -> impl Strategy<Value = Vec<u8>> {
    let replacement = prop_oneof![
        proptest::collection::vec(any::<u8>(), 0..16),
        any::<prop::sample::Index>().prop_map(|index| index.get(FRAGMENTS).to_vec()),
    ];
    let edit = (any::<prop::sample::Index>(), 0..24_usize, replacement);
    proptest::collection::vec(edit, 1..6).prop_map(move |edits| {
        let mut bytes = seed.clone();
        for (at, removed, inserted) in edits {
            let start = at.index(bytes.len() + 1);
            let end = (start + removed).min(bytes.len());
            bytes.splice(start..end, inserted);
        }
        bytes
    })
}

/// Up to eight single-byte overwrites, which keep a SQLite file's page
/// layout so the damage reaches past the header check.
fn overwrites_of(seed: Vec<u8>) -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..9).prop_map(
        move |edits| {
            let mut bytes = seed.clone();
            for (at, byte) in edits {
                let at = at.index(bytes.len());
                bytes[at] = byte;
            }
            bytes
        },
    )
}

fn store() -> Connection {
    let conn = Connection::open_in_memory().expect("open store");
    conn.execute_batch(include_str!("../../../schema/memory-schema.sql"))
        .expect("apply schema");
    migrate_schema(&conn).expect("migrate store");
    crate::graph::attach_in_memory(&conn).expect("attach projection");
    conn
}

fn ingest_options() -> GraphIngestOptions {
    GraphIngestOptions {
        pending_inferred: false,
        source: "agent".to_string(),
        user_confirmed: false,
        allow_secret_redaction: false,
    }
}

fn workflow_template() -> &'static str {
    include_str!("../../../templates/workflow-full.yaml")
}

fn import_seed() -> Vec<u8> {
    serde_json::to_vec(&json!([
        {
            "name": "release_notes",
            "type": "reference",
            "content": "Trigger: a release. Action: write notes. Why: audits read them.",
            "tags": ["domain:release"],
            "scope": "global",
            "expires_at": "2027-01-01T00:00:00Z"
        },
        {
            "name": "deploy_flow",
            "type": "workflow",
            "content": workflow_template(),
            "tags": ["workflow:deploy"],
            "scope": "global"
        }
    ]))
    .expect("import seed")
}

fn edge_payload_seed() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version": GRAPH_SCHEMA_VERSION,
        "edges": [{
            "id": "edge_one",
            "source": "concept:release",
            "target": "concept:audit",
            "relation": "related_to",
            "confidence": "EXTRACTED",
            "evidence": "the release notes cite the audit",
            "rationale": null,
            "source_spans": [],
            "tags": ["domain:release"],
            "valid_until": null
        }]
    }))
    .expect("edge payload seed")
}

fn memory(id: &str, content: &str) -> Memory {
    Memory {
        id: id.to_string(),
        r#type: "reference".to_string(),
        name: id.to_string(),
        description: Some("seed".to_string()),
        content: Some(content.to_string()),
        tags: r#"["domain:seed"]"#.to_string(),
        scope: "global".to_string(),
        source: "agent".to_string(),
        confidence: "medium".to_string(),
        protected: false,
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
        user_confirmed_at: None,
    }
}

/// The bytes of a small store with memories, an ambiguity, and a semantic
/// edge, written through SQLite and closed.
fn merge_source_seed() -> Vec<u8> {
    let directory = tempfile::tempdir().expect("seed directory");
    let path = directory.path().join("source.db");
    {
        let conn = Connection::open(&path).expect("open seed store");
        conn.execute_batch(include_str!("../../../schema/memory-schema.sql"))
            .expect("apply schema");
        migrate_schema(&conn).expect("migrate seed store");
        crate::graph::attach_in_memory(&conn).expect("attach projection");
        for (id, content) in [
            ("release_notes", "Trigger: a release. Action: write notes."),
            ("audit_trail", "Trigger: an audit. Action: keep the trail."),
        ] {
            insert_memory_record(&conn, &memory(id, content)).expect("insert memory");
        }
        add_ambiguity_record(
            &conn,
            "release or audit",
            &["release_notes".to_string(), "audit_trail".to_string()],
            Some(r#"{"kind":"seed"}"#),
        )
        .expect("add ambiguity");
        let payload = serde_json::from_slice(&edge_payload_seed()).expect("payload");
        ingest_semantic_edges(&conn, payload, ingest_options()).expect("ingest edge");
    }
    fs::read(path).expect("read seed store")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn import_records_parse_or_fail(input in mutations_of(import_seed())) {
        let Ok(value) = serde_json::from_slice::<Value>(&input) else {
            return Ok(());
        };
        let records = match value {
            Value::Array(records) => records,
            record => vec![record],
        };
        for record in records {
            let Ok(wire) = ImportWireV1::from_value(record) else {
                continue;
            };
            if let Ok(request) =
                wire.into_save_request("agent".to_string(), false, false, "input.json".to_string(), false)
            {
                let _ = request.validate_and_normalize();
            }
        }
    }

    #[test]
    fn workflow_yaml_parses_or_fails(
        input in mutations_of(workflow_template().as_bytes().to_vec())
    ) {
        let _ = validate_content(&String::from_utf8_lossy(&input));
    }

    #[test]
    fn edge_payloads_ingest_or_fail(input in mutations_of(edge_payload_seed())) {
        let conn = store();
        if let Ok(payload) = serde_json::from_slice::<Value>(&input) {
            let _ = ingest_semantic_edges(&conn, payload, ingest_options());
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn damaged_merge_sources_merge_or_fail(input in overwrites_of(merge_source_seed())) {
        let directory = tempfile::tempdir().expect("case directory");
        let path = directory.path().join("damaged.db");
        fs::write(&path, &input).expect("write damaged store");
        if let Ok(source) = open_merge_source(&path, false) {
            let _ = merge_store(&store(), source, None, MergeOptions::default());
        }
    }
}

#[test]
fn deeply_nested_inputs_are_errors() {
    let deep_json = "[".repeat(100_000);
    assert!(serde_json::from_str::<Value>(&deep_json).is_err());
    assert!(validate_content(&deep_json).is_err());
    assert!(validate_content(&"- ".repeat(100_000)).is_err());
    assert!(validate_content(&"{a: ".repeat(100_000)).is_err());
}

#[test]
fn workflow_yaml_with_too_many_flow_openers_is_refused_unparsed() {
    let at_limit = format!("items:\n{}", "  - [a]\n".repeat(1024));
    assert!(crate::workflow::parse_workflow_yaml(&at_limit).is_ok());
    let over_limit = format!("{at_limit}  - [a]\n");
    assert!(crate::workflow::parse_workflow_yaml(&over_limit).is_err());
    // Parsing this nest took three minutes; the count refuses it at once.
    let error = validate_content(&"{a: ".repeat(262_144)).unwrap_err();
    assert!(
        error
            .to_string()
            .starts_with("workflow content may hold at most 1024"),
        "{error}"
    );
}

#[test]
fn workflow_yaml_does_not_expand_alias_bombs() {
    let mut bomb =
        String::from("a: &a [\"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\", \"x\"]\n");
    for (name, previous) in "bcdefghij".chars().zip("abcdefghi".chars()) {
        let items = vec![format!("*{previous}"); 9].join(", ");
        bomb.push_str(&format!("{name}: &{name} [{items}]\n"));
    }
    assert!(validate_content(&bomb).is_err());
}
