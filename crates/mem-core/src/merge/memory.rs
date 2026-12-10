use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::MergeBase;
use super::sanitize::sanitize_incoming_memory;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::json;

use crate::db::*;
use crate::util::*;

#[derive(Debug, Default)]
pub struct MemoryMergeState {
    pub imported: usize,
    pub identical: usize,
    pub conflicts: usize,
    pub trusted_updates: usize,
    pub rejected_lower_trust: usize,
    pub regenerated_ids: usize,
    pub workflow_review_required: usize,
    pub unattested_manual_downgraded: usize,
    /// Whether the merge had the store both sides descend from.
    pub three_way: bool,
    /// Memories that only the other store changed since the base, updated
    /// here to its state. A retired memory counts: retiring is a change.
    pub remote_changes_applied: usize,
    /// Memories that only this store changed since the base, or that it
    /// changed and the other store removed, left as they are.
    pub local_changes_kept: usize,
    /// Memories that the other store removed and this store had left as the
    /// base has them, removed here.
    pub remote_deletions_applied: usize,
    /// Memories that this store removed and the other store had left as the
    /// base has them, not brought back.
    pub local_deletions_kept: usize,
    pub changed_index_ids: Vec<String>,
    pub memory_id_map: HashMap<String, String>,
    pub review_memory_ids: HashSet<String>,
}

/// Whether two versions of a memory say the same thing: every column that
/// a person or an agent writes is equal, and both are active or both are
/// retired. Timestamps, the time of retiring among them, the version
/// counter, access telemetry, and where the row came from are left out, so a
/// row that was rewritten with the values it had counts as unchanged, and so
/// does a memory that both stores retired on their own.
fn same_state(left: &Memory, right: &Memory) -> bool {
    left.r#type == right.r#type
        && left.name == right.name
        && left.scope == right.scope
        && left.description == right.description
        && left.content == right.content
        && left.tags == right.tags
        && left.source == right.source
        && left.confidence == right.confidence
        && left.protected == right.protected
        && left.expires_at == right.expires_at
        && left.valid_until.is_some() == right.valid_until.is_some()
        && left.superseded_by == right.superseded_by
}

/// What the base says about one incoming memory.
enum Lineage {
    /// Nothing more to do for this memory.
    Settled,
    /// Only the other store changed it: bring this store's row, given here,
    /// to the incoming state.
    FastForward(Box<Memory>),
    /// The base does not decide: both sides changed it and neither retired
    /// it, or it is not in the base. The rules of a merge without a base
    /// apply.
    Undecided,
}

/// Compare `incoming`, as the other store holds it, with the base and with
/// this store's memory of the same id.
fn lineage(
    conn: &Connection,
    base: &MergeBase,
    incoming: &Memory,
    state: &mut MemoryMergeState,
) -> Result<Lineage> {
    let Some(ancestor) = base.memories.get(&incoming.id) else {
        return Ok(Lineage::Undecided);
    };
    let Some(local) = memory_by_id(conn, &incoming.id)? else {
        if same_state(incoming, ancestor) {
            // This store removed it and the other store did nothing to it.
            state
                .memory_id_map
                .insert(incoming.id.clone(), incoming.id.clone());
            state.local_deletions_kept += 1;
            return Ok(Lineage::Settled);
        }
        // The other store changed what this store removed: the change wins,
        // and the memory is imported again below.
        return Ok(Lineage::Undecided);
    };
    if same_state(&local, incoming) {
        state
            .memory_id_map
            .insert(incoming.id.clone(), local.id.clone());
        merge_memory_usage(conn, &local, incoming)?;
        state.identical += 1;
        return Ok(Lineage::Settled);
    }
    if same_state(incoming, ancestor) {
        state
            .memory_id_map
            .insert(incoming.id.clone(), local.id.clone());
        state.local_changes_kept += 1;
        return Ok(Lineage::Settled);
    }
    if !same_state(&local, ancestor) {
        // Both sides changed it. Where one of them retired it, the other
        // one's change stays and the memory stays active, as when one side
        // removed it: a change is not lost to a deletion.
        let retired =
            |memory: &Memory| memory.valid_until.is_some() && ancestor.valid_until.is_none();
        match (retired(&local), retired(incoming)) {
            (false, true) => {
                state
                    .memory_id_map
                    .insert(incoming.id.clone(), local.id.clone());
                state.local_changes_kept += 1;
                return Ok(Lineage::Settled);
            }
            (true, false) => {}
            _ => return Ok(Lineage::Undecided),
        }
    }
    // A change of scope or name must not land on another memory's slot.
    let slot_taken = memory_by_name_in_scope(conn, &incoming.name, &incoming.scope)?
        .is_some_and(|occupant| occupant.id != local.id);
    if slot_taken {
        return Ok(Lineage::Undecided);
    }
    Ok(Lineage::FastForward(Box::new(local)))
}

