//! Idempotent semantic-edge merge and conflict handling.

use super::*;

/// The most rejected edges a merge report lists by id.
const MAX_LISTED_REJECTIONS: usize = 100;

/// Whether two versions of an edge say the same thing: everything a review
/// or an ingest writes. Timestamps, the version counter, and the ambiguity
/// that tracks a pending edge are left out.
fn same_edge(left: &GraphSemanticEdgeRow, right: &GraphSemanticEdgeRow) -> bool {
    left.source_ref == right.source_ref
        && left.target_ref == right.target_ref
        && left.relation == right.relation
        && left.confidence == right.confidence
        && left.status == right.status
        && left.evidence == right.evidence
        && left.rationale == right.rationale
        && left.source_spans == right.source_spans
        && left.tags == right.tags
        && left.source == right.source
        && left.valid_until == right.valid_until
}

/// The semantic edges of `conn` by id, for a store both sides of a merge
/// descend from. A store without the table has none.
pub fn semantic_edges_by_id(conn: &Connection) -> Result<HashMap<String, GraphSemanticEdgeRow>> {
    if !table_exists(conn, "graph_semantic_edges")? {
        return Ok(HashMap::new());
    }
    Ok(load_semantic_edges(conn)?
        .into_iter()
        .map(|edge| (edge.id.clone(), edge))
        .collect())
}

/// Bring the edge `local` to the state `incoming` has in the other store,
/// which alone changed it since the base. The edge takes that store's
/// version and times, and no revision is logged here: the revisions that
/// store logged for the change arrive with its revision log.
fn fast_forward_semantic_edge(
    conn: &Connection,
    local: &GraphSemanticEdgeRow,
    source_ref: &str,
    target_ref: &str,
    incoming: &GraphSemanticEdgeRow,
    status: &str,
    ambiguity_id: Option<i64>,
) -> Result<()> {
    conn.execute(
        "UPDATE graph_semantic_edges
         SET source_ref = ?1, target_ref = ?2, relation = ?3, confidence = ?4,
             status = ?5, evidence = ?6, rationale = ?7, source_spans = ?8,
             tags = ?9, generated_by = ?10, source = ?11, user_confirmed_at = ?12,
             valid_until = ?13, ambiguity_id = ?14, updated_at = ?15, version = ?16
         WHERE id = ?17",
        params![
            source_ref,
            target_ref,
            incoming.relation,
            incoming.confidence,
            status,
            incoming.evidence,
            incoming.rationale,
            incoming.source_spans.to_string(),
            incoming.tags.to_string(),
            incoming.generated_by,
            incoming.source,
            incoming.user_confirmed_at,
            incoming.valid_until,
            ambiguity_id,
            incoming.updated_at,
            incoming.version.max(local.version),
            local.id,
        ],
    )?;
    Ok(())
}

