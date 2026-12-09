use super::super::*;

pub(crate) fn cmd_gc(app: &App, args: GcArgs) -> Result<()> {
    app.require_schema()?;
    let conn = app.conn()?;
    let cutoff = rfc3339_days_ago(args.days)?;
    let (changed, index_update) = memory_index::durable_write(&conn, |conn| {
        mem_core::memory_domain::collect_retired_memories(conn, &cutoff)
    })?;
    finish_committed_index_write(
        index_update.apply(&conn, &app.index_path),
        "garbage collection",
        json!({"deleted": changed}),
    )?;
    print_json(&json!({"status": "gc_complete", "deleted": changed}))?;
    Ok(())
}
