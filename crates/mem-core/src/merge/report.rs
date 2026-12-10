/// Counts of the durable events, ambiguities, workflow runs, changelog
/// entries, and semantic edge revisions, that a merge imported or found
/// already present.
#[derive(Debug, Default, serde::Serialize)]
pub struct DurableEventMergeReport {
    pub ambiguities_imported: usize,
    pub ambiguities_identical: usize,
    /// Ambiguities pending here that the other store had resolved.
    pub ambiguities_resolved: usize,
    pub workflow_runs_imported: usize,
    pub workflow_runs_identical: usize,
    pub workflow_runs_unresolved: usize,
    pub changelog_imported: usize,
    pub changelog_identical: usize,
    pub changelog_unresolved: usize,
    pub semantic_revisions_imported: usize,
    pub semantic_revisions_identical: usize,
    pub semantic_revisions_unresolved: usize,
}
