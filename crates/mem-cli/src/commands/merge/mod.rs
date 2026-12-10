use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;

use mem_core::merge::{MergeBase, MergeOptions, merge_store, open_merge_source};

use super::*;

pub(crate) fn cmd_merge(app: &App, args: MergeArgs) -> Result<()> {
    let (source_db, temporary_root) = if args.redact_secrets {
        let (database, root) = redacted_merge_snapshot(&args.db)?;
        (database, Some(root))
    } else {
        (args.db.clone(), None)
    };
    let result = merge_database(
        app,
        &source_db,
        None,
        args.prefer_trusted,
        args.redact_secrets,
    );
    if let Some(root) = temporary_root {
        fs::remove_dir_all(root).ok();
    }
    print_json_pretty(&result?)?;
    Ok(())
}

/// Merge the store file `db` into the active store. `base` is the store
/// both descend from, which only a sync has: with it the report gains
/// `three_way`, the changes and removals that one side alone made.
pub(crate) fn merge_database(
    app: &App,
    db: &Path,
    base: Option<&MergeBase>,
    prefer_trusted: bool,
    allow_secret_redaction: bool,
) -> Result<Value> {
    app.require_schema()?;
    let source = open_merge_source(db, allow_secret_redaction)?;
    let incoming_store = source.store_key.clone();
    let conn = app.conn()?;

    // Semantic endpoints resolve against the projection, so attach it, fresh,
    // before the transaction; ATTACH cannot run inside one. The projection is
    // derived state: when it cannot be built the durable merge still runs,
    // and an edge whose endpoint it would have resolved waits as pending.
    let projection_error = mem_core::graph::ensure_fresh(&conn, &app.root)
        .err()
        .map(|error| format!("{error:#}"));
    let options = MergeOptions {
        prefer_trusted,
        allow_secret_redaction,
    };
    let (merged, index_update) =
        memory_index::durable_write(&conn, |conn| merge_store(conn, source, base, options))?;
    let memory_merge = merged.memories;

    finish_committed_index_write(
        index_update.apply(&conn, &app.index_path),
        "database merge",
        json!({
            "source_store": incoming_store,
            "changed_count": memory_merge.changed_index_ids.len()
        }),
    )?;

    let mut report = json!({
        "status": "merged",
        "source_store": incoming_store,
        "imported": memory_merge.imported,
        "identical": memory_merge.identical,
        "conflicts": memory_merge.conflicts,
        "trusted_updates": memory_merge.trusted_updates,
        "rejected_lower_trust": memory_merge.rejected_lower_trust,
        "unattested_manual_downgraded": memory_merge.unattested_manual_downgraded,
        "workflow_review_required": memory_merge.workflow_review_required,
        "regenerated_ids": memory_merge.regenerated_ids,
        "semantic_edges": merged.semantic_edges,
        "durable_events": merged.durable_events
    });
    if memory_merge.three_way {
        report["three_way"] = json!({
            "remote_changes_applied": memory_merge.remote_changes_applied,
            "local_changes_kept": memory_merge.local_changes_kept,
            "remote_deletions_applied": memory_merge.remote_deletions_applied,
            "local_deletions_kept": memory_merge.local_deletions_kept
        });
    }
    if let Some(error) = projection_error {
        report["graph_projection_unavailable"] = json!(error);
    }
    Ok(report)
}

fn redacted_merge_snapshot(source_path: &Path) -> Result<(PathBuf, PathBuf)> {
    if !source_path.is_file() {
        return Err(mem_core::error::not_found(format!(
            "merge database not found: {}",
            source_path.display()
        )));
    }
    let root = std::env::temp_dir().join(format!(
        "mnemark-merge-redacted-{}",
        uuid::Uuid::new_v4().simple()
    ));
    #[cfg(unix)]
    let builder = {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    builder
        .create(&root)
        .with_context(|| format!("create secure temporary directory {}", root.display()))?;
    let database = root.join("memory.db");
    let result = (|| -> Result<()> {
        let source = mem_core::db::open_read_only_database(source_path)?;
        let mut destination = Connection::open(&database)?;
        rusqlite::backup::Backup::new(&source, &mut destination)?.run_to_completion(
            5,
            Duration::from_millis(25),
            None,
        )?;
        mem_core::db::redact_store_secrets(&mut destination)?;
        Ok(())
    })();
    if let Err(error) = result {
        fs::remove_dir_all(&root).ok();
        return Err(error);
    }
    Ok((database, root))
}
