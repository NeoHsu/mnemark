use std::path::PathBuf;

use anyhow::Result;
use serde::Serialize;

use crate::args::{ArtifactAddArgs, ArtifactCommand, ArtifactKindArg};
use crate::commands::print_json_pretty;
use mem_core::app::App;
use mem_core::artifact::{
    AddArtifact, AddArtifactFrom, ArtifactCompanion, ArtifactEntry, ArtifactKind, ArtifactManifest,
    ArtifactReadiness, add_artifact, add_artifact_from, artifact_readiness, check_artifacts,
    companion_tag, companion_warnings, companions_of, load_companions, remove_artifact,
    update_artifact_checksum, validate_artifact_file, validate_artifact_path,
};
use mem_core::scope;
use mem_core::util::{parse_string_array, sanitize_secret_field, sanitize_secret_file, slugify};

pub(crate) fn cmd_artifact(app: &App, command: ArtifactCommand) -> Result<()> {
    match command {
        ArtifactCommand::List => {
            let entries = ArtifactManifest::load(&app.root)?
                .map(|manifest| manifest.entries())
                .unwrap_or_default();
            print_json_pretty(&entries)
        }
        ArtifactCommand::Check => {
            let mut report = check_artifacts(&app.root)?;
            if let Some(companions) = read_companions(app)? {
                let entries = ArtifactManifest::load_or_default(&app.root)?.entries();
                report.add_companion_warnings(companion_warnings(&entries, &companions));
            }
            print_json_pretty(&report)
        }
        ArtifactCommand::Show(args) => {
            let Some(manifest) = ArtifactManifest::load(&app.root)? else {
                return Err(mem_core::error::not_found("artifact manifest not found"));
            };
            let entry = manifest.find_entry(&args.name)?;
            let absolute_path = validate_artifact_path(&entry.record.path)
                .is_ok()
                .then(|| std::path::absolute(app.root.join(&entry.record.path)))
                .transpose()?;
            let readiness = artifact_readiness(&app.root, &entry)?;
            let companions = read_companions(app)?.map(|companions| {
                companions_of(&companions, &entry.record.path)
                    .into_iter()
                    .cloned()
                    .collect()
            });
            print_json_pretty(&ShownArtifact {
                entry: &entry,
                absolute_path,
                readiness,
                companions,
            })
        }
        ArtifactCommand::Add(args) => cmd_artifact_add(app, args),
        ArtifactCommand::Update(args) => {
            if !args.checksum {
                return Err(mem_core::error::usage(
                    "artifact update currently requires --checksum",
                ));
            }
            let manifest = ArtifactManifest::load(&app.root)?
                .ok_or_else(|| anyhow::anyhow!("artifact manifest not found"))?;
            let existing = manifest.find_entry(&args.name)?;
            validate_artifact_path(&existing.record.path).map_err(anyhow::Error::msg)?;
            let artifact_file = validate_artifact_file(&app.root, &existing.record.path)?;
            sanitize_secret_file(&artifact_file, "artifact file", args.redact_secrets)?;
            let entry = update_artifact_checksum(&app.root, &args.name)?;
            print_json_pretty(&entry)
        }
        ArtifactCommand::Remove(args) => {
            let entry = remove_artifact(&app.root, &args.name, args.delete_file)?;
            print_json_pretty(&entry)
        }
    }
}

