use mem_core::similarity::{DUPLICATE_THRESHOLD, DuplicateDetector};

use super::*;

/// How many lexical candidates are compared with the new content.
const CANDIDATE_POOL: usize = 25;

/// Active memories in `scope` whose wording is close enough to `content`
/// that saving it would likely duplicate them, most similar first.
pub(super) fn similar_candidates(
    app: &App,
    conn: &Connection,
    content: &str,
    scope: &str,
    limit: usize,
) -> Result<Vec<Value>> {
    // Restrict the lexical search to the target scope. Without it, memories
    // of other scopes can fill the pool and hide a duplicate in this one.
    let scopes = [scope];
    let ids = memory_index::search_ids(
        conn,
        &app.index_path,
        content,
        false,
        false,
        CANDIDATE_POOL,
        memory_index::SearchFilters {
            scopes: Some(&scopes),
            ..Default::default()
        },
        true,
    )?;
    let mut detector = DuplicateDetector::new()?;
    let fingerprint = detector.fingerprint(content);
    let mut candidates = Vec::new();
    for id in ids {
        let Some(memory) = memory_by_id(conn, &id)? else {
            continue;
        };
        if !memory_is_active(&memory) || memory.scope != scope {
            continue;
        }
        let existing = detector.fingerprint(memory.content.as_deref().unwrap_or_default());
        let score = fingerprint.similarity(&existing);
        if score >= DUPLICATE_THRESHOLD {
            candidates.push((score, memory));
        }
    }
    candidates.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .total_cmp(left_score)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
    candidates.truncate(limit);
    Ok(candidates
        .into_iter()
        .map(|(score, memory)| {
            json!({
                "id": memory.id,
                "name": memory.name,
                "content": memory.content,
                "score": score
            })
        })
        .collect())
}

/// The similarity at or above which a save is reported as `similar_found`.
pub(super) fn similarity_threshold() -> f64 {
    DUPLICATE_THRESHOLD
}
