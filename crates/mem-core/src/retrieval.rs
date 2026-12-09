//! Deterministic reranking of lexical search candidates.
//!
//! The index returns candidates ordered by BM25. This module combines that
//! lexical signal with provenance, confidence, scope, and recency into one
//! explainable score, so equally worded memories rank by how far they can be
//! trusted.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde::Serialize;

use crate::db::Memory;
use crate::index::TermAnalyzer;
use crate::util::{confidence_retrieval_weight, seconds_since, source_retrieval_weight};

/// Share of each signal in [`RetrievalScore::total`]; the shares sum to one.
pub const LEXICAL_WEIGHT: f64 = 0.72;
pub const SOURCE_TRUST_WEIGHT: f64 = 0.12;
pub const CONFIDENCE_WEIGHT: f64 = 0.08;
pub const SCOPE_SPECIFICITY_WEIGHT: f64 = 0.05;
pub const RECENCY_WEIGHT: f64 = 0.03;

/// Lexical evidence the index reported for one candidate.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LexicalMatch {
    /// Score relative to the best hit of the search, in `0..=1`.
    pub normalized: f64,
    /// BM25 score as returned; comparable only within one search.
    pub raw: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RetrievalScore {
    pub total: f64,
    /// Lexical score relative to the best returned candidate. The best
    /// candidate always scores `1.0`, even when it matches the query poorly;
    /// read `term_coverage` to judge absolute relevance.
    pub lexical: f64,
    /// Unnormalized BM25 score of this candidate.
    pub lexical_raw: f64,
    /// Share of the distinct query terms that occur in this memory, in
    /// `0..=1`. Present for plain text queries only: fuzzy and raw queries do
    /// not match term for term.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub term_coverage: Option<f64>,
    pub source_trust: f64,
    pub confidence: f64,
    pub scope_specificity: f64,
    pub recency: f64,
}

