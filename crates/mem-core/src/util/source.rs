use serde_json::{Value, json};

use crate::db::Memory;
use crate::vocabulary::{Confidence, Source};

/// How far one provenance source is trusted. [`source_trust_of`] is the only
/// place that orders sources; ranking, graph scoring, and the SQL used by
/// Prime all read it.
struct SourceTrust {
    /// Ordinal trust, higher wins. A lower-priority source cannot overwrite,
    /// supersede, or delete a memory written by a higher-priority one.
    priority: u8,
    /// Damping applied to a memory node when graph evidence is scored.
    graph_quality: f64,
    /// Confidence a new memory gets when the writer names none.
    default_confidence: Confidence,
}

/// The match is exhaustive, so a new source cannot be added without its trust.
fn source_trust_of(source: Source) -> SourceTrust {
    let (priority, graph_quality, default_confidence) = match source {
        Source::Manual => (4, 1.0, Confidence::High),
        Source::Agent => (3, 0.8, Confidence::Medium),
        Source::DailyRetro => (2, 0.6, Confidence::Low),
        Source::WeeklyRetro => (1, 0.5, Confidence::Low),
    };
    SourceTrust {
        priority,
        graph_quality,
        default_confidence,
    }
}

const UNKNOWN_SOURCE_PRIORITY: u8 = 2;
const UNKNOWN_SOURCE_GRAPH_QUALITY: f64 = 0.7;
const HIGHEST_SOURCE_PRIORITY: u8 = 4;

/// How much weight one stated confidence level carries.
struct ConfidenceLevel {
    /// Ordinal used to sort memories of equal source trust.
    rank: u8,
    /// Value of the confidence signal in the retrieval score.
    retrieval_weight: f64,
    /// Damping applied to a memory node when graph evidence is scored.
    graph_quality: f64,
}

/// The match is exhaustive, so a new level cannot be added without weights.
fn confidence_level_of(confidence: Confidence) -> ConfidenceLevel {
    let (rank, retrieval_weight, graph_quality) = match confidence {
        Confidence::High => (3, 1.0, 1.0),
        Confidence::Medium => (2, 0.6, 0.8),
        Confidence::Low => (1, 0.2, 0.6),
    };
    ConfidenceLevel {
        rank,
        retrieval_weight,
        graph_quality,
    }
}

const UNKNOWN_CONFIDENCE_RANK: u8 = 1;
const UNKNOWN_CONFIDENCE_GRAPH_QUALITY: f64 = 0.8;

fn source_trust(source: &str) -> Option<SourceTrust> {
    Source::parse(source).map(source_trust_of)
}

fn confidence_level(confidence: &str) -> Option<ConfidenceLevel> {
    Confidence::parse(confidence).map(confidence_level_of)
}

pub fn confidence_for_source(source: &str) -> &'static str {
    source_trust(source).map_or("medium", |trust| trust.default_confidence.as_str())
}

pub fn source_priority(source: &str) -> u8 {
    source_trust(source).map_or(UNKNOWN_SOURCE_PRIORITY, |trust| trust.priority)
}

/// Source trust as a `0..=1` retrieval signal.
pub fn source_retrieval_weight(source: &str) -> f64 {
    f64::from(source_priority(source)) / f64::from(HIGHEST_SOURCE_PRIORITY)
}

/// Confidence as a `0..=1` retrieval signal; an unrecognized level is `0`.
pub fn confidence_retrieval_weight(confidence: &str) -> f64 {
    confidence_level(confidence).map_or(0.0, |level| level.retrieval_weight)
}

/// Damping for graph evidence that passes through a memory with this
/// provenance. `None` stands for a node that records no value.
pub fn graph_quality_weight(source: Option<&str>, confidence: Option<&str>) -> f64 {
    let source_quality = source
        .and_then(source_trust)
        .map_or(UNKNOWN_SOURCE_GRAPH_QUALITY, |trust| trust.graph_quality);
    let confidence_quality = confidence
        .and_then(confidence_level)
        .map_or(UNKNOWN_CONFIDENCE_GRAPH_QUALITY, |level| {
            level.graph_quality
        });
    source_quality * confidence_quality
}

