use super::*;

pub(crate) fn cmd_ambiguity(app: &App, command: AmbiguityCommand) -> Result<()> {
    app.require_schema()?;
    match command {
        AmbiguityCommand::Add(args) => {
            let conn = app.conn()?;
            validate_tags(&args.memory_ids)?;
            sanitize_secret_field(&args.memory_ids, "ambiguity memory ids", false)?;
            let memory_ids = parse_string_array(&args.memory_ids)?;
            if memory_ids.len() > 1_000 {
                return Err(mem_core::error::usage(
                    "ambiguity memory_ids cannot exceed 1000 entries",
                ));
            }
            if args.query.len() > 10_000 {
                return Err(mem_core::error::usage(
                    "ambiguity query exceeds 10000 bytes",
                ));
            }
            if args
                .context
                .as_deref()
                .is_some_and(|value| value.len() > 4_194_304)
            {
                return Err(mem_core::error::usage(
                    "ambiguity context exceeds 4194304 bytes",
                ));
            }
            let query = sanitize_secret_field(&args.query, "ambiguity query", args.redact_secrets)?;
            let context = args
                .context
                .as_deref()
                .map(|value| sanitize_secret_field(value, "ambiguity context", args.redact_secrets))
                .transpose()?;
            let id = add_ambiguity_record(&conn, &query, &memory_ids, context.as_deref())?;
            print_json(&json!({"status": "ambiguity_added", "id": id}))?;
        }
        AmbiguityCommand::List(args) => {
            let conn = app.read_conn()?;
            let rows = ambiguity_rows(&conn, args.pending)?;
            print_json_pretty(&rows)?;
        }
        AmbiguityCommand::Resolve(args) => {
            let conn = app.conn()?;
            let now = now();
            let ambiguity = ambiguity_by_id(&conn, args.id)?
                .ok_or_else(|| anyhow!("ambiguity not found: {}", args.id))?;
            let raw_memory_ids = ambiguity
                .get("memory_ids")
                .and_then(Value::as_str)
                .unwrap_or("[]");
            let memory_ids = parse_string_array(raw_memory_ids)?;
            let scopes = if args.scope == "auto" {
                scope::detect_scope_set()?
            } else {
                scope::validate_scope(&args.scope)?;
                vec![args.scope.clone()]
            };
            let scope_refs = scopes.iter().map(String::as_str).collect::<Vec<_>>();
            if let Some(reference) = args.keep.as_deref() {
                sanitize_secret_field(reference, "ambiguity keep reference", false)?;
            }
            if args
                .note
                .as_deref()
                .is_some_and(|value| value.len() > 65_536)
            {
                return Err(mem_core::error::usage(
                    "ambiguity resolution note exceeds 65536 bytes",
                ));
            }
            let note = args
                .note
                .as_deref()
                .map(|value| {
                    sanitize_secret_field(value, "ambiguity resolution note", args.redact_secrets)
                })
                .transpose()?;
            let keep_id = match args.keep.as_deref() {
                Some(reference) => Some(resolve_memory_ref_in_scopes(
                    &conn,
                    reference,
                    Some(&scope_refs),
                )?),
                None => None,
            };
            let settlement = mem_core::memory_domain::AmbiguitySettlement {
                id: args.id,
                memory_ids: &memory_ids,
                keep: keep_id.as_deref(),
                retire_others: args.soft_delete_others,
                note: note.as_deref(),
            };
            let (resolution, index_update) = memory_index::durable_write(&conn, |conn| {
                mem_core::memory_domain::persist_ambiguity_resolution(conn, &settlement, &now)
            })?;
            let soft_deleted = resolution.soft_deleted;
            let skipped_protected = resolution.skipped_protected;
            if !soft_deleted.is_empty() {
                finish_committed_index_write(
                    index_update.apply(&conn, &app.index_path),
                    "ambiguity resolution",
                    json!({
                        "ambiguity_id": args.id,
                        "soft_deleted_count": soft_deleted.len()
                    }),
                )?;
            }
            print_json_pretty(&json!({
                "status": "resolved",
                "id": args.id,
                "resolution": {
                    "status": "resolved",
                    "note": &note,
                    "keep": keep_id,
                    "soft_deleted": soft_deleted,
                    "skipped_protected": skipped_protected
                }
            }))?;
        }
    }
    Ok(())
}
