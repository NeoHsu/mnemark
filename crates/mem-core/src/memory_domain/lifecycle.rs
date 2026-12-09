//! Persistence of the memory writes other than save: update, supersede,
//! delete, access records, garbage collection, audit repairs, and ambiguity
//! resolution.
//!
//! Each function runs inside the caller's transaction and writes the memory
//! rows together with their changelog entries. The caller owns the store
//! lock, the transaction, version and trust checks, the search index update,
//! and output.

use anyhow::Result;
use rusqlite::{Connection, params, params_from_iter};
use serde_json::json;

use crate::db::{Memory, active_expired_memories, gc_candidate_memories, log_change, memory_by_id};
use crate::util::confidence_for_source;

/// The values `mem update` writes. Every field holds the final value: the
/// caller merges what the user asked for into the memory as it was.
#[derive(Debug, Clone, Copy)]
pub struct MemoryUpdate<'a> {
    pub memory_type: &'a str,
    pub description: Option<&'a str>,
    pub content: Option<&'a str>,
    pub tags: &'a str,
    pub scope: &'a str,
    pub source: &'a str,
    pub confidence: &'a str,
    pub expires_at: Option<&'a str>,
}

/// Write `update` over `old` and record the change. A manual source marks the
/// memory protected and confirmed by the user now.
pub fn persist_update(
    conn: &Connection,
    old: &Memory,
    update: &MemoryUpdate<'_>,
    now: &str,
) -> Result<()> {
    let manual = update.source == "manual";
    conn.execute(
        "UPDATE memories
         SET type = ?1, description = ?2, content = ?3, tags = ?4, scope = ?5,
             source = ?6, confidence = ?7, protected = ?8, expires_at = ?9,
             origin = 'direct', origin_ref = NULL,
             user_confirmed_at = COALESCE(?10, user_confirmed_at),
             updated_at = ?11, version = version + 1
         WHERE id = ?12",
        params![
            update.memory_type,
            update.description,
            update.content,
            update.tags,
            update.scope,
            update.source,
            update.confidence,
            manual,
            update.expires_at,
            manual.then_some(now),
            now,
            old.id
        ],
    )?;
    log_change(
        conn,
        &old.id,
        "update",
        old.content.as_deref(),
        update.content,
        update.source,
    )
}

/// The memory that `mem supersede` writes in place of an old one. It keeps the
/// old memory's type and tags.
#[derive(Debug, Clone, Copy)]
pub struct Successor<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub content: &'a str,
    pub scope: &'a str,
    pub source: &'a str,
}

/// Insert `successor`, retire `old` in its favor, and record the change.
pub fn persist_supersede(
    conn: &Connection,
    old: &Memory,
    successor: &Successor<'_>,
    now: &str,
) -> Result<()> {
    let manual = successor.source == "manual";
    conn.execute(
        "INSERT INTO memories
        (id, type, name, description, content, tags, scope, source, confidence, protected,
         created_at, updated_at, origin, user_confirmed_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, 'direct', ?12)",
        params![
            successor.id,
            old.r#type,
            successor.name,
            successor.description,
            successor.content,
            old.tags,
            successor.scope,
            successor.source,
            confidence_for_source(successor.source),
            manual,
            now,
            manual.then_some(now)
        ],
    )?;
    conn.execute(
        "UPDATE memories
         SET valid_until = ?1, superseded_by = ?2, updated_at = ?1,
             version = version + 1
         WHERE id = ?3",
        params![now, successor.id, old.id],
    )?;
    log_change(
        conn,
        &old.id,
        "supersede",
        old.content.as_deref(),
        Some(successor.content),
        successor.source,
    )
}

/// Retire `memory`: it stays in the store as history but is no longer active.
/// `source` names who retired it in the changelog.
pub fn soft_delete_memory(
    conn: &Connection,
    memory: &Memory,
    source: &str,
    now: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE memories
         SET valid_until = ?1, updated_at = ?1, version = version + 1
         WHERE id = ?2",
        params![now, memory.id],
    )?;
    log_change(
        conn,
        &memory.id,
        "delete",
        memory.content.as_deref(),
        None,
        source,
    )
}

/// Remove `memory` from the store, keeping only its changelog entry.
pub fn hard_delete_memory(conn: &Connection, memory: &Memory, source: &str) -> Result<()> {
    conn.execute("DELETE FROM memories WHERE id = ?1", params![memory.id])?;
    log_change(
        conn,
        &memory.id,
        "delete",
        memory.content.as_deref(),
        None,
        source,
    )
}

/// Count one access of each memory in `ids` at `now`. Access telemetry is not
/// what a derived view reads, so it changes no revision.
pub fn record_access(conn: &Connection, ids: &[&str], now: &str) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = (2..ids.len() + 2)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut values = Vec::with_capacity(ids.len() + 1);
    values.push(now);
    values.extend_from_slice(ids);
    conn.execute(
        &format!(
            "UPDATE memories SET access_count = access_count + 1, last_accessed_at = ?1
             WHERE id IN ({placeholders})"
        ),
        params_from_iter(values),
    )?;
    Ok(())
}

