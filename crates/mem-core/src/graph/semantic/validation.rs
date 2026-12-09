//! What makes a semantic edge acceptable, and when it needs review.
//!
//! `mem graph ingest` and `mem merge` both apply these rules, so one edge gets
//! the same answer either way. Each caller keeps only what differs by
//! context: how endpoints resolve, and how a conflict with a stored edge is
//! settled and written.

use super::*;

pub(super) const MAX_EVIDENCE_CHARS: usize = 20_000;
pub(super) const MAX_RATIONALE_CHARS: usize = 10_000;
pub(super) const MAX_SOURCE_SPANS_BYTES: usize = 100_000;
pub(super) const MAX_TAGS: usize = 100;
const CONFIDENCES: &[&str] = &["EXTRACTED", "INFERRED", "AMBIGUOUS"];

/// The fields of one semantic edge, as given and then as checked.
#[derive(Debug, Clone)]
pub(super) struct EdgeFields {
    /// The edge id; `None` lets ingest derive one from the content.
    pub(super) id: Option<String>,
    pub(super) source: String,
    pub(super) target: String,
    pub(super) relation: String,
    pub(super) confidence: String,
    pub(super) evidence: String,
    pub(super) rationale: Option<String>,
    pub(super) source_spans: Value,
    pub(super) tags: Value,
    pub(super) valid_until: Option<String>,
}

impl EdgeFields {
    /// The fields with every secret-like value redacted.
    ///
    /// Without `allow_redaction`, a secret anywhere stops the whole operation
    /// with `safety_violation`, as it does for a memory. This runs before
    /// [`Self::validate`], whose reasons may quote a field.
    pub(super) fn redact_secrets(self, allow_redaction: bool) -> Result<Self> {
        let text = |value: &str, field: &str| sanitize_secret_field(value, field, allow_redaction);
        Ok(Self {
            id: self
                .id
                .map(|id| text(&id, "semantic edge id"))
                .transpose()?,
            source: text(&self.source, "semantic edge source")?,
            target: text(&self.target, "semantic edge target")?,
            relation: text(&self.relation, "semantic edge relation")?,
            confidence: text(&self.confidence, "semantic edge confidence")?,
            evidence: text(&self.evidence, "semantic edge evidence")?,
            rationale: self
                .rationale
                .map(|rationale| text(&rationale, "semantic edge rationale"))
                .transpose()?,
            source_spans: sanitize_secret_json(
                &self.source_spans,
                "semantic edge source_spans",
                allow_redaction,
            )?,
            tags: sanitize_secret_json(&self.tags, "semantic edge tags", allow_redaction)?,
            valid_until: self
                .valid_until
                .map(|valid_until| text(&valid_until, "semantic edge valid_until"))
                .transpose()?,
        })
    }

    /// Checks every field rule and puts the fields in stored form. The error
    /// is why the edge cannot be accepted; it rejects only this edge.
    pub(super) fn validate(&mut self) -> std::result::Result<(), String> {
        for (side, endpoint) in [("source", &self.source), ("target", &self.target)] {
            if endpoint.trim().is_empty() {
                return Err(format!("{side} endpoint is required"));
            }
            if endpoint.starts_with("concept:") {
                validate_concept_node_id(endpoint)?;
            }
        }
        if !SEMANTIC_RELATIONS.contains(&self.relation.as_str()) {
            return Err(format!("relation is not allowlisted: {}", self.relation));
        }
        if !CONFIDENCES.contains(&self.confidence.as_str()) {
            return Err(format!("invalid confidence: {}", self.confidence));
        }
        if self.evidence.trim().is_empty() {
            return Err("evidence is required".to_string());
        }
        if self.evidence.chars().count() > MAX_EVIDENCE_CHARS {
            return Err(format!("evidence exceeds {MAX_EVIDENCE_CHARS} characters"));
        }
        if self
            .rationale
            .as_deref()
            .is_some_and(|rationale| rationale.chars().count() > MAX_RATIONALE_CHARS)
        {
            return Err(format!(
                "rationale exceeds {MAX_RATIONALE_CHARS} characters"
            ));
        }
        match &self.source_spans {
            Value::Null => self.source_spans = json!([]),
            Value::Array(_) => {}
            _ => return Err("source_spans must be an array".to_string()),
        }
        if self.source_spans.to_string().len() > MAX_SOURCE_SPANS_BYTES {
            return Err(format!(
                "source_spans exceeds {MAX_SOURCE_SPANS_BYTES} bytes"
            ));
        }
        match &self.tags {
            Value::Null => self.tags = json!([]),
            Value::Array(tags) if tags.iter().all(Value::is_string) => {
                if tags.len() > MAX_TAGS {
                    return Err(format!("tags cannot exceed {MAX_TAGS} entries"));
                }
            }
            Value::Array(_) => return Err("tags must be an array of strings".to_string()),
            _ => return Err("tags must be an array".to_string()),
        }
        if let Some(valid_until) = self.valid_until.as_deref() {
            self.valid_until = Some(
                normalize_rfc3339(valid_until)
                    .map_err(|error| format!("invalid valid_until: {error}"))?,
            );
        }
        if let Some(id) = self.id.as_deref() {
            self.id = Some(validate_semantic_edge_id(id)?);
        }
        Ok(())
    }
}

/// Whether an edge has to wait in review before traversal uses it: it is
/// uncertain and nobody accepted it, or it joins two projects and no person
/// vouched for it. `accepted` is true for an edge a review already made
/// active in the store it comes from.
pub(super) fn requires_review(
    confidence: &str,
    source: &str,
    cross_scope: bool,
    accepted: bool,
) -> bool {
    (confidence == "AMBIGUOUS" && !accepted) || (cross_scope && source != "manual")
}

/// Whether an edge claims `manual` trust without the user's confirmation.
/// Ingest rejects such an edge, because its caller makes the claim now;
/// merge keeps it at `agent` trust, as it does for a memory, because the
/// claim was stored without proof.
pub(super) fn unattested_manual(source: &str, confirmed: bool) -> bool {
    source == "manual" && !confirmed
}

/// Whether an edge from `incoming` must not replace one from `existing`.
pub(super) fn lower_trust(incoming: &str, existing: &str) -> bool {
    source_priority(incoming) < source_priority(existing)
}