/// Remove from this store the memories that the other store removed since
/// the base, where this store left them as the base has them. `incoming_ids`
/// are the ids the other store holds.
fn apply_remote_deletions(
    conn: &Connection,
    base: &MergeBase,
    incoming_ids: &HashSet<String>,
    state: &mut MemoryMergeState,
) -> Result<()> {
    let mut removed = base
        .memories
        .values()
        .filter(|ancestor| !incoming_ids.contains(&ancestor.id))
        .collect::<Vec<_>>();
    removed.sort_by(|left, right| left.id.cmp(&right.id));
    for ancestor in removed {
        let Some(local) = memory_by_id(conn, &ancestor.id)? else {
            continue;
        };
        // The other store's changelog entry for the removal names this id.
        state
            .memory_id_map
            .entry(ancestor.id.clone())
            .or_insert_with(|| local.id.clone());
        if same_state(&local, ancestor) {
            conn.execute("DELETE FROM memories WHERE id = ?1", params![local.id])?;
            state.changed_index_ids.push(local.id.clone());
            state.remote_deletions_applied += 1;
        } else {
            state.local_changes_kept += 1;
        }
    }
    Ok(())
}

pub(super) fn merge_memories(
    conn: &Connection,
    source_db: &Path,
    incoming_store: &str,
    incoming: Vec<Memory>,
    base: Option<&MergeBase>,
    prefer_trusted: bool,
    allow_secret_redaction: bool,
) -> Result<MemoryMergeState> {
    let mut state = MemoryMergeState {
        three_way: base.is_some(),
        ..MemoryMergeState::default()
    };
    // What the base decides comes first: the removals, then the memories the
    // base holds. A memory that is new to both stores then finds the name
    // free that a removed or renamed one gave up.
    let incoming = match base {
        Some(base) => {
            let incoming_ids = incoming
                .iter()
                .map(|memory| memory.id.clone())
                .collect::<HashSet<_>>();
            apply_remote_deletions(conn, base, &incoming_ids, &mut state)?;
            let (known, new): (Vec<_>, Vec<_>) = incoming
                .into_iter()
                .partition(|memory| base.memories.contains_key(&memory.id));
            known.into_iter().chain(new).collect()
        }
        None => incoming,
    };

    for mut memory in incoming {
        // The row as the other store holds it, for comparing with the base.
        let theirs = memory.clone();
        sanitize_incoming_memory(&mut memory, incoming_store, allow_secret_redaction)?;
        let fast_forward = match base {
            Some(base) => match lineage(conn, base, &theirs, &mut state)? {
                Lineage::Settled => continue,
                Lineage::FastForward(local) => Some(*local),
                Lineage::Undecided => None,
            },
            None => None,
        };
        if memory.source == "manual" && memory.user_confirmed_at.is_none() {
            memory.source = "agent".to_string();
            memory.confidence = "medium".to_string();
            memory.protected = false;
            state.unattested_manual_downgraded += 1;
        }
        if let Err(err) = crate::workflow::validate_record_content(&memory) {
            add_workflow_review_record(conn, source_db, &memory, &err)?;
            state.workflow_review_required += 1;
            continue;
        }
        if let Some(local) = fast_forward {
            // The row keeps the origin it has in the other store: it is that
            // store's own memory, moved forward, not one merged in from afar.
            memory.origin = theirs.origin;
            memory.origin_ref = theirs.origin_ref;
            fast_forward_memory(conn, &local, &memory)?;
            state.memory_id_map.insert(theirs.id, local.id.clone());
            state.changed_index_ids.push(local.id);
            state.remote_changes_applied += 1;
            continue;
        }

        if let Some(existing) = memory_by_name_in_scope(conn, &memory.name, &memory.scope)? {
            state
                .memory_id_map
                .insert(memory.id.clone(), existing.id.clone());
            if normalized_text(existing.content.as_deref().unwrap_or_default())
                == normalized_text(memory.content.as_deref().unwrap_or_default())
            {
                merge_memory_usage(conn, &existing, &memory)?;
                state.identical += 1;
                continue;
            }

            let incoming_priority = source_priority(&memory.source);
            let existing_priority = source_priority(&existing.source);
            if incoming_priority < existing_priority {
                state.review_memory_ids.insert(memory.id.clone());
                state.rejected_lower_trust += 1;
                continue;
            }
            if prefer_trusted && incoming_priority > existing_priority {
                update_memory_from_merge(conn, &existing, &memory)?;
                state.changed_index_ids.push(existing.id.clone());
                state.trusted_updates += 1;
                continue;
            }

            state.review_memory_ids.insert(memory.id.clone());
            let context = serde_json::to_string(&json!({
                "kind": "merge_conflict",
                "source_store": incoming_store,
                "local": {
                    "id": &existing.id,
                    "name": &existing.name,
                    "scope": &existing.scope,
                    "source": &existing.source,
                    "priority": existing_priority,
                    "content": &existing.content
                },
                "incoming": {
                    "id": &memory.id,
                    "name": &memory.name,
                    "type": &memory.r#type,
                    "description": &memory.description,
                    "content": &memory.content,
                    "tags": &memory.tags,
                    "scope": &memory.scope,
                    "source": &memory.source,
                    "confidence": &memory.confidence,
                    "priority": incoming_priority,
                    "version": memory.version
                }
            }))?;
            add_ambiguity_record(
                conn,
                &format!("merge:{}:{}", memory.scope, memory.name),
                &[existing.id.clone(), memory.id.clone()],
                Some(&context),
            )?;
            state.conflicts += 1;
            continue;
        }

        let original_id = memory.id.clone();
        memory.id = unique_memory_id(conn, &memory.id)?;
        if memory.id != original_id {
            state.regenerated_ids += 1;
        }
        state.memory_id_map.insert(original_id, memory.id.clone());
        insert_memory_record(conn, &memory)?;
        log_change(
            conn,
            &memory.id,
            "merge",
            None,
            memory.content.as_deref(),
            "merge",
        )?;
        state.changed_index_ids.push(memory.id.clone());
        state.imported += 1;
    }

    Ok(state)
}

