use std::collections::HashMap;

use mem_core::retrieval::{LexicalMatch, QueryTerms, RetrievalScore, score_candidates};

use super::*;

const QUERY_CANDIDATE_FLOOR: usize = 200;
const QUERY_CANDIDATE_MULTIPLIER: usize = 10;
const QUERY_CANDIDATE_MAX_CONFIG: usize = 100_000;

#[derive(Serialize)]
struct ExplainedMemory<'a> {
    #[serde(flatten)]
    memory: &'a Memory,
    retrieval_score: &'a RetrievalScore,
}

pub(crate) fn cmd_query(app: &App, args: QueryArgs) -> Result<()> {
    app.require_schema()?;
    if args
        .query
        .as_deref()
        .is_some_and(|query| query.chars().count() > 1_000)
    {
        return Err(mem_core::error::usage(
            "query cannot exceed 1000 characters",
        ));
    }
    let writes_store = (args.touch && !args.no_touch) || args.repair_index;
    let conn = if writes_store {
        app.conn()?
    } else {
        app.read_conn()?
    };
    let limit = args
        .limit
        .or_else(|| app.config.query_default_limit())
        .unwrap_or(DEFAULT_LIMIT);
    let candidate_hard_limit = app.config.query_candidate_limit();
    if args.query.is_some() {
        if !(QUERY_CANDIDATE_FLOOR..=QUERY_CANDIDATE_MAX_CONFIG).contains(&candidate_hard_limit) {
            return Err(mem_core::error::usage(format!(
                "query candidate_limit must be between {QUERY_CANDIDATE_FLOOR} and {QUERY_CANDIDATE_MAX_CONFIG}"
            )));
        }
        if limit > candidate_hard_limit {
            return Err(mem_core::error::usage(format!(
                "query --limit cannot exceed {candidate_hard_limit}"
            )));
        }
    }
    let scope = args
        .scope
        .as_deref()
        .or_else(|| app.config.query_default_scope());
    let detected_scopes = if scope == Some("auto") {
        Some(scope::detect_scope_set()?)
    } else {
        None
    };
    let scope_filter = match scope {
        Some("auto") => detected_scopes
            .as_ref()
            .map(|scopes| scopes.iter().map(String::as_str).collect::<Vec<_>>()),
        Some("all") | None => None,
        Some(value) => {
            scope::validate_scope(value)?;
            Some(vec!["global", value])
        }
    };

    let (mut memories, lexical_scores) = if let Some(query) = args.query.as_deref() {
        bounded_search_candidates(
            app,
            &conn,
            &args,
            query,
            limit,
            candidate_hard_limit,
            scope_filter.as_deref(),
        )?
    } else {
        // Without text the final order is known here, so only the rows
        // that will be shown are read.
        let order = match args.sort {
            SortMode::AccessCount => mem_core::db::MemoryListOrder::MostAccessed,
            SortMode::Relevance | SortMode::Time => mem_core::db::MemoryListOrder::Newest,
        };
        (
            mem_core::db::list_memories_filtered(
                &conn,
                &mem_core::db::MemoryListFilter {
                    include_superseded: args.include_superseded,
                    memory_type: args.r#type.as_deref(),
                    tag: args.tags.as_deref(),
                    scopes: scope_filter.as_deref(),
                    expired: args.expired,
                    order,
                    limit: Some(limit),
                },
            )?,
            HashMap::new(),
        )
    };

    let mut retrieval_scores = if args.query.is_some() {
        score_candidates(&memories, &lexical_scores, scope_filter.as_deref())
    } else {
        HashMap::new()
    };
    match args.sort {
        SortMode::Relevance if args.query.is_some() => memories.sort_by(|left, right| {
            let left_score = retrieval_scores
                .get(&left.id)
                .map(|score| score.total)
                .unwrap_or_default();
            let right_score = retrieval_scores
                .get(&right.id)
                .map(|score| score.total)
                .unwrap_or_default();
            right_score
                .total_cmp(&left_score)
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.id.cmp(&right.id))
        }),
        SortMode::Relevance => {}
        SortMode::Time => memories.sort_by(|a, b| b.created_at.cmp(&a.created_at)),
        SortMode::AccessCount => {
            memories.sort_by_key(|memory| std::cmp::Reverse(memory.access_count))
        }
    }
    memories.truncate(limit);

    // Access is recorded only when asked. It is telemetry that no derived view
    // reads, so the index stays current.
    if args.touch && !args.no_touch && !memories.is_empty() {
        let ids = memories.iter().map(|m| m.id.as_str()).collect::<Vec<_>>();
        mem_core::memory_domain::record_access(&conn, &ids, &now())?;
    }

    if args.explain_score {
        if args.query.is_none() {
            return Err(mem_core::error::usage(
                "--explain-score requires a search query",
            ));
        }
        if !matches!(args.format, OutputFormat::Json) {
            return Err(mem_core::error::usage(
                "--explain-score requires --format json",
            ));
        }
        // Coverage compares terms one to one, which fuzzy and raw queries
        // do not do, so it is reported for plain text queries only.
        if let Some(query) = args.query.as_deref()
            && !args.fuzzy
            && !args.raw_query
        {
            let mut query_terms = QueryTerms::new(query)?;
            for memory in &memories {
                if let Some(score) = retrieval_scores.get_mut(&memory.id) {
                    score.term_coverage = query_terms.coverage(memory);
                }
            }
        }
        let explained = memories
            .iter()
            .filter_map(|memory| {
                retrieval_scores
                    .get(&memory.id)
                    .map(|score| ExplainedMemory {
                        memory,
                        retrieval_score: score,
                    })
            })
            .collect::<Vec<_>>();
        print_json_pretty(&explained)?;
        return Ok(());
    }

    match args.format {
        OutputFormat::Json => print_json_pretty(&memories)?,
        OutputFormat::Table => print_text(render_memory_table(&memories))?,
        OutputFormat::Compact => print_text(render_memory_compact(&memories))?,
    }
    Ok(())
}

