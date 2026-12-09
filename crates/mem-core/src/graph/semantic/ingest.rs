//! Semantic-edge ingest validation and trust handling.

use super::*;
use crate::error;

pub fn ingest_semantic_edges(
    conn: &Connection,
    payload: Value,
    options: GraphIngestOptions,
) -> Result<GraphIngestReport> {
    let payload: SemanticEdgePayload = serde_json::from_value(payload)
        .map_err(|source| error::usage(format!("parse semantic edge payload: {source}")))?;
    if payload.schema_version != GRAPH_SCHEMA_VERSION {
        return Err(error::compatibility(format!(
            "unsupported semantic edge schema_version {}; expected {}",
            payload.schema_version, GRAPH_SCHEMA_VERSION
        )));
    }
    if payload.edges.len() > 1_000 {
        return Err(error::usage(
            "semantic edge payload cannot exceed 1000 edges",
        ));
    }
    let inputs = payload.edges;

    with_transaction(conn, |conn| {
        let mut report = GraphIngestReport {
            status: "ingested".to_string(),
            total: inputs.len(),
            inserted: 0,
            updated: 0,
            unchanged: 0,
            rejected: 0,
            pending: 0,
            results: Vec::new(),
        };

        for (index, input) in inputs.iter().enumerate() {
            let result = ingest_one_semantic_edge(conn, index, input, &options)?;
            match result.status.as_str() {
                "inserted" => report.inserted += 1,
                "updated" => report.updated += 1,
                "unchanged" => report.unchanged += 1,
                "rejected" => report.rejected += 1,
                _ => {}
            }
            if result.edge_status.as_deref() == Some("pending") {
                report.pending += 1;
            }
            report.results.push(result);
        }
        Ok(report)
    })
}
fn ingest_one_semantic_edge(
    conn: &Connection,
    index: usize,
    input: &SemanticEdgeInput,
    options: &GraphIngestOptions,
) -> Result<GraphIngestResult> {
    let mut edge = EdgeFields {
        id: input.id.clone().filter(|id| !id.trim().is_empty()),
        source: input.source.clone(),
        target: input.target.clone(),
        relation: input.relation.clone(),
        confidence: input.confidence.clone(),
        evidence: input.evidence.trim().to_string(),
        rationale: input.rationale.clone(),
        source_spans: input.source_spans.clone(),
        tags: input.tags.clone(),
        valid_until: input.valid_until.clone(),
    }
    .redact_secrets(options.allow_secret_redaction)?;
    if let Err(reason) = edge.validate() {
        return Ok(rejection(index, &edge, reason));
    }
    if unattested_manual(&options.source, options.user_confirmed) {
        let reason = "source=manual requires explicit user confirmation".to_string();
        return Ok(rejection(index, &edge, reason));
    }
    let Some(source_ref) = normalize_endpoint_for_ingest(conn, &edge.source)? else {
        let reason = format!("unknown source endpoint: {}", edge.source);
        return Ok(rejection(index, &edge, reason));
    };
    let Some(target_ref) = normalize_endpoint_for_ingest(conn, &edge.target)? else {
        let reason = format!("unknown target endpoint: {}", edge.target);
        return Ok(rejection(index, &edge, reason));
    };
    let endpoints = (source_ref.as_str(), target_ref.as_str());
    let result =
        |status: &str, id: String, reason: Option<String>, edge_status: &str| GraphIngestResult {
            index,
            status: status.to_string(),
            id: Some(id),
            reason,
            source: Some(endpoints.0.to_string()),
            target: Some(endpoints.1.to_string()),
            relation: Some(edge.relation.clone()),
            confidence: Some(edge.confidence.clone()),
            edge_status: Some(edge_status.to_string()),
        };

    let cross_scope = semantic_edge_crosses_project_scopes(conn, &source_ref, &target_ref)?;
    let mut edge_status = if requires_review(&edge.confidence, &options.source, cross_scope, false)
        || (edge.confidence == "INFERRED" && options.pending_inferred)
    {
        "pending"
    } else {
        "active"
    };

    let id = match edge.id.clone() {
        Some(id) => id,
        None => format!(
            "sem_{}",
            stable_hash_hex(&format!(
                "{}\0{}\0{}\0{}",
                source_ref, target_ref, edge.relation, edge.evidence
            ))
        ),
    };

    let existing_by_id = semantic_edge_by_id(conn, &id)?;
    let user_confirmed_at = if options.source == "manual" {
        existing_by_id
            .as_ref()
            .and_then(|existing| existing.user_confirmed_at.clone())
            .or_else(|| Some(now()))
    } else {
        None
    };
    if let Some(existing) = existing_by_id.as_ref()
        && lower_trust(&options.source, &existing.source)
    {
        return Ok(result(
            "rejected",
            id,
            Some("lower_trust_source_cannot_overwrite".to_string()),
            edge_status,
        ));
    }

    if existing_by_id.is_none()
        && let Some(existing_id) = identical_semantic_edge_id(
            conn,
            &source_ref,
            &target_ref,
            &edge.relation,
            &edge.confidence,
            edge_status,
            &edge.evidence,
            edge.valid_until.as_deref(),
        )?
    {
        return Ok(result("unchanged", existing_id, None, edge_status));
    }

    let logical_conflict = if existing_by_id.is_none() {
        semantic_edge_by_logical_key(conn, &source_ref, &target_ref, &edge.relation)?
    } else {
        None
    };
    if let Some(existing) = logical_conflict.as_ref() {
        if lower_trust(&options.source, &existing.source) {
            return Ok(result(
                "rejected",
                id,
                Some("lower_trust_source_cannot_override_logical_edge".to_string()),
                "pending",
            ));
        }
        edge_status = "pending";
    }
    let conflict_reason = logical_conflict
        .as_ref()
        .map(|_| "logical_edge_conflict_pending_review".to_string());

    let previous_ambiguity_id = existing_by_id
        .as_ref()
        .and_then(|existing| existing.ambiguity_id);
    let ambiguity_id = if edge_status == "pending" {
        Some(ensure_pending_edge_ambiguity(
            conn,
            &edge,
            &source_ref,
            &target_ref,
            previous_ambiguity_id,
            logical_conflict.as_ref().map(|edge| edge.id.as_str()),
            cross_scope,
        )?)
    } else {
        if let Some(ambiguity_id) = previous_ambiguity_id {
            resolve_ambiguity_record(
                conn,
                ambiguity_id,
                &json!({
                    "status": "resolved",
                    "graph_edge_id": id,
                    "edge_status": edge_status,
                    "reason": "semantic edge was reclassified during ingest",
                }),
            )?;
        }
        previous_ambiguity_id
    };

    let values = params![
        source_ref,
        target_ref,
        edge.relation,
        edge.confidence,
        edge_status,
        edge.evidence,
        edge.rationale,
        edge.source_spans.to_string(),
        edge.tags.to_string(),
        generated_by_for_source(&options.source),
        options.source,
        user_confirmed_at,
        edge.valid_until,
        ambiguity_id,
        id,
    ];
    if existing_by_id.is_some() {
        let changed = conn.execute(
            "UPDATE graph_semantic_edges
             SET source_ref = ?1, target_ref = ?2, relation = ?3, confidence = ?4,
                 status = ?5, evidence = ?6, rationale = ?7, source_spans = ?8,
                 tags = ?9, generated_by = ?10, source = ?11, user_confirmed_at = ?12,
                 valid_until = ?13, ambiguity_id = ?14, updated_at = CURRENT_TIMESTAMP,
                 version = version + 1
             WHERE id = ?15
               AND NOT (source_ref = ?1 AND target_ref = ?2 AND relation = ?3
                        AND confidence = ?4 AND status = ?5 AND evidence = ?6
                        AND COALESCE(rationale, '') = COALESCE(?7, '')
                        AND source_spans = ?8 AND tags = ?9
                        AND generated_by = ?10 AND source = ?11
                        AND COALESCE(user_confirmed_at, '') = COALESCE(?12, '')
                        AND COALESCE(valid_until, '') = COALESCE(?13, '')
                        AND COALESCE(ambiguity_id, -1) = COALESCE(?14, -1))",
            values,
        )?;
        if changed > 0 {
            log_semantic_edge_revision(conn, &id, "update")?;
        }
        let status = if changed == 0 { "unchanged" } else { "updated" };
        return Ok(result(status, id, conflict_reason, edge_status));
    }

    conn.execute(
        "INSERT INTO graph_semantic_edges
         (source_ref, target_ref, relation, confidence, status, evidence,
          rationale, source_spans, tags, generated_by, source, user_confirmed_at,
          valid_until, ambiguity_id, id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        values,
    )?;
    log_semantic_edge_revision(conn, &id, "ingest")?;
    Ok(result("inserted", id, conflict_reason, edge_status))
}

/// The result for an edge rejected before its endpoints resolved.
fn rejection(index: usize, edge: &EdgeFields, reason: String) -> GraphIngestResult {
    GraphIngestResult {
        index,
        status: "rejected".to_string(),
        id: edge.id.clone(),
        reason: Some(reason),
        source: Some(edge.source.clone()),
        target: Some(edge.target.clone()),
        relation: Some(edge.relation.clone()),
        confidence: Some(edge.confidence.clone()),
        edge_status: None,
    }
}

fn normalize_endpoint_for_ingest(conn: &Connection, reference: &str) -> Result<Option<String>> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Ok(None);
    }
    if reference.starts_with("concept:") {
        return validate_concept_node_id(reference)
            .map(Some)
            .map_err(error::usage);
    }
    if node_by_id(conn, reference)?.is_some() {
        return Ok(Some(reference.to_string()));
    }
    if reference.starts_with("artifacts/") {
        let artifact_id = artifact_node_id(reference);
        return Ok(node_by_id(conn, &artifact_id)?.map(|_| artifact_id));
    }
    if let Some(memory_ref) = reference.strip_prefix("memory:") {
        if let Some(memory) = memory_by_id(conn, memory_ref)? {
            return Ok(Some(memory_node_id(&memory.id)));
        }
        if let Some(memory) = memory_by_name(conn, memory_ref)? {
            return Ok(Some(memory_node_id(&memory.id)));
        }
        return Ok(None);
    }
    if let Some(memory) = memory_by_id(conn, reference)? {
        return Ok(Some(memory_node_id(&memory.id)));
    }
    if let Some(memory) = memory_by_name(conn, reference)? {
        return Ok(Some(memory_node_id(&memory.id)));
    }
    Ok(None)
}

pub(super) fn validate_concept_node_id(reference: &str) -> std::result::Result<String, String> {
    let Some(label) = reference.strip_prefix("concept:") else {
        return Err("concept endpoint must start with concept:".to_string());
    };
    if label.is_empty() {
        return Err("concept endpoint requires a label".to_string());
    }
    if label.len() > 128 {
        return Err("concept endpoint cannot exceed 128 bytes".to_string());
    }
    if label
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '-' | ':'))
    {
        Ok(reference.to_string())
    } else {
        Err(format!(
            "unsafe concept endpoint {reference}; use lowercase snake_case"
        ))
    }
}