/// Delete the memories retired before `cutoff`, recording each, and return
/// how many were deleted.
pub fn collect_retired_memories(conn: &Connection, cutoff: &str) -> Result<usize> {
    for memory in gc_candidate_memories(conn, cutoff)? {
        log_change(
            conn,
            &memory.id,
            "gc",
            memory.content.as_deref(),
            None,
            "gc",
        )?;
    }
    Ok(conn.execute(
        "DELETE FROM memories
         WHERE valid_until IS NOT NULL AND datetime(valid_until) < datetime(?1)",
        params![cutoff],
    )?)
}

/// What `mem audit --fix` repaired.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditRepair {
    pub retired_expired: usize,
    pub cleared_broken_links: usize,
}

/// Retire active memories past their expiry and clear `superseded_by` links to
/// memories that no longer exist.
pub fn repair_audit_findings(conn: &Connection, now: &str) -> Result<AuditRepair> {
    let expired = active_expired_memories(conn)?;
    for memory in &expired {
        soft_delete_memory(conn, memory, "audit", now)?;
    }
    let cleared_broken_links = conn.execute(
        "UPDATE memories
         SET superseded_by = NULL, updated_at = ?1, version = version + 1
         WHERE superseded_by IS NOT NULL
         AND superseded_by NOT IN (SELECT id FROM memories)",
        params![now],
    )?;
    Ok(AuditRepair {
        retired_expired: expired.len(),
        cleared_broken_links,
    })
}

/// How `mem ambiguity resolve` settles one ambiguity.
#[derive(Debug, Clone, Copy)]
pub struct AmbiguitySettlement<'a> {
    pub id: i64,
    /// The memories the ambiguity lists.
    pub memory_ids: &'a [String],
    /// The memory to keep, already resolved to an id.
    pub keep: Option<&'a str>,
    /// Retire every listed memory except `keep`, protected ones excepted.
    pub retire_others: bool,
    pub note: Option<&'a str>,
}

/// What resolving an ambiguity retired, and what it left alone because it is
/// protected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AmbiguityResolution {
    pub soft_deleted: Vec<String>,
    pub skipped_protected: Vec<String>,
}

