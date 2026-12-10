use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::atomic_file::{atomic_write_private, atomic_write_private_executable};
use crate::error;
use crate::util::{MAX_SECRET_SCAN_FILE_BYTES, now, sanitize_secret_bytes, sanitize_secret_field};

use super::checksum::{file_sha256, is_executable, valid_sha256_checksum};
use super::companion::ArtifactWarning;
use super::manifest::{
    ArtifactEntry, ArtifactKind, ArtifactManifest, ArtifactOrigin, ArtifactRecord,
};
use super::origin::detect_origin;
use super::path::{
    artifact_group, artifact_name, kind_group, path_to_manifest_string, validate_artifact_file,
    validate_artifact_name, validate_artifact_path,
};

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactCheckReport {
    pub status: String,
    pub manifest_found: bool,
    pub checked: usize,
    pub missing: Vec<String>,
    pub checksum_mismatch: Vec<ArtifactChecksumMismatch>,
    pub unsafe_paths: Vec<ArtifactPathIssue>,
    pub invalid_checksum: Vec<String>,
    pub invalid_scope: Vec<String>,
    pub not_executable: Vec<String>,
    /// Whether the companion memories were read, which needs a database
    /// that this binary reads as it is.
    pub companions_checked: bool,
    /// Drift between the manifest and companion memories (ADR 0010). It
    /// never changes `status`.
    pub warnings: Vec<ArtifactWarning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactChecksumMismatch {
    pub name: String,
    pub expected: String,
    pub actual: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactPathIssue {
    pub name: String,
    pub path: String,
    pub reason: String,
}

pub fn check_artifacts(root: &Path) -> Result<ArtifactCheckReport> {
    let Some(manifest) = ArtifactManifest::load(root)? else {
        return Ok(ArtifactCheckReport::empty(false));
    };
    let mut report = ArtifactCheckReport::empty(true);
    for entry in manifest.entries() {
        report.checked += 1;
        if let Err(reason) = validate_artifact_path(&entry.record.path) {
            report.unsafe_paths.push(ArtifactPathIssue {
                name: entry.name,
                path: entry.record.path,
                reason,
            });
            continue;
        }
        if !valid_scope(&entry.record.scope) {
            report.invalid_scope.push(entry.name.clone());
        }
        if !valid_sha256_checksum(&entry.record.checksum) {
            report.invalid_checksum.push(entry.name.clone());
            continue;
        }
        let full_path = root.join(&entry.record.path);
        match fs::symlink_metadata(&full_path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                report.missing.push(entry.name.clone());
                continue;
            }
            Err(error) => return Err(error.into()),
        }
        let full_path = match validate_artifact_file(root, &entry.record.path) {
            Ok(path) => path,
            Err(error) => {
                report.unsafe_paths.push(ArtifactPathIssue {
                    name: entry.name,
                    path: entry.record.path,
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let actual = file_sha256(&full_path)?;
        if entry.record.checksum != actual {
            report.checksum_mismatch.push(ArtifactChecksumMismatch {
                name: entry.name.clone(),
                expected: entry.record.checksum.clone(),
                actual,
            });
        }
        if entry.record.executable == Some(true) && !is_executable(&full_path)? {
            report.not_executable.push(entry.name);
        }
    }
    report.finalize();
    Ok(report)
}

pub struct AddArtifact<'a> {
    pub path: &'a Path,
    pub name: Option<String>,
    pub kind: ArtifactKind,
    pub scope: String,
    pub description: Option<String>,
    pub executable: bool,
    pub tags: Option<Vec<String>>,
    pub force: bool,
    pub origin: Option<ArtifactOrigin>,
}

pub fn add_artifact(root: &Path, args: AddArtifact<'_>) -> Result<ArtifactEntry> {
    let relative_path = path_to_manifest_string(args.path)?;
    validate_artifact_path(&relative_path).map_err(error::safety_violation)?;
    let group = artifact_group(&relative_path)?;
    if group != kind_group(&args.kind) {
        return Err(error::usage(format!(
            "artifact kind {:?} does not match path group {group}",
            args.kind
        )));
    }
    let full_path = validate_artifact_file(root, &relative_path)?;
    let short_name = match args.name {
        Some(name) => validate_artifact_name(&name)?,
        None => artifact_name(args.path)?,
    };
    let mut manifest = ArtifactManifest::load_or_default(root)?;
    let entries = manifest.entries();
    let name = format!("{group}.{short_name}");
    if !args.force
        && entries
            .iter()
            .any(|entry| entry.name == name || entry.record.path == relative_path)
    {
        return Err(error::conflict(
            "artifact name or path already exists; use --force to replace metadata",
        ));
    }
    if args.force {
        remove_matching_entries(&mut manifest, &name, &relative_path);
    }

    let timestamp = now();
    let record = ArtifactRecord {
        path: relative_path,
        kind: args.kind,
        scope: args.scope,
        checksum: file_sha256(&full_path)?,
        description: args.description,
        executable: args.executable.then_some(true),
        tags: args.tags,
        created_at: Some(timestamp.clone()),
        updated_at: Some(timestamp),
        origin: args.origin,
    };
    manifest
        .artifacts
        .entry(group.clone())
        .or_default()
        .insert(short_name.clone(), record);
    manifest.save(root)?;
    manifest.find_entry(&format!("{group}.{short_name}"))
}

/// A file outside the store to copy in and register as an artifact.
pub struct AddArtifactFrom<'a> {
    pub source: &'a Path,
    /// The store-relative destination; `artifacts/<kind directory>/<file
    /// name>` when absent.
    pub path: Option<&'a Path>,
    pub name: Option<String>,
    pub kind: ArtifactKind,
    pub scope: String,
    pub description: Option<String>,
    pub executable: bool,
    pub tags: Option<Vec<String>>,
    pub force: bool,
    pub allow_redaction: bool,
}

/// Copy `source`, a regular file outside the store, into the artifact
/// directory of its kind and register it as [`add_artifact`] registers a file
/// already there, recording the Git checkout it came from.
///
/// The copy passes the secret scan first and keeps the source's executable
/// bit. Without `force`, an existing file or manifest entry at the
/// destination is refused before anything is written; a file the call
/// created is removed again when registration fails.
pub fn add_artifact_from(root: &Path, args: AddArtifactFrom<'_>) -> Result<ArtifactEntry> {
    let source = args.source;
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(error::not_found(format!(
                "artifact source not found: {}",
                source.display()
            )));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {}", source.display()));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error::safety_violation(format!(
            "refusing to copy a non-regular file into the store: {}",
            source.display()
        )));
    }
    if metadata.len() > MAX_SECRET_SCAN_FILE_BYTES {
        return Err(error::safety_violation(format!(
            "artifact source exceeds the {MAX_SECRET_SCAN_FILE_BYTES}-byte secret-scan limit"
        )));
    }
    if let (Ok(source), Ok(artifacts)) = (
        fs::canonicalize(source),
        fs::canonicalize(root.join("artifacts")),
    ) && source.starts_with(&artifacts)
    {
        return Err(error::usage(
            "the file is already in the store's artifacts tree; register it in place by \
             passing its store-relative path instead of --from",
        ));
    }

    let relative_path = match args.path {
        Some(path) => path_to_manifest_string(path)?,
        None => {
            let file_name = source
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| error::usage("artifact source file name is not valid UTF-8"))?;
            format!("artifacts/{}/{file_name}", kind_group(&args.kind))
        }
    };
    validate_artifact_path(&relative_path).map_err(error::safety_violation)?;
    sanitize_secret_field(&relative_path, "artifact path", false)?;
    let group = artifact_group(&relative_path)?;
    if group != kind_group(&args.kind) {
        return Err(error::usage(format!(
            "artifact kind {:?} does not match path group {group}",
            args.kind
        )));
    }
    let short_name = match args.name.as_deref() {
        Some(name) => validate_artifact_name(name)?,
        None => artifact_name(Path::new(&relative_path))?,
    };
    let name = format!("{group}.{short_name}");
    if !args.force
        && ArtifactManifest::load_or_default(root)?
            .entries()
            .iter()
            .any(|entry| entry.name == name || entry.record.path == relative_path)
    {
        return Err(error::conflict(
            "artifact name or path already exists; use --force to replace metadata",
        ));
    }

    let origin = detect_origin(source)
        .map(|origin| sanitize_origin(origin, args.allow_redaction))
        .transpose()?;
    let bytes = fs::read(source).with_context(|| format!("read {}", source.display()))?;
    let (bytes, _redacted) = sanitize_secret_bytes(bytes, "artifact file", args.allow_redaction)?;
    let executable = args.executable || is_executable(source)?;
    let (target, created) = prepare_artifact_target(root, &relative_path, args.force)?;
    if executable {
        atomic_write_private_executable(&target, &bytes)?;
    } else {
        atomic_write_private(&target, &bytes)?;
    }

    let added = add_artifact(
        root,
        AddArtifact {
            path: Path::new(&relative_path),
            name: args.name,
            kind: args.kind,
            scope: args.scope,
            description: args.description,
            executable,
            tags: args.tags,
            force: args.force,
            origin,
        },
    );
    if added.is_err() && created {
        fs::remove_file(&target).ok();
    }
    added
}