/// Merge the semantic edges of `incoming` into `conn`. `base` holds the
/// edges of the store both descend from, when there is one: an edge that
/// only the other store changed since then, as by a review, takes its state
/// here, and one that only this store changed stays as it is.
#[allow(clippy::too_many_arguments)]
pub fn merge_semantic_edges(
    conn: &Connection,
    incoming: &Connection,
    base: Option<&HashMap<String, GraphSemanticEdgeRow>>,
    memory_id_map: &HashMap<String, String>,
    ambiguity_id_map: &HashMap<i64, i64>,
    review_memory_ids: &HashSet<String>,
    prefer_trusted: bool,
    allow_secret_redaction: bool,
) -> Result<GraphSemanticMergeReport> {
    if !table_exists(incoming, "graph_semantic_edges")? {
        return Ok(GraphSemanticMergeReport::default());
    }

    let incoming_edges = load_semantic_edges(incoming)?;
    let local_edges = match base {
        Some(_) => semantic_edges_by_id(conn)?,
        None => HashMap::new(),
    };
    let mut report = GraphSemanticMergeReport::default();
    for mut edge in incoming_edges {
        // What the base says about this edge, compared as each store holds it.
        let lineage = base
            .and_then(|base| base.get(&edge.id))
            .zip(local_edges.get(&edge.id));
        if let Some((ancestor, local)) = lineage
            && same_edge(&edge, ancestor)
        {
            report.edge_id_map.insert(edge.id.clone(), local.id.clone());
            if same_edge(local, ancestor) {
                report.identical += 1;
            } else {
                report.local_changes_kept += 1;
            }
            continue;
        }
        let fast_forward = lineage
            .filter(|(ancestor, local)| same_edge(local, ancestor))
            .map(|(_, local)| local);
        if unattested_manual(&edge.source, edge.user_confirmed_at.is_some()) {
            edge.source = "agent".to_string();
            edge.generated_by = "import".to_string();
            report.unattested_manual_downgraded += 1;
        }
        let mut fields = EdgeFields {
            id: Some(edge.id.clone()),
            source: edge.source_ref.clone(),
            target: edge.target_ref.clone(),
            relation: edge.relation.clone(),
            confidence: edge.confidence.clone(),
            evidence: edge.evidence.clone(),
            rationale: edge.rationale.clone(),
            source_spans: edge.source_spans.clone(),
            tags: edge.tags.clone(),
            valid_until: edge.valid_until.clone(),
        }
        .redact_secrets(allow_secret_redaction)?;
        if let Err(reason) = fields.validate() {
            report.rejected_invalid += 1;
            if report.rejected_invalid_edges.len() < MAX_LISTED_REJECTIONS {
                report.rejected_invalid_edges.push(GraphMergeRejection {
                    id: fields.id.unwrap_or_default().chars().take(256).collect(),
                    reason,
                });
            }
            continue;
        }
        if let Some(id) = fields.id.clone() {
            edge.id = id;
        }
        edge.relation = fields.relation.clone();
        edge.confidence = fields.confidence.clone();
        edge.evidence = fields.evidence.clone();
        edge.rationale = fields.rationale.clone();
        edge.source_spans = fields.source_spans.clone();
        edge.tags = fields.tags.clone();
        edge.valid_until = fields.valid_until.clone();

        let (source_ref, source_resolved) =
            remap_merge_endpoint(conn, &fields.source, memory_id_map)?;
        let (target_ref, target_resolved) =
            remap_merge_endpoint(conn, &fields.target, memory_id_map)?;
        let unresolved = !source_resolved || !target_resolved;
        if unresolved {
            report.unresolved_endpoints += 1;
        }
        let cross_scope = semantic_edge_crosses_project_scopes(conn, &source_ref, &target_ref)?;
        let memory_conflict = endpoint_references_review_memory(&fields.source, review_memory_ids)
            || endpoint_references_review_memory(&fields.target, review_memory_ids);
        // An edge keeps the status it had in the other store, which may be
        // a reviewed AMBIGUOUS edge made active, unless it now needs review.
        let mut status = if requires_review(
            &edge.confidence,
            &edge.source,
            cross_scope,
            edge.status == "active",
        ) || unresolved
            || memory_conflict
        {
            "pending"
        } else {
            edge.status.as_str()
        };

        if let Some(local) = fast_forward {
            let ambiguity_id = local.ambiguity_id.or_else(|| {
                edge.ambiguity_id
                    .and_then(|incoming_id| ambiguity_id_map.get(&incoming_id).copied())
            });
            fast_forward_semantic_edge(
                conn,
                local,
                &source_ref,
                &target_ref,
                &edge,
                status,
                ambiguity_id,
            )?;
            report.edge_id_map.insert(edge.id.clone(), local.id.clone());
            report.remote_changes_applied += 1;
            continue;
        }

        let by_id = semantic_edge_by_id(conn, &edge.id)?;
        let by_logical_key = if by_id.is_none() {
            semantic_edge_by_logical_key(conn, &source_ref, &target_ref, &edge.relation)?
        } else {
            None
        };
        let incumbent = by_id.as_ref().or(by_logical_key.as_ref());
        if let Some(existing) = incumbent {
            if semantic_edge_matches(
                conn,
                &existing.id,
                &source_ref,
                &target_ref,
                &edge.relation,
                &edge.confidence,
                status,
                &edge.evidence,
                edge.rationale.as_deref(),
                &edge.source_spans,
                &edge.tags,
                &edge.source,
                edge.valid_until.as_deref(),
            )? {
                report
                    .edge_id_map
                    .insert(edge.id.clone(), existing.id.clone());
                report.identical += 1;
                continue;
            }
            if lower_trust(&edge.source, &existing.source) {
                report.rejected_lower_trust += 1;
                continue;
            }
            if prefer_trusted && lower_trust(&existing.source, &edge.source) {
                let ambiguity_id = if status == "pending" {
                    report.pending += 1;
                    Some(ensure_pending_edge_ambiguity(
                        conn,
                        &fields,
                        &source_ref,
                        &target_ref,
                        existing.ambiguity_id,
                        None,
                        cross_scope,
                    )?)
                } else {
                    if let Some(ambiguity_id) = existing.ambiguity_id {
                        resolve_ambiguity_record(
                            conn,
                            ambiguity_id,
                            &json!({
                                "status": "resolved",
                                "graph_edge_id": existing.id,
                                "edge_status": status,
                                "reason": "higher-trust semantic edge merge",
                            }),
                        )?;
                    }
                    existing.ambiguity_id
                };
                update_semantic_edge_from_merge(
                    conn,
                    &existing.id,
                    &source_ref,
                    &target_ref,
                    &edge,
                    status,
                    ambiguity_id,
                )?;
                report
                    .edge_id_map
                    .insert(edge.id.clone(), existing.id.clone());
                report.trusted_updates += 1;
                continue;
            }
            status = "pending";
            report.conflicts += 1;
        }

        let id = unique_semantic_edge_id(conn, &edge.id)?;
        let ambiguity_id = if status == "pending" {
            report.pending += 1;
            let mapped = edge
                .ambiguity_id
                .and_then(|incoming_id| ambiguity_id_map.get(&incoming_id).copied());
            if incumbent.is_none() && !unresolved && !cross_scope && !memory_conflict {
                mapped
            } else {
                Some(ensure_pending_edge_ambiguity(
                    conn,
                    &fields,
                    &source_ref,
                    &target_ref,
                    mapped,
                    incumbent.map(|existing| existing.id.as_str()),
                    cross_scope,
                )?)
            }
        } else {
            None
        };
        conn.execute(
            "INSERT INTO graph_semantic_edges
             (id, source_ref, target_ref, relation, confidence, status, evidence,
              rationale, source_spans, tags, generated_by, source, user_confirmed_at,
              created_at, updated_at, valid_until, ambiguity_id, version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                     ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                id,
                source_ref,
                target_ref,
                edge.relation,
                edge.confidence,
                status,
                edge.evidence,
                edge.rationale,
                edge.source_spans.to_string(),
                edge.tags.to_string(),
                edge.generated_by,
                edge.source,
                edge.user_confirmed_at,
                edge.created_at,
                edge.updated_at,
                edge.valid_until,
                ambiguity_id,
                edge.version.max(1),
            ],
        )?;
        log_semantic_edge_revision(conn, &id, "merge")?;
        report.edge_id_map.insert(edge.id.clone(), id.clone());
        report.imported += 1;
    }
    Ok(report)
}