/// Record the resolution of an ambiguity, retiring the other memories when
/// asked to. The resolution is written even when the ambiguity was resolved
/// before.
pub fn persist_ambiguity_resolution(
    conn: &Connection,
    settlement: &AmbiguitySettlement<'_>,
    now: &str,
) -> Result<AmbiguityResolution> {
    let mut resolution = AmbiguityResolution::default();
    if settlement.retire_others {
        let keep = settlement
            .keep
            .ok_or_else(|| anyhow::anyhow!("--soft-delete-others requires --keep"))?;
        for memory_id in settlement
            .memory_ids
            .iter()
            .filter(|id| id.as_str() != keep)
        {
            let Some(memory) = memory_by_id(conn, memory_id)? else {
                continue;
            };
            if memory.protected {
                resolution.skipped_protected.push(memory.id);
                continue;
            }
            soft_delete_memory(conn, &memory, "ambiguity_resolve", now)?;
            resolution.soft_deleted.push(memory.id);
        }
    }
    let record = json!({
        "status": "resolved",
        "note": settlement.note,
        "keep": settlement.keep,
        "soft_deleted": resolution.soft_deleted,
        "skipped_protected": resolution.skipped_protected
    });
    conn.execute(
        "UPDATE ambiguities SET resolution = ?1, resolved_at = ?2 WHERE id = ?3",
        params![record.to_string(), now, settlement.id],
    )?;
    Ok(resolution)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;
    use crate::db::{add_ambiguity_record, ambiguity_by_id, memory_by_id, migrate_schema};
    use crate::memory_domain::{SAVE_REQUEST_SCHEMA_VERSION, SaveRequestV1, persist_save};

    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(include_str!("../../../../schema/memory-schema.sql"))
            .expect("apply schema");
        migrate_schema(&conn).expect("initialize metadata");
        conn
    }

    fn save(conn: &Connection, name: &str, source: &str) -> Memory {
        let request = SaveRequestV1 {
            schema_version: SAVE_REQUEST_SCHEMA_VERSION,
            memory_type: "reference".to_string(),
            name: name.to_string(),
            description: None,
            content: format!("Trigger: {name}. Action: act. Why: test."),
            tags: "[]".to_string(),
            scope: "global".to_string(),
            source: source.to_string(),
            confidence: None,
            expires_at: None,
            why: None,
            force: true,
            user_confirmed: source == "manual",
            redact_secrets: false,
            no_validate_workflow: false,
            origin: None,
            origin_ref: None,
        }
        .validate_and_normalize()
        .expect("valid request");
        persist_save(conn, &request, None).expect("save");
        memory_by_id(conn, name).expect("read").expect("saved")
    }

    fn changes(conn: &Connection, memory_id: &str) -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare("SELECT action, source FROM changelog WHERE memory_id = ?1 ORDER BY id")
            .expect("prepare");
        stmt.query_map([memory_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("rows")
    }

    #[test]
    fn supersede_retires_the_old_memory_in_favor_of_its_successor() {
        let conn = store();
        let old = save(&conn, "old_rule", "agent");
        let successor = Successor {
            id: "new_rule",
            name: "new_rule",
            description: None,
            content: "Trigger: new. Action: act. Why: test.",
            scope: "global",
            source: "manual",
        };
        persist_supersede(&conn, &old, &successor, "2026-12-09T00:00:00Z").expect("supersede");

        let retired = memory_by_id(&conn, "old_rule").expect("read").expect("old");
        assert_eq!(retired.superseded_by.as_deref(), Some("new_rule"));
        assert_eq!(retired.valid_until.as_deref(), Some("2026-12-09T00:00:00Z"));
        assert_eq!(retired.version, old.version + 1);
        let new = memory_by_id(&conn, "new_rule").expect("read").expect("new");
        assert_eq!(new.r#type, old.r#type);
        assert!(new.protected, "a manual successor is protected");
        assert_eq!(
            new.user_confirmed_at.as_deref(),
            Some("2026-12-09T00:00:00Z")
        );
        assert_eq!(
            changes(&conn, "old_rule").last(),
            Some(&("supersede".to_string(), "manual".to_string()))
        );
    }

    #[test]
    fn deletes_and_access_records_write_what_they_say() {
        let conn = store();
        let soft = save(&conn, "soft_rule", "agent");
        let hard = save(&conn, "hard_rule", "agent");
        record_access(&conn, &["soft_rule", "hard_rule"], "2026-12-09T00:00:00Z").expect("touch");
        record_access(&conn, &[], "2026-12-09T00:00:00Z").expect("touch nothing");
        let touched = memory_by_id(&conn, "soft_rule")
            .expect("read")
            .expect("soft");
        assert_eq!(touched.access_count, 1);
        assert_eq!(touched.version, soft.version, "access is not a new version");

        soft_delete_memory(&conn, &soft, "agent", "2026-12-09T00:00:00Z").expect("soft");
        hard_delete_memory(&conn, &hard, "agent").expect("hard");

        let retired = memory_by_id(&conn, "soft_rule")
            .expect("read")
            .expect("kept");
        assert!(retired.valid_until.is_some());
        assert!(memory_by_id(&conn, "hard_rule").expect("read").is_none());
        assert_eq!(
            changes(&conn, "hard_rule").last().map(|c| c.0.as_str()),
            Some("delete")
        );
        assert_eq!(
            collect_retired_memories(&conn, "2027-01-01T00:00:00Z").expect("gc"),
            1
        );
        assert!(memory_by_id(&conn, "soft_rule").expect("read").is_none());
        assert_eq!(
            changes(&conn, "soft_rule").last().map(|c| c.0.as_str()),
            Some("gc")
        );
    }

    #[test]
    fn resolving_an_ambiguity_retires_the_others_but_not_protected_ones() {
        let conn = store();
        save(&conn, "keep_rule", "agent");
        save(&conn, "other_rule", "agent");
        save(&conn, "guarded_rule", "manual");
        let ids = ["keep_rule", "other_rule", "guarded_rule"].map(String::from);
        let id = add_ambiguity_record(&conn, "which rule", &ids, None).expect("ambiguity");

        let resolution = persist_ambiguity_resolution(
            &conn,
            &AmbiguitySettlement {
                id,
                memory_ids: &ids,
                keep: Some("keep_rule"),
                retire_others: true,
                note: Some("keep the first"),
            },
            "2026-12-09T00:00:00Z",
        )
        .expect("resolve");

        assert_eq!(resolution.soft_deleted, ["other_rule"]);
        assert_eq!(resolution.skipped_protected, ["guarded_rule"]);
        let record = ambiguity_by_id(&conn, id)
            .expect("read")
            .expect("ambiguity");
        let stored: serde_json::Value =
            serde_json::from_str(record["resolution"].as_str().expect("resolution"))
                .expect("resolution json");
        assert_eq!(stored["keep"], "keep_rule");
        assert_eq!(stored["soft_deleted"], json!(["other_rule"]));
        let without_keep = AmbiguitySettlement {
            id,
            memory_ids: &ids,
            keep: None,
            retire_others: true,
            note: None,
        };
        assert!(persist_ambiguity_resolution(&conn, &without_keep, "now").is_err());
    }
}