/// Bring `local` to the state `incoming` has in the other store, where only
/// that store changed the memory since the base. The row takes the other
/// store's version and timestamps, and no changelog entry is written here:
/// the entries that the other store wrote for the change arrive with its
/// changelog.
fn fast_forward_memory(conn: &Connection, local: &Memory, incoming: &Memory) -> Result<()> {
    conn.execute(
        "UPDATE memories
         SET type = ?1, name = ?2, description = ?3, content = ?4, tags = ?5, scope = ?6,
             source = ?7, confidence = ?8, protected = ?9, updated_at = ?10,
             expires_at = ?11, valid_until = ?12, superseded_by = ?13, version = ?14,
             access_count = MAX(access_count, ?15),
             last_accessed_at = CASE
                 WHEN last_accessed_at IS NULL THEN ?16
                 WHEN ?16 IS NULL THEN last_accessed_at
                 WHEN datetime(?16) > datetime(last_accessed_at) THEN ?16
                 ELSE last_accessed_at
             END,
             origin = ?17, origin_ref = ?18, user_confirmed_at = ?19
         WHERE id = ?20",
        params![
            incoming.r#type,
            incoming.name,
            incoming.description,
            incoming.content,
            incoming.tags,
            incoming.scope,
            incoming.source,
            incoming.confidence,
            incoming.protected,
            incoming.updated_at,
            incoming.expires_at,
            incoming.valid_until,
            incoming.superseded_by,
            incoming.version.max(local.version),
            incoming.access_count,
            incoming.last_accessed_at,
            incoming.origin,
            incoming.origin_ref,
            incoming.user_confirmed_at,
            local.id,
        ],
    )?;
    Ok(())
}

fn merge_memory_usage(conn: &Connection, existing: &Memory, incoming: &Memory) -> Result<()> {
    conn.execute(
        "UPDATE memories
         SET access_count = MAX(access_count, ?1),
             last_accessed_at = CASE
                 WHEN last_accessed_at IS NULL THEN ?2
                 WHEN ?2 IS NULL THEN last_accessed_at
                 WHEN datetime(?2) > datetime(last_accessed_at) THEN ?2
                 ELSE last_accessed_at
             END
         WHERE id = ?3",
        params![
            incoming.access_count,
            incoming.last_accessed_at,
            existing.id
        ],
    )?;
    Ok(())
}

fn add_workflow_review_record(
    conn: &Connection,
    source_db: &Path,
    memory: &Memory,
    err: &anyhow::Error,
) -> Result<()> {
    let context = serde_json::to_string(&json!({
        "kind": "workflow_validation_failed",
        "source_db": source_db.display().to_string(),
        "error": err.to_string(),
        "incoming": {
            "id": &memory.id,
            "name": &memory.name,
            "type": &memory.r#type,
            "description": &memory.description,
            "content": &memory.content,
            "tags": &memory.tags,
            "scope": &memory.scope,
            "source": &memory.source,
            "confidence": &memory.confidence,
            "version": memory.version
        },
        "review": {
            "action": "fix_or_reject_before_import",
            "reason": "workflow memories must be valid before merge can import or update them"
        }
    }))?;
    add_ambiguity_record(
        conn,
        &format!("merge workflow review:{}:{}", memory.scope, memory.name),
        std::slice::from_ref(&memory.id),
        Some(&context),
    )?;
    Ok(())
}