fn cmd_artifact_add(app: &App, args: ArtifactAddArgs) -> Result<()> {
    let name = args
        .name
        .as_deref()
        .map(|value| sanitize_secret_field(value, "artifact name", args.redact_secrets))
        .transpose()?;
    if name
        .as_deref()
        .is_some_and(|value| value.len() > 256 || value.chars().any(char::is_control))
    {
        return Err(mem_core::error::usage(
            "artifact name exceeds 256 bytes or contains control characters",
        ));
    }
    let scope = sanitize_secret_field(&args.scope, "artifact scope", args.redact_secrets)?;
    let scope = scope::resolve_write_scope(&scope)?;
    let description = args
        .description
        .as_deref()
        .map(|value| sanitize_secret_field(value, "artifact description", args.redact_secrets))
        .transpose()?;
    if description
        .as_deref()
        .is_some_and(|value| value.len() > 65_536)
    {
        return Err(mem_core::error::usage(
            "artifact description exceeds 65536 bytes",
        ));
    }
    let tags = args
        .tags
        .as_deref()
        .map(parse_string_array)
        .transpose()?
        .map(|tags| {
            tags.into_iter()
                .map(|tag| sanitize_secret_field(&tag, "artifact tag", args.redact_secrets))
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    if tags.as_ref().is_some_and(|tags| {
        tags.len() > 100
            || tags.iter().map(String::len).sum::<usize>() > 65_536
            || tags
                .iter()
                .any(|tag| tag.len() > 1_024 || tag.chars().any(char::is_control))
    }) {
        return Err(mem_core::error::usage(
            "artifact tags exceed resource limits",
        ));
    }
    if let Some(path) = args.path.as_deref() {
        let path_value = path.to_string_lossy();
        validate_artifact_path(&path_value).map_err(anyhow::Error::msg)?;
        sanitize_secret_field(&path_value, "artifact path", false)?;
    }

    let entry = match args.from.as_deref() {
        Some(source) => add_artifact_from(
            &app.root,
            AddArtifactFrom {
                source,
                path: args.path.as_deref(),
                name,
                kind: artifact_kind(args.kind),
                scope,
                description,
                executable: args.executable,
                tags,
                force: args.force,
                allow_redaction: args.redact_secrets,
            },
        )?,
        None => {
            let path = args.path.as_deref().ok_or_else(|| {
                mem_core::error::usage("artifact add needs a store-relative PATH or --from <FILE>")
            })?;
            let artifact_file = validate_artifact_file(&app.root, &path.to_string_lossy())?;
            sanitize_secret_file(&artifact_file, "artifact file", args.redact_secrets)?;
            add_artifact(
                &app.root,
                AddArtifact {
                    path,
                    name,
                    kind: artifact_kind(args.kind),
                    scope,
                    description,
                    executable: args.executable,
                    tags,
                    force: args.force,
                    origin: None,
                },
            )?
        }
    };
    let companion = companion_skeleton(&entry, read_companions(app)?);
    print_json_pretty(&AddedArtifact {
        entry: &entry,
        companion,
    })
}

/// The output of `artifact show`: the manifest entry with what an agent needs
/// to run it.
#[derive(Serialize)]
struct ShownArtifact<'a> {
    #[serde(flatten)]
    entry: &'a ArtifactEntry,
    /// The file's location on this machine; absent when the manifest records
    /// a path that leaves the artifact tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    absolute_path: Option<PathBuf>,
    readiness: ArtifactReadiness,
    /// Absent when the store database cannot be read at this binary's schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    companions: Option<Vec<ArtifactCompanion>>,
}

/// The output of `artifact add`: the manifest entry and its companion memory.
#[derive(Serialize)]
struct AddedArtifact<'a> {
    #[serde(flatten)]
    entry: &'a ArtifactEntry,
    companion: CompanionSkeleton,
}

/// The companion memory of a new artifact (ADR 0010): the tag that links it,
/// the companions already saved, and, when there is none, the memory to save.
#[derive(Serialize)]
struct CompanionSkeleton {
    tag: String,
    /// Absent when the store database cannot be read at this binary's schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    existing: Option<Vec<ArtifactCompanion>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested: Option<SuggestedCompanion>,
}

/// The fields of a `mem save` for a companion memory. The content holds
/// placeholders in angle brackets for the agent to replace.
#[derive(Serialize)]
struct SuggestedCompanion {
    r#type: &'static str,
    name: String,
    scope: String,
    tags: Vec<String>,
    content: String,
}

fn companion_skeleton(
    entry: &ArtifactEntry,
    companions: Option<Vec<ArtifactCompanion>>,
) -> CompanionSkeleton {
    let tag = companion_tag(&entry.record.path);
    let existing = companions.map(|companions| {
        companions_of(&companions, &entry.record.path)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    });
    let suggested = existing
        .as_ref()
        .is_none_or(Vec::is_empty)
        .then(|| SuggestedCompanion {
            r#type: "reference",
            name: format!("{}_usage", slugify(&entry.short_name)),
            scope: entry.record.scope.clone(),
            tags: vec![tag.clone()],
            content: suggested_content(entry),
        });
    CompanionSkeleton {
        tag,
        existing,
        suggested,
    }
}

/// A Trigger / Action / Why outline of a companion memory. Its Why names the
/// project and commit the artifact came from when the manifest records them.
/// The source path stays in the manifest: in memory content it would be a
/// claim that `mem reconcile` checks, and fails, in every other checkout.
fn suggested_content(entry: &ArtifactEntry) -> String {
    let name = &entry.name;
    let origin = entry
        .record
        .origin
        .as_ref()
        .and_then(|origin| {
            let scope = origin.scope.as_deref()?;
            Some(match &origin.commit {
                Some(commit) => {
                    format!(
                        "; copied from {scope} at {}",
                        &commit[..commit.len().min(12)]
                    )
                }
                None => format!("; copied from {scope}"),
            })
        })
        .unwrap_or_default();
    format!(
        "Trigger: <the tasks that need {name}>. Action: run `mem artifact show {name}` for its \
         absolute path and readiness, then <how to run it, with its inputs and outputs>. \
         Why: <what it saves over writing it again>{origin}."
    )
}

/// The companion memories in the store, or `None` when its database is
/// missing or not at the schema this binary reads, which leaves them
/// unchecked rather than failing a command that needs only the manifest.
fn read_companions(app: &App) -> Result<Option<Vec<ArtifactCompanion>>> {
    if app.require_schema().is_err() {
        return Ok(None);
    }
    Ok(Some(load_companions(&app.read_conn()?)?))
}

fn artifact_kind(kind: ArtifactKindArg) -> ArtifactKind {
    match kind {
        ArtifactKindArg::Script => ArtifactKind::Script,
        ArtifactKindArg::Template => ArtifactKind::Template,
        ArtifactKindArg::Snippet => ArtifactKind::Snippet,
        ArtifactKindArg::Reference => ArtifactKind::Reference,
    }
}
