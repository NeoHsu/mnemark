//! Merges of two stores that descend from one: what each side did since the
//! base decides what the merge does.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use tempfile::TempDir;

use super::{MergeOptions, StoreMerge, merge_store, open_merge_base, open_merge_source};
use crate::db::{
    Memory, insert_memory_record, log_change, log_workflow_run, memory_by_name_in_scope,
    migrate_schema, set_session_actor,
};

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

/// `memory` as a later write left it: other content, one version on.
fn changed(memory: &Memory, content: &str) -> Memory {
    Memory {
        content: Some(content.to_string()),
        updated_at: "2026-06-01T00:00:00Z".to_string(),
        version: memory.version + 1,
        ..memory.clone()
    }
}

/// `memory` as `mem delete` leaves it without `--hard`.
fn retired(memory: &Memory, at: &str) -> Memory {
    Memory {
        valid_until: Some(at.to_string()),
        updated_at: at.to_string(),
        version: memory.version + 1,
        ..memory.clone()
    }
}

/// The store both sides descend from, and each side as it is now.
struct Lineage {
    directory: TempDir,
    ours: Connection,
}

impl Lineage {
    fn new(base: &[Memory], ours: &[Memory], theirs: &[Memory]) -> Self {
        let directory = tempfile::tempdir().expect("lineage directory");
        store(&directory.path().join("base.db"), base);
        store(&directory.path().join("theirs.db"), theirs);
        let ours = store(&directory.path().join("ours.db"), ours);
        crate::graph::attach_in_memory(&ours).expect("attach projection");
        Self { directory, ours }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// Merge `theirs` into `ours` with the base both descend from.
    fn merge(&self) -> StoreMerge {
        let base = open_merge_base(&self.path("base.db")).expect("open base");
        self.merge_with(Some(&base))
    }

    /// Merge `theirs` into `ours` as two stores that share nothing.
    fn merge_without_base(&self) -> StoreMerge {
        self.merge_with(None)
    }

    fn merge_with(&self, base: Option<&super::MergeBase>) -> StoreMerge {
        let source = open_merge_source(&self.path("theirs.db"), false).expect("open theirs");
        merge_store(&self.ours, source, base, MergeOptions::default()).expect("merge")
    }

    fn ours(&self, name: &str) -> Option<Memory> {
        memory_by_name_in_scope(&self.ours, name, "global").expect("read memory")
    }

    fn content(&self, name: &str) -> String {
        self.ours(name)
            .unwrap_or_else(|| panic!("{name} is missing"))
            .content
            .unwrap_or_default()
    }

    fn pending_ambiguities(&self) -> i64 {
        self.ours
            .query_row(
                "SELECT COUNT(*) FROM ambiguities WHERE resolution = 'pending'",
                [],
                |row| row.get(0),
            )
            .expect("count ambiguities")
    }
}

fn store(path: &Path, memories: &[Memory]) -> Connection {
    let conn = Connection::open(path).expect("open store");
    conn.execute_batch(include_str!("../../../../schema/memory-schema.sql"))
        .expect("apply schema");
    migrate_schema(&conn).expect("migrate store");
    for memory in memories {
        insert_memory_record(&conn, memory).expect("insert memory");
    }
    conn
}

#[test]
fn a_change_that_only_the_other_store_made_is_applied() {
    let rule = memory("rule", "Squash before merging.");
    let newer = changed(&rule, "Rebase before merging.");
    let lineage = Lineage::new(
        std::slice::from_ref(&rule),
        &[rule.clone(), memory("local_note", "Written here.")],
        std::slice::from_ref(&newer),
    );

    let merged = lineage.merge().memories;

    assert_eq!(lineage.content("rule"), "Rebase before merging.");
    assert_eq!(lineage.ours("rule").expect("rule").version, newer.version);
    assert_eq!(lineage.content("local_note"), "Written here.");
    assert_eq!(lineage.pending_ambiguities(), 0);
    assert!(merged.three_way);
    assert_eq!(
        (merged.remote_changes_applied, merged.conflicts),
        (1, 0),
        "{merged:?}"
    );
}

#[test]
fn without_a_base_the_same_change_is_a_conflict() {
    let rule = memory("rule", "Squash before merging.");
    let lineage = Lineage::new(
        &[],
        std::slice::from_ref(&rule),
        &[changed(&rule, "Rebase before merging.")],
    );

    let merged = lineage.merge_without_base().memories;

    assert_eq!(lineage.content("rule"), "Squash before merging.");
    assert_eq!(lineage.pending_ambiguities(), 1);
    assert!(!merged.three_way);
    assert_eq!(
        (merged.remote_changes_applied, merged.conflicts),
        (0, 1),
        "{merged:?}"
    );
}

#[test]
fn a_change_that_only_this_store_made_is_kept() {
    let rule = memory("rule", "Squash before merging.");
    let lineage = Lineage::new(
        std::slice::from_ref(&rule),
        &[changed(&rule, "Rebase before merging.")],
        std::slice::from_ref(&rule),
    );

    let merged = lineage.merge().memories;

    assert_eq!(lineage.content("rule"), "Rebase before merging.");
    assert_eq!(lineage.pending_ambiguities(), 0);
    assert_eq!(
        (merged.local_changes_kept, merged.conflicts),
        (1, 0),
        "{merged:?}"
    );
}

#[test]
fn a_change_on_both_sides_stays_a_conflict() {
    let rule = memory("rule", "Squash before merging.");
    let lineage = Lineage::new(
        std::slice::from_ref(&rule),
        &[changed(&rule, "Rebase before merging.")],
        &[changed(&rule, "Merge without squashing.")],
    );

    let merged = lineage.merge().memories;

    assert_eq!(lineage.content("rule"), "Rebase before merging.");
    assert_eq!(lineage.pending_ambiguities(), 1);
    assert_eq!(merged.conflicts, 1, "{merged:?}");

    // The same change on both sides is no conflict.
    let lineage = Lineage::new(
        std::slice::from_ref(&rule),
        &[changed(&rule, "Rebase before merging.")],
        &[changed(&rule, "Rebase before merging.")],
    );
    let merged = lineage.merge().memories;
    assert_eq!((merged.identical, merged.conflicts), (1, 0), "{merged:?}");
}

#[test]
fn a_memory_the_other_store_removed_is_removed_unless_it_changed_here() {
    let stale = memory("stale", "No longer true.");
    let edited = memory("edited", "First wording.");
    let lineage = Lineage::new(
        &[stale.clone(), edited.clone()],
        &[stale, changed(&edited, "Second wording.")],
        &[],
    );

    let merged = lineage.merge().memories;

    assert!(lineage.ours("stale").is_none());
    assert_eq!(lineage.content("edited"), "Second wording.");
    assert_eq!(
        (merged.remote_deletions_applied, merged.local_changes_kept),
        (1, 1),
        "{merged:?}"
    );

    // Without a base nothing tells a removal from a memory never seen.
    let stale = memory("stale", "No longer true.");
    let lineage = Lineage::new(&[], std::slice::from_ref(&stale), &[]);
    lineage.merge_without_base();
    assert!(lineage.ours("stale").is_some());
}

#[test]
fn a_memory_removed_here_comes_back_only_if_the_other_store_changed_it() {
    let stale = memory("stale", "No longer true.");
    let edited = memory("edited", "First wording.");
    let lineage = Lineage::new(
        &[stale.clone(), edited.clone()],
        &[],
        &[stale, changed(&edited, "Second wording.")],
    );

    let merged = lineage.merge().memories;

    assert!(lineage.ours("stale").is_none());
    assert_eq!(lineage.content("edited"), "Second wording.");
    assert_eq!(
        (merged.local_deletions_kept, merged.imported),
        (1, 1),
        "{merged:?}"
    );

    // Without a base the removed memory is imported again.
    let stale = memory("stale", "No longer true.");
    let lineage = Lineage::new(&[], &[], std::slice::from_ref(&stale));
    lineage.merge_without_base();
    assert!(lineage.ours("stale").is_some());
}

#[test]
fn retiring_a_memory_is_a_change_like_any_other() {
    let here = memory("retired_here", "Was true once.");
    let there = memory("retired_there", "Was true once too.");
    let both = memory("retired_twice", "Never true.");
    let lineage = Lineage::new(
        &[here.clone(), there.clone(), both.clone()],
        &[
            retired(&here, "2026-06-01T00:00:00Z"),
            there.clone(),
            retired(&both, "2026-06-01T00:00:00Z"),
        ],
        &[
            here,
            retired(&there, "2026-06-02T00:00:00Z"),
            retired(&both, "2026-06-03T00:00:00Z"),
        ],
    );

    let merged = lineage.merge().memories;

    for name in ["retired_here", "retired_there", "retired_twice"] {
        assert!(
            lineage.ours(name).expect(name).valid_until.is_some(),
            "{name} is active"
        );
    }
    assert_eq!(lineage.pending_ambiguities(), 0);
    assert_eq!(
        (
            merged.local_changes_kept,
            merged.remote_changes_applied,
            merged.identical
        ),
        (1, 1, 1),
        "{merged:?}"
    );
}

#[test]
fn a_change_is_kept_over_a_retirement_on_either_side() {
    let here = memory("changed_here", "First wording.");
    let there = memory("changed_there", "First wording too.");
    let lineage = Lineage::new(
        &[here.clone(), there.clone()],
        &[
            changed(&here, "Second wording."),
            retired(&there, "2026-06-01T00:00:00Z"),
        ],
        &[
            retired(&here, "2026-06-02T00:00:00Z"),
            changed(&there, "Second wording too."),
        ],
    );

    let merged = lineage.merge().memories;

    let here = lineage.ours("changed_here").expect("changed_here");
    assert_eq!(here.content.as_deref(), Some("Second wording."));
    assert!(here.valid_until.is_none());
    let there = lineage.ours("changed_there").expect("changed_there");
    assert_eq!(there.content.as_deref(), Some("Second wording too."));
    assert!(there.valid_until.is_none());
    assert_eq!(lineage.pending_ambiguities(), 0);
    assert_eq!(
        (merged.local_changes_kept, merged.remote_changes_applied),
        (1, 1),
        "{merged:?}"
    );
}

#[test]
fn a_new_memory_takes_the_name_that_a_removed_one_gave_up() {
    let old = memory("deploy_notes", "Deploy on Fridays.");
    // The other store removed the memory and wrote another of the same name.
    let replacement = Memory {
        id: "deploy_notes_rewritten".to_string(),
        ..memory("deploy_notes", "Deploy on Mondays.")
    };
    let lineage = Lineage::new(
        std::slice::from_ref(&old),
        std::slice::from_ref(&old),
        std::slice::from_ref(&replacement),
    );

    let merged = lineage.merge().memories;

    let stored = lineage.ours("deploy_notes").expect("deploy_notes");
    assert_eq!(stored.id, "deploy_notes_rewritten");
    assert_eq!(stored.content.as_deref(), Some("Deploy on Mondays."));
    assert_eq!(lineage.pending_ambiguities(), 0);
    assert_eq!(
        (
            merged.remote_deletions_applied,
            merged.imported,
            merged.conflicts
        ),
        (1, 1, 0),
        "{merged:?}"
    );
}

#[test]
fn an_ambiguity_the_other_store_resolved_is_resolved_here() {
    let rule = memory("rule", "Squash before merging.");
    let lineage = Lineage::new(
        std::slice::from_ref(&rule),
        std::slice::from_ref(&rule),
        std::slice::from_ref(&rule),
    );
    let theirs = Connection::open(lineage.path("theirs.db")).expect("open theirs");
    for (conn, resolution, resolved_at) in [
        (&lineage.ours, "pending", None),
        (
            &theirs,
            r#"{"status":"resolved","kept":"rule"}"#,
            Some("2026-06-02T00:00:00Z"),
        ),
    ] {
        conn.execute(
            "INSERT INTO ambiguities
             (uid, query, memory_ids, context, resolution, created_at, resolved_at)
             VALUES ('shared-ambiguity', 'squash or rebase', '[\"rule\"]', NULL, ?1,
                     '2026-06-01T00:00:00Z', ?2)",
            params![resolution, resolved_at],
        )
        .expect("insert ambiguity");
    }
    drop(theirs);

    let merged = lineage.merge();

    assert_eq!(lineage.pending_ambiguities(), 0);
    assert_eq!(merged.durable_events.ambiguities_resolved, 1);
    let resolved_at: Option<String> = lineage
        .ours
        .query_row(
            "SELECT resolved_at FROM ambiguities WHERE uid = 'shared-ambiguity'",
            [],
            |row| row.get(0),
        )
        .expect("read ambiguity");
    assert_eq!(resolved_at.as_deref(), Some("2026-06-02T00:00:00Z"));
}

/// Three copies of one store that holds a semantic edge awaiting review:
/// the base, and `ours` and `theirs` as byte copies of it.
fn edge_lineage() -> (TempDir, Connection, Connection) {
    use crate::graph::{GRAPH_SCHEMA_VERSION, GraphIngestOptions, ingest_semantic_edges};

    let directory = tempfile::tempdir().expect("lineage directory");
    let base_path = directory.path().join("base.db");
    {
        let base = store(&base_path, &[]);
        crate::graph::attach_in_memory(&base).expect("attach projection");
        ingest_semantic_edges(
            &base,
            serde_json::json!({
                "schema_version": GRAPH_SCHEMA_VERSION,
                "edges": [{
                    "id": "edge_one",
                    "source": "concept:release",
                    "target": "concept:audit",
                    "relation": "related_to",
                    "confidence": "INFERRED",
                    "evidence": "the release notes cite the audit"
                }]
            }),
            GraphIngestOptions {
                pending_inferred: true,
                source: "agent".to_string(),
                user_confirmed: false,
                allow_secret_redaction: false,
            },
        )
        .expect("ingest edge");
    }
    let open = |name: &str| {
        let path = directory.path().join(name);
        std::fs::copy(&base_path, &path).expect("copy store");
        let conn = Connection::open(path).expect("open store");
        crate::graph::attach_in_memory(&conn).expect("attach projection");
        conn
    };
    let (ours, theirs) = (open("ours.db"), open("theirs.db"));
    (directory, ours, theirs)
}

fn edge_statuses(conn: &Connection) -> Vec<(String, String)> {
    let mut statement = conn
        .prepare("SELECT id, status FROM graph_semantic_edges ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("edges")
}

fn pending(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM ambiguities WHERE resolution = 'pending'",
        [],
        |row| row.get(0),
    )
    .expect("count ambiguities")
}

#[test]
fn an_edge_that_only_the_other_store_reviewed_takes_its_status() {
    let (directory, ours, theirs) = edge_lineage();
    assert_eq!(
        edge_statuses(&ours),
        [("edge_one".to_string(), "pending".to_string())]
    );
    assert_eq!(pending(&ours), 1);
    crate::graph::set_semantic_edge_status(&theirs, "edge_one", "active", None, false)
        .expect("review edge");
    drop(theirs);

    let base = open_merge_base(&directory.path().join("base.db")).expect("open base");
    let source = open_merge_source(&directory.path().join("theirs.db"), false).expect("theirs");
    let merged = merge_store(&ours, source, Some(&base), MergeOptions::default()).expect("merge");

    assert_eq!(
        edge_statuses(&ours),
        [("edge_one".to_string(), "active".to_string())],
        "{:?}",
        merged.semantic_edges
    );
    assert_eq!(pending(&ours), 0);
}

#[test]
fn an_edge_that_only_this_store_reviewed_keeps_its_status() {
    let (directory, ours, theirs) = edge_lineage();
    crate::graph::set_semantic_edge_status(&ours, "edge_one", "rejected", None, false)
        .expect("review edge");
    drop(theirs);

    let base = open_merge_base(&directory.path().join("base.db")).expect("open base");
    let source = open_merge_source(&directory.path().join("theirs.db"), false).expect("theirs");
    let merged = merge_store(&ours, source, Some(&base), MergeOptions::default()).expect("merge");

    assert_eq!(
        edge_statuses(&ours),
        [("edge_one".to_string(), "rejected".to_string())],
        "{:?}",
        merged.semantic_edges
    );
    assert_eq!(pending(&ours), 0);
}

/// The actor of each changelog entry and workflow run for `rule` in `conn`.
fn event_actors(conn: &Connection) -> Vec<(String, Option<String>)> {
    conn.prepare(
        "SELECT action, actor FROM changelog WHERE memory_id = 'rule'
         UNION ALL
         SELECT 'run:' || result, actor FROM workflow_runs WHERE memory_id = 'rule'
         ORDER BY 1",
    )
    .expect("prepare")
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
    .expect("query")
    .collect::<rusqlite::Result<Vec<_>>>()
    .expect("event actors")
}

#[test]
fn an_event_keeps_the_actor_that_the_other_store_recorded() {
    let rule = memory("rule", "Squash before merging.");
    let rule = std::slice::from_ref(&rule);
    let lineage = Lineage::new(rule, rule, rule);
    let theirs = Connection::open(lineage.path("theirs.db")).expect("open theirs");
    set_session_actor(&theirs, Some("codex")).expect("name the actor");
    log_change(&theirs, "rule", "update", None, None, "agent").expect("log change");
    log_workflow_run(&theirs, "rule", "success", None, "agent").expect("log run");
    set_session_actor(&theirs, None).expect("clear the actor");
    log_change(&theirs, "rule", "delete", None, None, "agent").expect("log change");
    drop(theirs);
    // This side merges for another agent: what it imports stays theirs.
    set_session_actor(&lineage.ours, Some("claude-code")).expect("name our actor");

    lineage.merge();

    assert_eq!(
        event_actors(&lineage.ours),
        [
            ("delete".to_string(), None),
            ("run:success".to_string(), Some("codex".to_string())),
            ("update".to_string(), Some("codex".to_string())),
        ]
    );
}

#[test]
fn events_of_a_store_from_before_actors_merge_without_one() {
    let rule = memory("rule", "Squash before merging.");
    let rule = std::slice::from_ref(&rule);
    let lineage = Lineage::new(rule, rule, rule);
    let theirs = Connection::open(lineage.path("theirs.db")).expect("open theirs");
    log_change(&theirs, "rule", "update", None, None, "agent").expect("log change");
    log_workflow_run(&theirs, "rule", "failure", None, "agent").expect("log run");
    theirs
        .execute_batch(
            "ALTER TABLE changelog DROP COLUMN actor;
             ALTER TABLE workflow_runs DROP COLUMN actor;
             PRAGMA user_version = 6;",
        )
        .expect("v6 layout");
    drop(theirs);

    lineage.merge();

    assert_eq!(
        event_actors(&lineage.ours),
        [
            ("run:failure".to_string(), None),
            ("update".to_string(), None),
        ]
    );
}

#[test]
fn an_actor_that_is_not_a_plain_name_is_not_imported() {
    let rule = memory("rule", "Squash before merging.");
    let rule = std::slice::from_ref(&rule);
    let lineage = Lineage::new(rule, rule, rule);
    let theirs = Connection::open(lineage.path("theirs.db")).expect("open theirs");
    // A column that someone added without its check holds anything.
    theirs
        .execute_batch(
            "ALTER TABLE changelog DROP COLUMN actor;
             ALTER TABLE changelog ADD COLUMN actor TEXT;
             INSERT INTO changelog (uid, memory_id, action, actor)
             VALUES ('forged', 'rule', 'update', 'codex[31m and more');",
        )
        .expect("forge an actor");
    drop(theirs);

    lineage.merge();

    assert_eq!(event_actors(&lineage.ours), [("update".to_string(), None)]);
}
