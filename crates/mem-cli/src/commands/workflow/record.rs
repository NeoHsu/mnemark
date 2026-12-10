use super::super::*;
use super::listing::workflow_scope_filter;

pub(super) fn record(app: &App, conn: &Connection, args: WorkflowRecordArgs) -> Result<()> {
    let scope_filter = workflow_scope_filter(Some(&args.scope))?;
    let scope_refs = scope_filter
        .as_ref()
        .map(|scopes| scopes.iter().map(String::as_str).collect::<Vec<_>>());
    let workflow = workflow_by_ref_in_scopes(conn, &args.reference, scope_refs.as_deref())?;
    if workflow.r#type != "workflow" {
        return Err(mem_core::error::usage(format!(
            "memory is not a workflow: {}",
            workflow.name
        )));
    }
    if args.source == "manual" && !args.user_confirmed {
        return Err(mem_core::error::safety_violation(
            "source=manual requires --user-confirmed",
        ));
    }
    if args
        .note
        .as_deref()
        .is_some_and(|value| value.len() > 65_536)
    {
        return Err(mem_core::error::usage(
            "workflow run note exceeds 65536 bytes",
        ));
    }
    let note = args
        .note
        .as_deref()
        .map(|value| sanitize_secret_field(value, "workflow run note", args.redact_secrets))
        .transpose()?;
    with_transaction(conn, |conn| {
        log_workflow_run(
            conn,
            &workflow.id,
            &args.result,
            note.as_deref(),
            &args.source,
        )
    })?;
    let (runs, failures) = workflow_run_counts(conn, &workflow.id)?;
    let mut response = json!({
        "status": "recorded",
        "id": workflow.id,
        "name": workflow.name,
        "result": args.result,
        "runs_total": runs,
        "failures_total": failures
    });
    if args.result == "failure" {
        response["hint"] = json!(
            "save the durable lesson with `mem save`, and update the runbook \
             with `mem update` if a step is stale"
        );
    }
    // Feed the learning checklist to the agent at the moment the run ends, so
    // closing the loop does not depend on it remembering to.
    let post_run = workflow_core::post_run_memory(workflow.content.as_deref().unwrap_or_default());
    if post_run.is_empty() {
        response["post_run_memory_missing"] = json!(
            "runbook has no post_run_memory section; add one with `mem update` \
             so every run ends with a save-learnings check"
        );
    } else {
        response["post_run_memory"] = json!(post_run);
    }
    // Check the runbook's scripts as the run ends, so that a script that
    // moved, or a checkout of another repository, shows up without
    // `workflow validate --check-artifacts`. A problem never fails the record.
    let script_warnings = script_warnings(app, &workflow, args.repo.as_deref());
    if !script_warnings.is_empty() {
        response["script_warnings"] = json!(script_warnings);
    }
    print_json_pretty(&response)
}

/// Problems with the scripts a runbook references, checked beneath `repo`,
/// or else beneath the checkout that contains the current directory.
fn script_warnings(app: &App, workflow: &Memory, repo: Option<&Path>) -> Vec<String> {
    let content = workflow.content.as_deref().unwrap_or_default();
    if !workflow_core::references_scripts(content) {
        return Vec::new();
    }
    let current_checkout = match repo {
        Some(_) => None,
        None => scope::repository_root(Path::new(".")),
    };
    let checkout = workflow_core::ScriptCheckout {
        root: repo.or(current_checkout.as_deref()),
        scope_repository: scope::scope_repository(&workflow.scope),
    };
    match workflow_core::check_artifact_references(content, &app.root, checkout) {
        Ok(check) => check
            .errors
            .into_iter()
            .chain(
                check
                    .report
                    .warnings
                    .into_iter()
                    .map(|warning| warning.hint),
            )
            .collect(),
        Err(error) => vec![format!("scripts were not checked: {error:#}")],
    }
}
