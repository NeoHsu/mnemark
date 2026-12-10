use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_yaml::Value as YamlValue;

use super::yaml_get;
use crate::artifact::{
    ArtifactManifest, artifact_file_checksum, artifact_file_is_executable, validate_artifact_file,
    validate_artifact_path,
};
use crate::{error, scope};

/// Added once when a required `owner: repo` script without `repo:` is
/// missing: a checkout of another repository or branch leaves a script
/// missing as surely as deleting it does.
const MISSING_REPO_SCRIPT_HINT: &str = "a missing repository script may live in another \
     repository (name it with repo: on the entry and check a checkout of it) or on a branch \
     the checkout lacks";

#[derive(Debug, Clone, Serialize)]
pub struct WorkflowArtifactReport {
    /// Knowledge-store artifacts checked against the manifest and filesystem.
    pub checked: usize,
    /// Repository-owned scripts checked beneath the explicit repository root.
    pub repo_checked: usize,
    pub references: Vec<WorkflowArtifactReference>,
    /// Findings that do not fail validation. Callers report them with their
    /// own warnings rather than inside the report.
    #[serde(skip)]
    pub warnings: Vec<WorkflowArtifactWarning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkflowArtifactReference {
    pub path: String,
    pub owner: String,
    pub required: bool,
    /// The repository an `owner: repo` entry names with `repo:`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub manifest_entry: Option<String>,
    pub checksum: Option<String>,
}

/// A finding about a workflow's scripts that does not fail validation.
#[derive(Debug, Clone, Serialize)]
pub struct WorkflowArtifactWarning {
    pub code: &'static str,
    pub hint: String,
}

/// Where `owner: repo` script paths resolve.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScriptCheckout<'a> {
    /// Root of the checkout the paths resolve beneath; `owner: repo` entries
    /// cannot be checked without one.
    pub root: Option<&'a Path>,
    /// The repository the workflow's project scope names, such as
    /// `owner/repo`; `None` for a global workflow or a workflow file.
    pub scope_repository: Option<&'a str>,
}

/// Every problem found in the scripts a workflow references.
#[derive(Debug, Clone)]
pub struct WorkflowArtifactCheck {
    pub report: WorkflowArtifactReport,
    /// Problems that fail validation.
    pub errors: Vec<String>,
}

/// Validates every script a workflow references and fails when any of them
/// has a problem.
pub fn validate_artifact_references(
    content: &str,
    store_root: &Path,
    checkout: ScriptCheckout<'_>,
) -> Result<WorkflowArtifactReport> {
    let check = check_artifact_references(content, store_root, checkout)?;
    if !check.errors.is_empty() {
        return Err(error::safety_violation(format!(
            "workflow artifact validation failed: {}",
            check.errors.join("; ")
        )));
    }
    Ok(check.report)
}

/// Whether a workflow declares reusable scripts or runs a knowledge-store
/// artifact, that is, whether checking its references can find anything.
pub fn references_scripts(content: &str) -> bool {
    let Ok(value) = super::parse_workflow_yaml(content) else {
        return false;
    };
    let Some(mapping) = value.as_mapping() else {
        return false;
    };
    let declares = yaml_get(mapping, "reusable_scripts").is_some_and(|scripts| {
        scripts
            .as_sequence()
            .is_none_or(|scripts| !scripts.is_empty())
    });
    declares
        || match step_artifact_runs(mapping) {
            Ok(runs) => !runs.is_empty(),
            Err(_) => true,
        }
}