fn bounded_search_candidates(
    app: &App,
    conn: &Connection,
    args: &QueryArgs,
    query: &str,
    result_limit: usize,
    candidate_hard_limit: usize,
    scope_filter: Option<&[&str]>,
) -> Result<(Vec<Memory>, HashMap<String, LexicalMatch>)> {
    if result_limit == 0 {
        return Ok((Vec::new(), HashMap::new()));
    }
    let store_count = memory_count(conn)?;
    let maximum = store_count.min(candidate_hard_limit);
    if maximum == 0 {
        return Ok((Vec::new(), HashMap::new()));
    }
    let lifecycle = if args.expired {
        memory_index::SearchLifecycle::Expired
    } else if args.include_superseded {
        memory_index::SearchLifecycle::IncludeSuperseded
    } else {
        memory_index::SearchLifecycle::Active
    };
    let filters = memory_index::SearchFilters {
        memory_type: args.r#type.as_deref(),
        scopes: scope_filter,
        tag: args.tags.as_deref(),
        lifecycle,
    };
    let mut candidate_limit = initial_candidate_limit(result_limit, maximum);

    loop {
        let hits = memory_index::search_hits(
            conn,
            &app.index_path,
            query,
            args.fuzzy,
            args.raw_query,
            candidate_limit,
            filters,
            args.repair_index,
        )?;
        let ids = hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>();
        let lexical_scores = hits
            .iter()
            .map(|hit| {
                (
                    hit.id.clone(),
                    LexicalMatch {
                        normalized: hit.score,
                        raw: hit.raw_score,
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let mut by_id = memories_by_ids(conn, &ids)?;
        let mut rows = ids
            .iter()
            .filter_map(|id| by_id.remove(id))
            .collect::<Vec<_>>();
        // The index owns these filters; retain the SQLite check as a defense
        // against a timestamp boundary or an index becoming stale mid-query.
        rows.retain(|memory| passes_filters(memory, args, scope_filter));

        let exhausted = hits.len() < candidate_limit;
        if rows.len() >= result_limit || exhausted || candidate_limit >= maximum {
            return Ok((rows, lexical_scores));
        }
        candidate_limit = candidate_limit.saturating_mul(2).min(maximum);
    }
}

fn initial_candidate_limit(result_limit: usize, maximum: usize) -> usize {
    result_limit
        .saturating_mul(QUERY_CANDIDATE_MULTIPLIER)
        .max(QUERY_CANDIDATE_FLOOR)
        .min(maximum)
}

fn passes_filters(
    memory: &mem_core::db::Memory,
    args: &QueryArgs,
    scope_filter: Option<&[&str]>,
) -> bool {
    if args.expired {
        if !is_expired(memory.expires_at.as_deref()) || memory.valid_until.is_some() {
            return false;
        }
    } else {
        if is_expired(memory.expires_at.as_deref()) {
            return false;
        }
        if !args.include_superseded && memory.valid_until.is_some() {
            return false;
        }
    }
    if let Some(want_type) = &args.r#type
        && &memory.r#type != want_type
    {
        return false;
    }
    if let Some(tag) = &args.tags
        && !memory_has_tag(&memory.tags, tag)
    {
        return false;
    }
    if let Some(scopes) = scope_filter
        && !scopes.contains(&memory.scope.as_str())
    {
        return false;
    }
    true
}

fn render_memory_table(memories: &[mem_core::db::Memory]) -> String {
    let rows = memories
        .iter()
        .map(|memory| {
            vec![
                truncate_text(&memory.id, 28),
                truncate_text(&memory.name, 28),
                memory.r#type.clone(),
                truncate_text(&memory.scope, 32),
                memory.confidence.clone(),
                truncate_text(&tags_text(&memory.tags), 36),
                memory.access_count.to_string(),
                truncate_text(&memory.updated_at, 20),
            ]
        })
        .collect::<Vec<_>>();
    render_table(
        &[
            "id",
            "name",
            "type",
            "scope",
            "confidence",
            "tags",
            "access",
            "updated",
        ],
        &rows,
    )
}

fn render_memory_compact(memories: &[mem_core::db::Memory]) -> String {
    let mut output = String::new();
    for memory in memories {
        let tags = truncate_text(&tags_text(&memory.tags), 160);
        let suffix = if tags.is_empty() {
            String::new()
        } else {
            format!(" tags={tags}")
        };
        output.push_str(&format!(
            "{} [{}] scope={} confidence={}{}",
            memory.name, memory.r#type, memory.scope, memory.confidence, suffix
        ));
        output.push('\n');
        if let Some(description) = memory.description.as_deref()
            && !description.trim().is_empty()
        {
            output.push_str(&format!("  {}\n", truncate_text(description, 120)));
        }
        if let Some(content) = memory.content.as_deref()
            && !content.trim().is_empty()
        {
            output.push_str(&format!("  {}\n", truncate_text(content, 160)));
        }
    }
    output
}

fn tags_text(tags: &str) -> String {
    parse_string_array(tags)
        .map(|tags| tags.join(","))
        .unwrap_or_else(|_| tags.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_limit_is_bounded_and_overfetches_small_results() {
        assert_eq!(initial_candidate_limit(1, 50_000), QUERY_CANDIDATE_FLOOR);
        assert_eq!(initial_candidate_limit(50, 50_000), 500);
        assert_eq!(
            initial_candidate_limit(
                mem_core::config::DEFAULT_QUERY_CANDIDATE_LIMIT,
                mem_core::config::DEFAULT_QUERY_CANDIDATE_LIMIT,
            ),
            mem_core::config::DEFAULT_QUERY_CANDIDATE_LIMIT
        );
        assert_eq!(initial_candidate_limit(50, 73), 73);
    }
}