/// Scores every candidate. `scope_filter` is the scope set the search was
/// restricted to, or `None` for an unscoped search.
pub fn score_candidates(
    memories: &[Memory],
    lexical: &HashMap<String, LexicalMatch>,
    scope_filter: Option<&[&str]>,
) -> HashMap<String, RetrievalScore> {
    let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
    let max_lexical = memories
        .iter()
        .filter_map(|memory| lexical.get(&memory.id))
        .map(|matched| finite(matched.normalized))
        .fold(0.0_f64, f64::max);
    memories
        .iter()
        .map(|memory| {
            let matched = lexical.get(&memory.id).copied().unwrap_or_default();
            let lexical_score = if max_lexical > 0.0 {
                (finite(matched.normalized) / max_lexical).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let source_trust = source_retrieval_weight(&memory.source);
            let confidence = confidence_retrieval_weight(&memory.confidence);
            let scope_specificity = match scope_filter {
                Some(_) if memory.scope == "global" => 0.6,
                Some(scopes) if scopes.contains(&memory.scope.as_str()) => 1.0,
                Some(_) => 0.0,
                None => 0.5,
            };
            let recency = recency_score(&memory.updated_at);
            let total = lexical_score * LEXICAL_WEIGHT
                + source_trust * SOURCE_TRUST_WEIGHT
                + confidence * CONFIDENCE_WEIGHT
                + scope_specificity * SCOPE_SPECIFICITY_WEIGHT
                + recency * RECENCY_WEIGHT;
            (
                memory.id.clone(),
                RetrievalScore {
                    total: round_score(total),
                    lexical: round_score(lexical_score),
                    lexical_raw: round_score(finite(matched.raw)),
                    term_coverage: None,
                    source_trust: round_score(source_trust),
                    confidence: round_score(confidence),
                    scope_specificity: round_score(scope_specificity),
                    recency: round_score(recency),
                },
            )
        })
        .collect()
}

/// The distinct terms of one plain text query, for measuring how much of the
/// query a memory actually contains.
pub struct QueryTerms {
    analyzer: TermAnalyzer,
    terms: HashSet<String>,
}

impl QueryTerms {
    pub fn new(query: &str) -> Result<Self> {
        let mut analyzer = TermAnalyzer::new()?;
        let terms = analyzer.terms(query).into_iter().collect();
        Ok(Self { analyzer, terms })
    }

    /// Share of the query terms found in the memory's searchable text, or
    /// `None` when the query has no searchable term.
    pub fn coverage(&mut self, memory: &Memory) -> Option<f64> {
        if self.terms.is_empty() {
            return None;
        }
        let mut found: HashSet<String> = HashSet::new();
        for text in [
            Some(memory.name.as_str()),
            memory.description.as_deref(),
            memory.content.as_deref(),
            Some(memory.tags.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            for term in self.analyzer.terms(text) {
                if self.terms.contains(&term) {
                    found.insert(term);
                }
            }
            if found.len() == self.terms.len() {
                break;
            }
        }
        Some(round_score(found.len() as f64 / self.terms.len() as f64))
    }
}

fn recency_score(timestamp: &str) -> f64 {
    let Some(age_seconds) = seconds_since(timestamp) else {
        return 0.0;
    };
    let age_days = age_seconds.max(0) as f64 / 86_400.0;
    1.0 / (1.0 + age_days / 30.0)
}

fn round_score(score: f64) -> f64 {
    (score * 1_000_000.0).round() / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now;

    fn memory(id: &str, source: &str, confidence: &str, scope: &str, content: &str) -> Memory {
        Memory {
            id: id.to_string(),
            r#type: "reference".to_string(),
            name: id.to_string(),
            description: None,
            content: Some(content.to_string()),
            tags: "[]".to_string(),
            scope: scope.to_string(),
            source: source.to_string(),
            confidence: confidence.to_string(),
            protected: false,
            created_at: now(),
            updated_at: now(),
            expires_at: None,
            valid_until: None,
            superseded_by: None,
            version: 1,
            access_count: 0,
            last_accessed_at: None,
            origin: "direct".to_string(),
            origin_ref: None,
            user_confirmed_at: None,
        }
    }

    fn lexical(entries: &[(&str, f64, f64)]) -> HashMap<String, LexicalMatch> {
        entries
            .iter()
            .map(|(id, normalized, raw)| {
                (
                    (*id).to_string(),
                    LexicalMatch {
                        normalized: *normalized,
                        raw: *raw,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn weights_sum_to_one() {
        let sum = LEXICAL_WEIGHT
            + SOURCE_TRUST_WEIGHT
            + CONFIDENCE_WEIGHT
            + SCOPE_SPECIFICITY_WEIGHT
            + RECENCY_WEIGHT;
        assert!((sum - 1.0).abs() < 1e-12);
    }

    #[test]
    fn equal_lexical_matches_rank_by_trust_and_confidence() {
        let memories = [
            memory("trusted", "manual", "high", "global", "shared payload"),
            memory("retro", "weekly_retro", "low", "global", "shared payload"),
        ];
        let scores = score_candidates(
            &memories,
            &lexical(&[("trusted", 1.0, 3.5), ("retro", 1.0, 3.5)]),
            None,
        );

        assert!(scores["trusted"].total > scores["retro"].total);
        assert_eq!(scores["trusted"].lexical, 1.0);
        assert_eq!(scores["trusted"].lexical_raw, 3.5);
        assert_eq!(scores["trusted"].source_trust, 1.0);
        assert_eq!(scores["retro"].source_trust, 0.25);
        assert_eq!(scores["trusted"].confidence, 1.0);
        assert_eq!(scores["retro"].confidence, 0.2);
        assert_eq!(scores["trusted"].term_coverage, None);
    }

    #[test]
    fn lexical_is_renormalized_over_the_returned_candidates() {
        let memories = [
            memory("first", "agent", "medium", "global", "a"),
            memory("second", "agent", "medium", "global", "b"),
            memory("unmatched", "agent", "medium", "global", "c"),
        ];
        let scores = score_candidates(
            &memories,
            &lexical(&[
                ("first", 0.5, 2.0),
                ("second", 0.25, 1.0),
                ("absent", 1.0, 4.0),
            ]),
            None,
        );

        assert_eq!(scores["first"].lexical, 1.0);
        assert_eq!(scores["second"].lexical, 0.5);
        assert_eq!(scores["unmatched"].lexical, 0.0);
        assert_eq!(scores["unmatched"].lexical_raw, 0.0);
    }

    #[test]
    fn scope_specificity_prefers_the_requested_project_over_global() {
        let memories = [
            memory("project", "agent", "medium", "project:acme/app", "x"),
            memory("global", "agent", "medium", "global", "x"),
            memory("other", "agent", "medium", "project:acme/other", "x"),
        ];
        let lexical = lexical(&[
            ("project", 1.0, 1.0),
            ("global", 1.0, 1.0),
            ("other", 1.0, 1.0),
        ]);

        let scoped = score_candidates(&memories, &lexical, Some(&["global", "project:acme/app"]));
        assert_eq!(scoped["project"].scope_specificity, 1.0);
        assert_eq!(scoped["global"].scope_specificity, 0.6);
        assert_eq!(scoped["other"].scope_specificity, 0.0);

        let unscoped = score_candidates(&memories, &lexical, None);
        assert_eq!(unscoped["project"].scope_specificity, 0.5);
    }

    #[test]
    fn non_finite_lexical_scores_count_as_no_match() {
        let memories = [memory("odd", "agent", "medium", "global", "x")];
        let scores = score_candidates(
            &memories,
            &lexical(&[("odd", f64::NAN, f64::INFINITY)]),
            None,
        );

        assert_eq!(scores["odd"].lexical, 0.0);
        assert_eq!(scores["odd"].lexical_raw, 0.0);
        assert!(scores["odd"].total.is_finite());
    }

    #[test]
    fn coverage_counts_distinct_query_terms_in_any_searchable_field() {
        let mut terms = QueryTerms::new("Release CHECKLIST for Orion orion").expect("terms");
        let mut full = memory(
            "orion_release",
            "agent",
            "medium",
            "global",
            "the checklist for it",
        );
        full.description = Some("Release steps".to_string());
        let partial = memory("notes", "agent", "medium", "global", "a release note");
        let none = memory("other", "agent", "medium", "global", "unrelated text");

        assert_eq!(terms.coverage(&full), Some(1.0));
        assert_eq!(terms.coverage(&partial), Some(0.25));
        assert_eq!(terms.coverage(&none), Some(0.0));
    }

    #[test]
    fn coverage_is_absent_without_searchable_query_terms() {
        let mut terms = QueryTerms::new("!!! ...").expect("terms");
        let any = memory("any", "agent", "medium", "global", "text");

        assert_eq!(terms.coverage(&any), None);
    }
}