/// Checks every script a workflow references and collects the problems
/// instead of failing on them, so that `workflow record` can report them
/// after a run. A workflow that cannot be read at all is still an error.
pub fn check_artifact_references(
    content: &str,
    store_root: &Path,
    checkout: ScriptCheckout<'_>,
) -> Result<WorkflowArtifactCheck> {
    let value = super::parse_workflow_yaml(content)?;
    let mapping = value
        .as_mapping()
        .ok_or_else(|| error::usage("workflow content must be a YAML/JSON object"))?;
    let manifest = ArtifactManifest::load(store_root)?;
    let repo_root = checkout.root.map(resolve_repo_root).transpose()?;
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut references = Vec::new();
    let mut declared_knowledge_store_paths = BTreeSet::new();
    let mut repo_checked = 0;

    if let Some(reusable_scripts) = yaml_get(mapping, "reusable_scripts") {
        let scripts = reusable_scripts
            .as_sequence()
            .ok_or_else(|| error::usage("workflow reusable_scripts must be an array"))?;
        let repo_checkout = repo_root
            .as_deref()
            .filter(|_| scripts.iter().any(is_repo_entry))
            .map(|root| RepoCheckout {
                root,
                repository: checkout_repository(root),
            });
        // The checkout's repository when it is not the one the workflow's
        // scope names, which an entry without `repo:` is then checked in.
        let outside_scope = repo_checkout.as_ref().and_then(|repo_checkout| {
            let actual = repo_checkout.repository.as_deref()?;
            let expected = checkout.scope_repository?;
            (!actual.eq_ignore_ascii_case(expected)).then_some((actual, expected))
        });
        let mut entries_outside_scope = Vec::new();
        let mut missing_without_repo = false;
        for (index, script) in scripts.iter().enumerate() {
            let Some(script) = script.as_mapping() else {
                errors.push(format!("reusable_scripts[{index}] must be an object"));
                continue;
            };
            let path = yaml_get(script, "path")
                .and_then(YamlValue::as_str)
                .unwrap_or_default();
            let owner = yaml_get(script, "owner")
                .and_then(YamlValue::as_str)
                .unwrap_or_default();
            let required = match yaml_get(script, "required") {
                Some(YamlValue::Bool(value)) => *value,
                Some(_) => {
                    errors.push(format!(
                        "reusable_scripts[{index}] required must be boolean"
                    ));
                    false
                }
                None => false,
            };
            if path.trim().is_empty() {
                errors.push(format!("reusable_scripts[{index}] requires path"));
                continue;
            }
            if !matches!(owner, "repo" | "knowledge_store") {
                errors.push(format!(
                    "reusable_scripts[{index}] owner must be repo or knowledge_store"
                ));
                continue;
            }
            let declared = match declared_repository(index, script, owner) {
                Ok(declared) => declared,
                Err(message) => {
                    errors.push(message);
                    continue;
                }
            };
            if owner == "repo" {
                let outcome = validate_repo_script_reference(
                    RepoScript {
                        index,
                        path,
                        required,
                        declared: declared.as_deref(),
                    },
                    repo_checkout.as_ref(),
                    &mut errors,
                    &mut references,
                )?;
                match outcome {
                    RepoScriptOutcome::Checked => repo_checked += 1,
                    RepoScriptOutcome::MissingRequired if declared.is_none() => {
                        missing_without_repo = true;
                    }
                    RepoScriptOutcome::MissingRequired | RepoScriptOutcome::NotChecked => {}
                }
                if declared.is_none() && outside_scope.is_some() {
                    entries_outside_scope.push(index);
                }
                continue;
            }

            declared_knowledge_store_paths.insert(path.to_string());
            validate_one_artifact_reference(
                index,
                script,
                path,
                owner,
                required,
                store_root,
                manifest.as_ref(),
                &mut errors,
                &mut references,
            )?;
        }
        if let (Some(repo_checkout), Some((actual, expected))) = (&repo_checkout, outside_scope)
            && !entries_outside_scope.is_empty()
        {
            warnings.push(outside_scope_warning(
                &entries_outside_scope,
                repo_checkout.root,
                actual,
                expected,
            ));
        }
        if missing_without_repo {
            errors.push(MISSING_REPO_SCRIPT_HINT.to_string());
        }
    }

    for (index, path) in step_artifact_runs(mapping)? {
        if !declared_knowledge_store_paths.contains(&path) {
            errors.push(format!(
                "workflow step {index} run references artifact path {path}, but reusable_scripts entry is missing"
            ));
        }
    }

    Ok(WorkflowArtifactCheck {
        report: WorkflowArtifactReport {
            checked: references
                .iter()
                .filter(|reference| reference.owner == "knowledge_store")
                .count(),
            repo_checked,
            references,
            warnings,
        },
        errors,
    })
}

/// The checkout `owner: repo` entries resolve beneath, and the repository
/// its `origin` remote names.
struct RepoCheckout<'a> {
    root: &'a Path,
    repository: Option<String>,
}

/// One `owner: repo` entry of `reusable_scripts`.
#[derive(Clone, Copy)]
struct RepoScript<'a> {
    index: usize,
    path: &'a str,
    required: bool,
    /// The repository the entry names with `repo:`.
    declared: Option<&'a str>,
}

/// What checking one `owner: repo` entry found.
enum RepoScriptOutcome {
    /// The script is in the checkout and passed every check.
    Checked,
    /// A required script is not in the checkout.
    MissingRequired,
    /// An optional script that is absent, or a problem already reported.
    NotChecked,
}

fn is_repo_entry(script: &YamlValue) -> bool {
    script
        .as_mapping()
        .and_then(|script| yaml_get(script, "owner"))
        .and_then(YamlValue::as_str)
        == Some("repo")
}

/// The repository the `origin` remote of the checkout at `root` names.
fn checkout_repository(root: &Path) -> Option<String> {
    scope::scope_repository(&scope::detect_scope_in(root)).map(str::to_string)
}

