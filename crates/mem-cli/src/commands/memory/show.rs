use super::*;

/// Prints the complete record of each named memory. Prime shortens entries
/// to fit its budget; this is how a reader loads what was left out.
pub(crate) fn cmd_show(app: &App, args: ShowArgs) -> Result<()> {
    app.require_schema()?;
    let conn = app.read_conn()?;
    let scopes = if args.scope == "auto" {
        scope::detect_scope_set()?
    } else {
        scope::validate_scope(&args.scope)?;
        vec![args.scope.clone()]
    };
    let scope_refs = scopes.iter().map(String::as_str).collect::<Vec<_>>();

    let mut memories: Vec<Memory> = Vec::with_capacity(args.names.len());
    for reference in &args.names {
        let id = resolve_memory_ref_in_scopes(&conn, reference, Some(&scope_refs))?;
        if memories.iter().any(|memory| memory.id == id) {
            continue;
        }
        let memory = memory_by_id(&conn, &id)?
            .ok_or_else(|| mem_core::error::not_found(format!("memory not found: {reference}")))?;
        memories.push(memory);
    }

    match args.format {
        ShowFormat::Json => print_json_pretty(&memories),
        ShowFormat::Text => print_text(render_text(&memories)),
    }
}

fn render_text(memories: &[Memory]) -> String {
    let mut output = String::new();
    for (index, memory) in memories.iter().enumerate() {
        if index > 0 {
            output.push_str("---\n");
        }
        output.push_str(&format!(
            "{} [{}] scope={} confidence={} source={} version={}\n",
            display_line(&memory.name),
            display_line(&memory.r#type),
            display_line(&memory.scope),
            display_line(&memory.confidence),
            display_line(&memory.source),
            memory.version
        ));
        output.push_str(&format!("status: {}\n", lifecycle_status(memory)));
        let tags = parse_string_array(&memory.tags)
            .map(|tags| tags.join(", "))
            .unwrap_or_else(|_| memory.tags.clone());
        if !tags.is_empty() {
            output.push_str(&format!("tags: {}\n", display_line(&tags)));
        }
        if let Some(description) = memory.description.as_deref()
            && !description.trim().is_empty()
        {
            output.push_str(&format!("description: {}\n", display_line(description)));
        }
        output.push_str(&format!("updated: {}\n", display_line(&memory.updated_at)));
        output.push('\n');
        let content = display_block(memory.content.as_deref().unwrap_or_default());
        output.push_str(content.trim_end());
        output.push('\n');
    }
    output
}

/// Whether a reader may still rely on the memory.
fn lifecycle_status(memory: &Memory) -> String {
    if let Some(successor) = memory.superseded_by.as_deref() {
        return format!("superseded by {}", display_line(successor));
    }
    if let Some(ended) = memory.valid_until.as_deref() {
        return format!("inactive since {}", display_line(ended));
    }
    if is_expired(memory.expires_at.as_deref()) {
        return format!(
            "expired at {}",
            display_line(memory.expires_at.as_deref().unwrap_or_default())
        );
    }
    "active".to_string()
}

/// One line of stored text that cannot break out of its line or drive the
/// terminal.
fn display_line(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// Stored text that keeps its line breaks and tabs, without any other control
/// character.
fn display_block(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\n' | '\t' => character,
            other if other.is_control() => ' ',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(name: &str, content: &str) -> Memory {
        Memory {
            id: name.to_string(),
            r#type: "feedback".to_string(),
            name: name.to_string(),
            description: None,
            content: Some(content.to_string()),
            tags: "[\"style:reply\",\"domain:docs\"]".to_string(),
            scope: "global".to_string(),
            source: "manual".to_string(),
            confidence: "high".to_string(),
            protected: true,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-02T00:00:00Z".to_string(),
            expires_at: None,
            valid_until: None,
            superseded_by: None,
            version: 3,
            access_count: 0,
            last_accessed_at: None,
            origin: "direct".to_string(),
            origin_ref: None,
            user_confirmed_at: None,
        }
    }

    #[test]
    fn text_shows_the_whole_content_with_its_line_breaks() {
        let content = format!(
            "Trigger: replies.\nAction: {}\nWhy: preference.",
            "x".repeat(400)
        );
        let rendered = render_text(&[memory("no_emoji", &content)]);

        assert!(rendered.starts_with(
            "no_emoji [feedback] scope=global confidence=high source=manual version=3\n\
             status: active\ntags: style:reply, domain:docs\nupdated: 2026-01-02T00:00:00Z\n\n"
        ));
        assert!(rendered.ends_with(&format!("{content}\n")));
    }

    #[test]
    fn text_separates_records_and_reports_inactive_ones() {
        let mut replaced = memory("old_policy", "old");
        replaced.valid_until = Some("2026-02-01T00:00:00Z".to_string());
        replaced.superseded_by = Some("new_policy".to_string());
        let mut ended = memory("ended_policy", "ended");
        ended.valid_until = Some("2026-03-01T00:00:00Z".to_string());
        let rendered = render_text(&[replaced, ended, memory("live_policy", "live")]);

        assert_eq!(rendered.matches("---\n").count(), 2);
        assert!(rendered.contains("status: superseded by new_policy\n"));
        assert!(rendered.contains("status: inactive since 2026-03-01T00:00:00Z\n"));
        assert!(rendered.contains("status: active\n"));
    }

    #[test]
    fn text_neutralizes_control_characters_but_keeps_layout() {
        let mut odd = memory("odd", "line one\n\tindented\u{1b}[31m red\r\n");
        odd.description = Some("first\nsecond".to_string());
        let rendered = render_text(&[odd]);

        assert!(!rendered.contains('\u{1b}'));
        assert!(!rendered.contains('\r'));
        assert!(rendered.contains("description: first second\n"));
        assert!(rendered.contains("line one\n\tindented [31m red"));
    }
}
