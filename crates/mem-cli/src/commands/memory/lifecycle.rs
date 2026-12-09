use mem_core::memory_domain::{
    Successor, hard_delete_memory, persist_supersede, soft_delete_memory,
};

use super::update::resolve_mutation_memory;
use super::*;

pub(crate) fn cmd_supersede(app: &App, args: SupersedeArgs) -> Result<()> {
    app.require_schema()?;
    let conn = app.conn()?;
    let old = resolve_mutation_memory(&conn, &args.old_name, &args.scope)?;
    if let Some(expected) = args.expected_version
        && let Some(conflict) = version_conflict(&old, expected)
    {
        print_json(&conflict)?;
        return Ok(());
    }
    if args.source == "manual" && !args.user_confirmed {
        return Err(mem_core::error::safety_violation(
            "source=manual requires --user-confirmed",
        ));
    }
    if source_priority(&args.source) < source_priority(&old.source) {
        print_json(&json!({
            "status": "rejected",
            "reason": "lower_trust_source_cannot_supersede",
            "existing_source": old.source,
            "new_source": args.source,
            "id": old.id
        }))?;
        return Ok(());
    }
    let new_scope = match args.new_scope.as_deref() {
        Some(scope) => scope::resolve_write_scope(scope)?,
        None => old.scope.clone(),
    };
    let new_name = sanitize_secret_field(&args.new_name, "name", args.redact_secrets)?;
    if memory_by_name_in_scope(&conn, &new_name, &new_scope)?.is_some() {
        return Err(mem_core::error::conflict(format!(
            "memory already exists in scope {new_scope}: {new_name}"
        )));
    }
    let new_id = unique_memory_id(&conn, &slugify(&new_name))?;
    let now = now();
    let raw_content = required_content(args.content, args.content_file.as_deref())?;
    let content = sanitize_secret_field(&raw_content, "content", args.redact_secrets)?;
    let description = match args.description.as_deref() {
        Some(value) => Some(sanitize_secret_field(
            value,
            "description",
            args.redact_secrets,
        )?),
        None => old.description.clone(),
    };
    validate_memory_resource_limits(
        &new_name,
        description.as_deref(),
        &content,
        &old.tags,
        &new_scope,
        None,
    )?;
    workflow_core::validate_memory(
        &old.r#type,
        &content,
        &old.tags,
        &new_scope,
        args.no_validate_workflow,
    )?;
    let successor = Successor {
        id: &new_id,
        name: &new_name,
        description: description.as_deref(),
        content: &content,
        scope: &new_scope,
        source: &args.source,
    };
    let ((), index_update) = memory_index::durable_write(&conn, |conn| {
        persist_supersede(conn, &old, &successor, &now)
    })?;
    finish_committed_index_write(
        index_update.apply(&conn, &app.index_path),
        "memory supersede",
        json!({
            "old_memory_id": old.id,
            "new_memory_id": new_id,
            "new_version": 1
        }),
    )?;

    print_json(&json!({
        "status": "superseded",
        "old_id": old.id,
        "new_id": new_id,
        "scope": new_scope
    }))?;
    Ok(())
}

pub(crate) fn cmd_delete(app: &App, args: DeleteArgs) -> Result<()> {
    app.require_schema()?;
    let conn = app.conn()?;
    let old = resolve_mutation_memory(&conn, &args.name, &args.scope)?;
    if args.source == "manual" && !args.user_confirmed {
        return Err(mem_core::error::safety_violation(
            "source=manual requires --user-confirmed",
        ));
    }
    if source_priority(&args.source) < source_priority(&old.source) {
        print_json(&json!({
            "status": "rejected",
            "reason": "lower_trust_source_cannot_delete",
            "existing_source": old.source,
            "new_source": args.source,
            "id": old.id
        }))?;
        return Ok(());
    }
    if let Some(expected) = args.expected_version
        && let Some(conflict) = version_conflict(&old, expected)
    {
        print_json(&conflict)?;
        return Ok(());
    }
    if old.protected && !args.force {
        print_json(
            &json!({"status": "rejected", "reason": "protected_memory_requires_force", "id": old.id}),
        )?;
        return Ok(());
    }

    if args.hard {
        let ((), index_update) = memory_index::durable_write(&conn, |conn| {
            hard_delete_memory(conn, &old, &args.source)
        })?;
        finish_committed_index_write(
            index_update.apply(&conn, &app.index_path),
            "hard memory delete",
            json!({"memory_id": old.id, "mode": "hard"}),
        )?;
        print_json(&json!({"status": "deleted", "mode": "hard", "id": old.id}))?;
    } else {
        let now = now();
        let ((), index_update) = memory_index::durable_write(&conn, |conn| {
            soft_delete_memory(conn, &old, &args.source, &now)
        })?;
        finish_committed_index_write(
            index_update.apply(&conn, &app.index_path),
            "soft memory delete",
            json!({
                "memory_id": old.id,
                "mode": "soft",
                "version": old.version + 1
            }),
        )?;
        print_json(&json!({"status": "deleted", "mode": "soft", "id": old.id}))?;
    }
    Ok(())
}