/// The repository an entry names with `repo:`, written as a project scope
/// without its `project:` prefix. Only an `owner: repo` entry may name one.
fn declared_repository(
    index: usize,
    script: &serde_yaml::Mapping,
    owner: &str,
) -> std::result::Result<Option<String>, String> {
    let Some(value) = yaml_get(script, "repo") else {
        return Ok(None);
    };
    if owner != "repo" {
        return Err(format!(
            "reusable_scripts[{index}] repo applies only to owner: repo"
        ));
    }
    match value.as_str() {
        Some(repository) if scope::validate_scope(&format!("project:{repository}")).is_ok() => {
            Ok(Some(repository.to_string()))
        }
        _ => Err(format!(
            "reusable_scripts[{index}] repo must name a repository as <owner>/<repo> or \
             <host>/<path>, without project:"
        )),
    }
}

fn outside_scope_warning(
    indices: &[usize],
    root: &Path,
    actual: &str,
    expected: &str,
) -> WorkflowArtifactWarning {
    let entries = indices
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    WorkflowArtifactWarning {
        code: "script_repo_outside_scope",
        hint: format!(
            "checked reusable_scripts[{entries}] (no repo:) in {}, a checkout of {actual}, while \
             the workflow scope names {expected}; add repo: {actual} to each entry whose script \
             lives there",
            root.display()
        ),
    }
}

fn resolve_repo_root(path: &Path) -> Result<PathBuf> {
    let root = fs::canonicalize(path).map_err(|source| {
        error::not_found(format!(
            "repository root not found at {}: {source}",
            path.display()
        ))
    })?;
    if !root.is_dir() {
        return Err(error::safety_violation(format!(
            "repository root is not a directory: {}",
            root.display()
        )));
    }
    Ok(root)
}

fn validate_repo_relative_path(path: &str) -> std::result::Result<(), String> {
    if path.is_empty() {
        return Err("path is empty".to_string());
    }
    if path.len() > 4_096 || path.chars().any(char::is_control) {
        return Err("path exceeds 4096 bytes or contains control characters".to_string());
    }
    if path
        .split(['/', '\\'])
        .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
    {
        return Err("path must be normalized and must not escape the repository".to_string());
    }
    let path = Path::new(path);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::Prefix(_)
                    | Component::RootDir
                    | Component::ParentDir
                    | Component::CurDir
            )
        })
    {
        return Err("path must be relative and must not escape the repository".to_string());
    }
    Ok(())
}