/// `origin` with its text fields through the secret gate, like every other
/// manifest field.
fn sanitize_origin(origin: ArtifactOrigin, allow_redaction: bool) -> Result<ArtifactOrigin> {
    Ok(ArtifactOrigin {
        scope: origin
            .scope
            .map(|scope| sanitize_secret_field(&scope, "artifact origin scope", allow_redaction))
            .transpose()?,
        path: sanitize_secret_field(&origin.path, "artifact origin path", allow_redaction)?,
        commit: origin.commit,
    })
}

/// The file an artifact copy is written to, and whether it is new. Creates
/// missing artifact directories without following a symlink anywhere below
/// the store root, and refuses to replace a file unless `force` is set.
fn prepare_artifact_target(root: &Path, relative: &str, force: bool) -> Result<(PathBuf, bool)> {
    if !root.is_dir() {
        return Err(error::not_found(format!(
            "store root not found: {}",
            root.display()
        )));
    }
    let components = Path::new(relative).components().collect::<Vec<_>>();
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return Err(error::safety_violation(format!(
                "refusing unsafe artifact path: {relative}"
            )));
        };
        current.push(part);
        let is_last = index + 1 == components.len();
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(error::safety_violation(format!(
                    "refusing artifact symlink: {}",
                    current.display()
                )));
            }
            Ok(metadata) if is_last => {
                if !metadata.is_file() {
                    return Err(error::safety_violation(format!(
                        "refusing non-regular artifact file: {}",
                        current.display()
                    )));
                }
                if !force {
                    return Err(error::conflict(format!(
                        "artifact file already exists: {relative}; use --force to replace it"
                    )));
                }
                return Ok((current, false));
            }
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(error::safety_violation(format!(
                        "refusing non-directory artifact path: {}",
                        current.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if is_last {
                    return Ok((current, true));
                }
                create_private_dir(&current)?;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect artifact path {}", current.display()));
            }
        }
    }
    Err(error::usage("artifact path must include a file name"))
}

fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("create artifact directory {}", path.display()))
}

pub fn update_artifact_checksum(root: &Path, reference: &str) -> Result<ArtifactEntry> {
    let mut manifest = ArtifactManifest::load_or_default(root)?;
    let (group, short_name) = manifest.find_entry_key(reference)?;
    let record = manifest
        .artifacts
        .get_mut(&group)
        .and_then(|group| group.get_mut(&short_name))
        .ok_or_else(|| error::not_found(format!("artifact not found: {reference}")))?;
    validate_artifact_path(&record.path).map_err(error::safety_violation)?;
    let full_path = validate_artifact_file(root, &record.path)?;
    record.checksum = file_sha256(&full_path)?;
    record.updated_at = Some(now());
    manifest.save(root)?;
    manifest.find_entry(&format!("{group}.{short_name}"))
}

pub fn remove_artifact(root: &Path, reference: &str, delete_file: bool) -> Result<ArtifactEntry> {
    let mut manifest = ArtifactManifest::load_or_default(root)?;
    let (group, short_name) = manifest.find_entry_key(reference)?;
    let record = manifest
        .artifacts
        .get_mut(&group)
        .and_then(|records| records.remove(&short_name))
        .ok_or_else(|| error::not_found(format!("artifact not found: {reference}")))?;
    if manifest
        .artifacts
        .get(&group)
        .is_some_and(BTreeMap::is_empty)
    {
        manifest.artifacts.remove(&group);
    }
    if delete_file {
        validate_artifact_path(&record.path).map_err(error::safety_violation)?;
        let full_path = root.join(&record.path);
        if full_path.exists() {
            fs::remove_file(&full_path)
                .with_context(|| format!("delete {}", full_path.display()))?;
        }
    }
    manifest.save(root)?;
    Ok(ArtifactEntry {
        name: format!("{group}.{short_name}"),
        short_name,
        group,
        record,
    })
}

fn remove_matching_entries(manifest: &mut ArtifactManifest, name: &str, path: &str) {
    let mut empty_groups = Vec::new();
    for (group, records) in &mut manifest.artifacts {
        records.retain(|short_name, record| {
            let entry_name = format!("{group}.{short_name}");
            entry_name != name && record.path != path
        });
        if records.is_empty() {
            empty_groups.push(group.clone());
        }
    }
    for group in empty_groups {
        manifest.artifacts.remove(&group);
    }
}

impl ArtifactCheckReport {
    fn empty(manifest_found: bool) -> Self {
        Self {
            status: "ok".to_string(),
            manifest_found,
            checked: 0,
            missing: Vec::new(),
            checksum_mismatch: Vec::new(),
            unsafe_paths: Vec::new(),
            invalid_checksum: Vec::new(),
            invalid_scope: Vec::new(),
            not_executable: Vec::new(),
            companions_checked: false,
            warnings: Vec::new(),
        }
    }

    /// Add the companion warnings that a read of the companion memories
    /// produced; they leave `status` as it is.
    pub fn add_companion_warnings(&mut self, warnings: Vec<ArtifactWarning>) {
        self.companions_checked = true;
        self.warnings.extend(warnings);
    }

    fn finalize(&mut self) {
        if self.missing.is_empty()
            && self.checksum_mismatch.is_empty()
            && self.unsafe_paths.is_empty()
            && self.invalid_checksum.is_empty()
            && self.invalid_scope.is_empty()
            && self.not_executable.is_empty()
        {
            self.status = "ok".to_string();
        } else {
            self.status = "error".to_string();
        }
    }
}

fn valid_scope(scope: &str) -> bool {
    scope == "global"
        || scope
            .strip_prefix("project:")
            .is_some_and(|value| !value.is_empty())
}
