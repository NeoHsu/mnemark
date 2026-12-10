use super::super::*;
use super::render::{render_stats_compact, render_stats_table};

pub(crate) fn cmd_stats(app: &App, args: StatsArgs) -> Result<()> {
    app.require_schema()?;
    let conn = app.read_conn()?;
    let report = stats_report(&conn)?;
    match args.format {
        OutputFormat::Json => print_json_pretty(&report)?,
        OutputFormat::Table => print_text(render_stats_table(&report))?,
        OutputFormat::Compact => print_text(render_stats_compact(&report))?,
    }
    Ok(())
}

pub(crate) fn stats_report(conn: &Connection) -> Result<Value> {
    let total_sql = format!("SELECT COUNT(*) FROM memories WHERE {ACTIVE_MEMORY_SQL}");
    let total: i64 = conn.query_row(&total_sql, [], |r| r.get(0))?;
    let by_type = grouped_count(conn, "type")?;
    let by_scope = grouped_count(conn, "scope")?;
    let by_confidence = grouped_count(conn, "confidence")?;
    // Only `mem query --touch` records an access, so a memory that none
    // was recorded for is left out: its zero says nothing about its use.
    let top_accessed = query_json_rows(
        conn,
        &format!(
            "SELECT name, access_count, last_accessed_at FROM memories \
             WHERE {ACTIVE_MEMORY_SQL} AND access_count > 0 \
             ORDER BY access_count DESC, name LIMIT 10"
        ),
    )?;
    Ok(json!({
        "total_active": total,
        "by_type": by_type,
        "by_scope": by_scope,
        "by_confidence": by_confidence,
        "writes_by_actor": events_by_actor(conn, "changelog")?,
        "workflow_runs_by_actor": events_by_actor(conn, "workflow_runs")?,
        "top_accessed": top_accessed
    }))
}

/// The key that counts the events with no recorded actor. An actor is never
/// named so: a name holds no parenthesis.
const UNKNOWN_ACTOR: &str = "(unknown)";

/// How many events of `table`, the changelog or the workflow runs, each
/// coding agent wrote.
fn events_by_actor(conn: &Connection, table: &str) -> Result<Value> {
    let mut stmt = conn.prepare(&format!(
        "SELECT COALESCE(actor, ?1), COUNT(*) FROM {table} GROUP BY 1"
    ))?;
    let rows = stmt.query_map([UNKNOWN_ACTOR], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut counts = serde_json::Map::new();
    for row in rows {
        let (actor, count) = row?;
        counts.insert(actor, json!(count));
    }
    Ok(Value::Object(counts))
}