fn validate_repo_script_reference(
    script: RepoScript<'_>,
    checkout: Option<&RepoCheckout<'_>>,
    errors: &mut Vec<String>,
    references: &mut Vec<WorkflowArtifactReference>,
) -> Result<RepoScriptOutcome> {
    let RepoScript {
        index,
        path,
        required,
        declared,
    } = script;
    let reference = || WorkflowArtifactReference {
        path: path.to_string(),
        owner: "repo".to_string(),
        required,
        repo: declared.map(str::to_string),
        manifest_entry: None,
        checksum: None,
    };
    let error_count = errors.len();
    let Some(checkout) = checkout else {
        errors.push(format!(
            "reusable_scripts[{index}] owner repo requires --repo <DIR> for validation"
        ));
        references.push(reference());
        return Ok(RepoScriptOutcome::NotChecked);
    };
    if let Err(reason) = validate_repo_relative_path(path) {
        errors.push(format!(
            "reusable_scripts[{index}] unsafe repository path: {reason}"
        ));
        return Ok(RepoScriptOutcome::NotChecked);
    }
    if let Some(expected) = declared {
        let found = match checkout.repository.as_deref() {
            Some(actual) if actual.eq_ignore_ascii_case(expected) => None,
            Some(actual) => Some(format!(
                "the checkout at {} is {actual}",
                checkout.root.display()
            )),
            None => Some(format!(
                "the checkout at {} has no origin remote that names a repository",
                checkout.root.display()
            )),
        };
        if let Some(found) = found {
            errors.push(format!(
                "reusable_scripts[{index}] belongs to {expected}, but {found}: {path}"
            ));
            references.push(reference());
            return Ok(RepoScriptOutcome::NotChecked);
        }
    }

    let components = Path::new(path).components().collect::<Vec<_>>();
    let mut current = checkout.root.to_path_buf();
    for (component_index, component) in components.iter().enumerate() {
        let Component::Normal(component) = component else {
            errors.push(format!(
                "reusable_scripts[{index}] unsafe repository path: {path}"
            ));
            return Ok(RepoScriptOutcome::NotChecked);
        };
        current.push(component);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                references.push(reference());
                if !required {
                    return Ok(RepoScriptOutcome::NotChecked);
                }
                errors.push(format!(
                    "reusable_scripts[{index}] required repository script is missing: {path}"
                ));
                return Ok(RepoScriptOutcome::MissingRequired);
            }
            Err(source) => {
                return Err(source)
                    .with_context(|| format!("inspect repository script {}", current.display()));
            }
        };
        if metadata.file_type().is_symlink() {
            errors.push(format!(
                "reusable_scripts[{index}] repository path contains a symlink: {path}"
            ));
            return Ok(RepoScriptOutcome::NotChecked);
        }
        let is_last = component_index + 1 == components.len();
        if is_last && !metadata.is_file() {
            errors.push(format!(
                "reusable_scripts[{index}] repository script is not a regular file: {path}"
            ));
            return Ok(RepoScriptOutcome::NotChecked);
        }
        if !is_last && !metadata.is_dir() {
            errors.push(format!(
                "reusable_scripts[{index}] repository path component is not a directory: {path}"
            ));
            return Ok(RepoScriptOutcome::NotChecked);
        }
    }
    if !artifact_file_is_executable(&current)? {
        errors.push(format!(
            "reusable_scripts[{index}] repository script is not executable: {path}"
        ));
    }
    references.push(reference());
    Ok(if errors.len() == error_count {
        RepoScriptOutcome::Checked
    } else {
        RepoScriptOutcome::NotChecked
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_one_artifact_reference(
    index: usize,
    script: &serde_yaml::Mapping,
    path: &str,
    owner: &str,
    required: bool,
    store_root: &Path,
    manifest: Option<&ArtifactManifest>,
    errors: &mut Vec<String>,
    references: &mut Vec<WorkflowArtifactReference>,
) -> Result<()> {
    if let Err(reason) = validate_artifact_path(path) {
        errors.push(format!(
            "reusable_scripts[{index}] unsafe artifact path: {reason}"
        ));
        return Ok(());
    }
    let Some(manifest) = manifest else {
        errors.push(format!(
            "reusable_scripts[{index}] references {path}, but manifest.toml is missing"
        ));
        return Ok(());
    };
    let Some(entry) = manifest
        .entries()
        .into_iter()
        .find(|entry| entry.record.path == path)
    else {
        errors.push(format!(
            "reusable_scripts[{index}] references {path}, but manifest entry is missing"
        ));
        return Ok(());
    };
    let full_path = store_root.join(path);
    if fs_metadata_missing(&full_path)? {
        if required {
            errors.push(format!(
                "reusable_scripts[{index}] required artifact is missing: {path}"
            ));
        }
        references.push(WorkflowArtifactReference {
            path: path.to_string(),
            owner: owner.to_string(),
            required,
            repo: None,
            manifest_entry: Some(entry.name),
            checksum: None,
        });
        return Ok(());
    }
    let full_path = match validate_artifact_file(store_root, path) {
        Ok(path) => path,
        Err(error) => {
            errors.push(format!(
                "reusable_scripts[{index}] unsafe artifact file {path}: {error}"
            ));
            return Ok(());
        }
    };
    let actual_checksum = artifact_file_checksum(&full_path)?;
    if actual_checksum != entry.record.checksum {
        errors.push(format!(
            "reusable_scripts[{index}] checksum mismatch for {path}: expected {}, got {actual_checksum}",
            entry.record.checksum
        ));
    }
    if let Some(expected) = yaml_get(script, "checksum").and_then(YamlValue::as_str)
        && expected != actual_checksum
    {
        errors.push(format!(
                "reusable_scripts[{index}] workflow checksum mismatch for {path}: expected {expected}, got {actual_checksum}"
            ));
    }
    if entry.record.executable == Some(true) && !artifact_file_is_executable(&full_path)? {
        errors.push(format!(
            "reusable_scripts[{index}] artifact is not executable: {path}"
        ));
    }
    references.push(WorkflowArtifactReference {
        path: path.to_string(),
        owner: owner.to_string(),
        required,
        repo: None,
        manifest_entry: Some(entry.name),
        checksum: Some(actual_checksum),
    });
    Ok(())
}

fn fs_metadata_missing(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn step_artifact_runs(mapping: &serde_yaml::Mapping) -> Result<Vec<(usize, String)>> {
    let Some(steps) = yaml_get(mapping, "steps").and_then(YamlValue::as_sequence) else {
        return Ok(Vec::new());
    };
    let mut paths = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let Some(step) = step.as_mapping() else {
            continue;
        };
        let Some(run) = yaml_get(step, "run").and_then(YamlValue::as_str) else {
            continue;
        };
        let Some(path) = first_artifact_token(run) else {
            continue;
        };
        if let Err(reason) = validate_artifact_path(&path) {
            return Err(error::safety_violation(format!(
                "workflow step {index} run has unsafe artifact path: {reason}"
            )));
        }
        paths.push((index, path));
    }
    Ok(paths)
}

fn first_artifact_token(run: &str) -> Option<String> {
    let token = run.split_whitespace().next()?.trim_matches(['"', '\'']);
    token.starts_with("artifacts/").then(|| token.to_string())
}
