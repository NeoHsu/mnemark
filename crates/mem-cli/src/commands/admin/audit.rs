use super::super::*;

pub(crate) fn cmd_audit(app: &App, args: AuditArgs) -> Result<()> {
    app.require_schema()?;
    let conn = if args.fix {
        app.conn()?
    } else {
        app.read_conn()?
    };
    let report = audit_report(&conn, app, args.fix)?;
    print_json_pretty(&report)?;
    Ok(())
}

pub(crate) fn audit_report(conn: &Connection, app: &App, fix: bool) -> Result<Value> {
    let broken = query_json_rows(
        conn,
        "SELECT name, superseded_by FROM memories
         WHERE superseded_by IS NOT NULL
         AND superseded_by NOT IN (SELECT id FROM memories)",
    )?;
    let expired = query_json_rows(
        conn,
        "SELECT name, expires_at FROM memories
         WHERE expires_at IS NOT NULL AND datetime(expires_at) < datetime('now') AND valid_until IS NULL",
    )?;
    let per_scope_max = app.config.per_scope_max();
    let over_budget_scopes = if per_scope_max == 0 {
        Vec::new()
    } else {
        over_budget_scope_rows(conn, per_scope_max)?
    };
    let graph = mem_core::graph::graph_health(conn, &app.root)?;

    let mut fixed_expired = 0;
    let mut fixed_broken_links = 0;
    if fix {
        let now = now();
        let (repair, index_update) = memory_index::durable_write(conn, |conn| {
            mem_core::memory_domain::repair_audit_findings(conn, &now)
        })?;
        fixed_expired = repair.retired_expired;
        fixed_broken_links = repair.cleared_broken_links;
        finish_committed_index_write(
            index_update.apply(conn, &app.index_path),
            "audit repair",
            json!({
                "fixed_expired": fixed_expired,
                "fixed_broken_links": fixed_broken_links
            }),
        )?;
    }

    Ok(json!({
        "broken_superseded_links": broken,
        "expired_active_memories": expired,
        "per_scope_max": per_scope_max,
        "over_budget_scopes": over_budget_scopes,
        "graph": graph,
        "fixed": fix,
        "fixed_expired": fixed_expired,
        "fixed_broken_links": fixed_broken_links
    }))
}

/// Scopes holding more active memories than the soft budget, each with the
/// memories to curate first (protected manual memories excluded).
/// The cap never blocks writes; it exists to force curation at audit/retro
/// time instead of letting scopes grow without bound.
fn over_budget_scope_rows(conn: &Connection, per_scope_max: usize) -> Result<Vec<Value>> {
    let scopes = query_json_rows(
        conn,
        &format!(
            "SELECT scope, COUNT(*) AS count FROM memories
             WHERE valid_until IS NULL
               AND (expires_at IS NULL OR datetime(expires_at) >= datetime('now'))
             GROUP BY scope
             HAVING COUNT(*) > {per_scope_max}
             ORDER BY count DESC"
        ),
    )?;
    let mut rows = Vec::new();
    for entry in scopes {
        let scope = entry["scope"].as_str().unwrap_or_default().to_string();
        let candidates = curation_candidates(conn, &scope, 10)?
            .into_iter()
            .map(|memory| {
                json!({
                    "name": memory.name,
                    "confidence": memory.confidence,
                    "created_at": memory.created_at,
                    "updated_at": memory.updated_at,
                })
            })
            .collect::<Vec<_>>();
        rows.push(json!({
            "scope": scope,
            "count": entry["count"],
            "per_scope_max": per_scope_max,
            "curation_candidates": candidates
        }));
    }
    Ok(rows)
}