/// SQL `CASE` expression that yields [`source_priority`] for `column`.
pub(crate) fn source_priority_sql(column: &str) -> String {
    let arms = Source::ALL
        .iter()
        .map(|&source| {
            let priority = source_trust_of(source).priority;
            format!("WHEN '{source}' THEN {priority}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("CASE {column} {arms} ELSE {UNKNOWN_SOURCE_PRIORITY} END")
}

/// SQL `CASE` expression that yields the confidence rank for `column`.
pub(crate) fn confidence_rank_sql(column: &str) -> String {
    let arms = Confidence::ALL
        .iter()
        .map(|&confidence| {
            let rank = confidence_level_of(confidence).rank;
            format!("WHEN '{confidence}' THEN {rank}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("CASE {column} {arms} ELSE {UNKNOWN_CONFIDENCE_RANK} END")
}

pub fn version_conflict(memory: &Memory, expected_version: i64) -> Option<Value> {
    (memory.version != expected_version).then(|| {
        json!({
            "status": "version_conflict",
            "id": memory.id,
            "name": memory.name,
            "expected_version": expected_version,
            "actual_version": memory.version
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now;

    fn memory_with_version(version: i64) -> Memory {
        Memory {
            id: "id".to_string(),
            r#type: "feedback".to_string(),
            name: "name".to_string(),
            description: None,
            content: Some("content".to_string()),
            tags: "[]".to_string(),
            scope: "global".to_string(),
            source: "manual".to_string(),
            confidence: "high".to_string(),
            protected: true,
            created_at: now(),
            updated_at: now(),
            expires_at: None,
            valid_until: None,
            superseded_by: None,
            version,
            access_count: 0,
            last_accessed_at: None,
            origin: "direct".to_string(),
            origin_ref: None,
            user_confirmed_at: Some(now()),
        }
    }

    #[test]
    fn source_priority_orders_trust() {
        assert!(source_priority("manual") > source_priority("agent"));
        assert!(source_priority("agent") > source_priority("daily_retro"));
        assert!(source_priority("daily_retro") > source_priority("weekly_retro"));
        assert_eq!(source_priority("unknown"), source_priority("daily_retro"));
    }

    #[test]
    fn every_trust_view_follows_the_same_source_order() {
        let sources = ["manual", "agent", "daily_retro", "weekly_retro"];
        for pair in sources.windows(2) {
            let (higher, lower) = (pair[0], pair[1]);
            assert!(source_priority(higher) > source_priority(lower));
            assert!(source_retrieval_weight(higher) > source_retrieval_weight(lower));
            assert!(
                graph_quality_weight(Some(higher), Some("high"))
                    > graph_quality_weight(Some(lower), Some("high"))
            );
        }
        assert_eq!(source_retrieval_weight("manual"), 1.0);
        assert_eq!(source_retrieval_weight("weekly_retro"), 0.25);
        assert_eq!(confidence_for_source("manual"), "high");
        assert_eq!(confidence_for_source("agent"), "medium");
        assert_eq!(confidence_for_source("daily_retro"), "low");
        assert_eq!(confidence_for_source("weekly_retro"), "low");
        assert_eq!(confidence_for_source("unknown"), "medium");
        let highest = Source::ALL
            .iter()
            .map(|&source| source_trust_of(source).priority)
            .max();
        assert_eq!(highest, Some(HIGHEST_SOURCE_PRIORITY));
    }

    #[test]
    fn confidence_views_follow_the_same_order() {
        assert_eq!(confidence_retrieval_weight("high"), 1.0);
        assert_eq!(confidence_retrieval_weight("medium"), 0.6);
        assert_eq!(confidence_retrieval_weight("low"), 0.2);
        assert_eq!(confidence_retrieval_weight("unknown"), 0.0);
        assert!(
            graph_quality_weight(Some("agent"), Some("high"))
                > graph_quality_weight(Some("agent"), Some("medium"))
        );
        assert!(
            graph_quality_weight(Some("agent"), Some("medium"))
                > graph_quality_weight(Some("agent"), Some("low"))
        );
        // A node without provenance metadata keeps the neutral damping.
        assert!((graph_quality_weight(None, None) - 0.56).abs() < 1e-12);
        assert!((graph_quality_weight(Some("manual"), Some("high")) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn sql_expressions_mirror_the_rust_tables() {
        assert_eq!(
            source_priority_sql("source"),
            "CASE source WHEN 'manual' THEN 4 WHEN 'agent' THEN 3 WHEN 'daily_retro' THEN 2 \
             WHEN 'weekly_retro' THEN 1 ELSE 2 END"
        );
        assert_eq!(
            confidence_rank_sql("confidence"),
            "CASE confidence WHEN 'high' THEN 3 WHEN 'medium' THEN 2 WHEN 'low' THEN 1 ELSE 1 END"
        );
    }

    #[test]
    fn version_conflict_reports_mismatch() {
        let memory = memory_with_version(3);
        assert!(version_conflict(&memory, 3).is_none());
        let conflict = version_conflict(&memory, 2).expect("conflict");
        assert_eq!(conflict["status"], "version_conflict");
        assert_eq!(conflict["actual_version"], 3);
    }
}
