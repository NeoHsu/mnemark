use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;

use super::checksum::{file_sha256, is_executable};
use super::manifest::ArtifactEntry;
use super::path::validate_artifact_file;
use crate::db::ACTIVE_MEMORY_SQL;

/// The prefix of the tag that makes a `reference` memory the companion of an
/// artifact (ADR 0010).
pub const COMPANION_TAG_PREFIX: &str = "artifact:";

/// What follows the prefix in a companion tag: every artifact path starts so.
const ARTIFACT_PATH_START: &str = "artifacts/";

/// The tag that marks the companion memory of the artifact at `path`, such as
/// `artifact:artifacts/scripts/xml-extract.py`: the identifier the graph
/// gives the artifact's node.
pub fn companion_tag(path: &str) -> String {
    format!("{COMPANION_TAG_PREFIX}{path}")
}

/// The artifact path a companion tag names, or `None` for an ordinary tag
/// such as `artifact:gist` whose value does not start with `artifacts/`.
pub fn companion_tag_path(tag: &str) -> Option<&str> {
    tag.strip_prefix(COMPANION_TAG_PREFIX)
        .filter(|path| path.starts_with(ARTIFACT_PATH_START))
}

/// A current `reference` memory that a companion tag links to the artifact
/// at `path`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArtifactCompanion {
    pub id: String,
    pub name: String,
    pub scope: String,
    #[serde(skip)]
    pub path: String,
}

/// Every current `reference` memory tagged as the companion of an artifact,
/// once for each artifact path it names, ordered by path, scope, and name.
pub fn load_companions(conn: &Connection) -> Result<Vec<ArtifactCompanion>> {
    let prefix = companion_tag(ARTIFACT_PATH_START);
    let sql = format!(
        "SELECT DISTINCT memories.id, memories.name, COALESCE(memories.scope, 'global'), tag.value
         FROM memories, json_each(memories.tags) AS tag
         WHERE memories.type = 'reference'
           AND {ACTIVE_MEMORY_SQL}
           AND tag.type = 'text'
           AND substr(tag.value, 1, ?1) = ?2
         ORDER BY tag.value, 3, memories.name"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(rusqlite::params![prefix.len() as i64, prefix], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut companions = Vec::new();
    for row in rows {
        let (id, name, scope, tag) = row?;
        if let Some(path) = companion_tag_path(&tag) {
            companions.push(ArtifactCompanion {
                id,
                name,
                scope,
                path: path.to_string(),
            });
        }
    }
    Ok(companions)
}

/// The companions in `companions` of the artifact at `path`.
pub fn companions_of<'a>(
    companions: &'a [ArtifactCompanion],
    path: &str,
) -> Vec<&'a ArtifactCompanion> {
    companions
        .iter()
        .filter(|companion| companion.path == path)
        .collect()
}

/// A way the manifest and the companion memories drift apart. A warning
/// never changes the status of the check that reports it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArtifactWarning {
    pub code: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<String>,
    pub message: String,
}

/// The warnings for `entries` and `companions`: an artifact without a
/// companion memory, a companion whose scope differs from its artifact's,
/// and a companion that names no artifact in the manifest.
pub fn companion_warnings(
    entries: &[ArtifactEntry],
    companions: &[ArtifactCompanion],
) -> Vec<ArtifactWarning> {
    let mut by_path: BTreeMap<&str, Vec<&ArtifactCompanion>> = BTreeMap::new();
    for companion in companions {
        by_path
            .entry(companion.path.as_str())
            .or_default()
            .push(companion);
    }
    let mut warnings = Vec::new();
    for entry in entries {
        let path = entry.record.path.as_str();
        let Some(found) = by_path.get(path) else {
            warnings.push(ArtifactWarning {
                code: "artifact_without_companion",
                path: path.to_string(),
                artifact: Some(entry.name.clone()),
                memory: None,
                memory_scope: None,
                message: format!(
                    "no reference memory is tagged {}; save one that says when and how to use {}",
                    companion_tag(path),
                    entry.name
                ),
            });
            continue;
        };
        for companion in found
            .iter()
            .filter(|companion| companion.scope != entry.record.scope)
        {
            warnings.push(ArtifactWarning {
                code: "companion_scope_mismatch",
                path: path.to_string(),
                artifact: Some(entry.name.clone()),
                memory: Some(companion.name.clone()),
                memory_scope: Some(companion.scope.clone()),
                message: format!(
                    "companion memory {} is in {}, but artifact {} is in {}",
                    companion.name, companion.scope, entry.name, entry.record.scope
                ),
            });
        }
    }
    let paths = entries
        .iter()
        .map(|entry| entry.record.path.as_str())
        .collect::<BTreeSet<_>>();
    for companion in companions
        .iter()
        .filter(|companion| !paths.contains(companion.path.as_str()))
    {
        warnings.push(ArtifactWarning {
            code: "companion_without_artifact",
            path: companion.path.clone(),
            artifact: None,
            memory: Some(companion.name.clone()),
            memory_scope: Some(companion.scope.clone()),
            message: format!(
                "memory {} is tagged {}, but the manifest has no artifact at that path",
                companion.name,
                companion_tag(&companion.path)
            ),
        });
    }
    warnings
}

/// Whether an artifact can run as its manifest entry records it: `ready`
/// when its file is there, unchanged, and executable if it is recorded so.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArtifactReadiness {
    pub ready: bool,
    pub exists: bool,
    pub checksum_matches: bool,
    pub executable_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The readiness of the artifact `entry` names: its file is a regular file
/// inside the store, its checksum matches the manifest, and it has an
/// executable bit when it is recorded as executable. It never runs the file.
pub fn artifact_readiness(root: &Path, entry: &ArtifactEntry) -> Result<ArtifactReadiness> {
    let path = match validate_artifact_file(root, &entry.record.path) {
        Ok(path) => path,
        Err(error) => {
            return Ok(ArtifactReadiness {
                ready: false,
                exists: false,
                checksum_matches: false,
                executable_ok: false,
                problem: Some(format!("{error:#}")),
            });
        }
    };
    let checksum_matches = file_sha256(&path)? == entry.record.checksum;
    let executable_ok = entry.record.executable != Some(true) || is_executable(&path)?;
    let problem = if !checksum_matches {
        Some(format!(
            "the file no longer matches the manifest checksum; review it before running it, \
             then record it again with `mem artifact update {} --checksum`",
            entry.name
        ))
    } else if !executable_ok {
        Some("the manifest records the file as executable, but it has no executable bit".into())
    } else {
        None
    };
    Ok(ArtifactReadiness {
        ready: problem.is_none(),
        exists: true,
        checksum_matches,
        executable_ok,
        problem,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::{ArtifactKind, ArtifactRecord};

    fn entry(path: &str, scope: &str) -> ArtifactEntry {
        ArtifactEntry {
            name: "scripts.helper".to_string(),
            short_name: "helper".to_string(),
            group: "scripts".to_string(),
            record: ArtifactRecord {
                path: path.to_string(),
                kind: ArtifactKind::Script,
                scope: scope.to_string(),
                checksum: String::new(),
                description: None,
                executable: None,
                tags: None,
                created_at: None,
                updated_at: None,
                origin: None,
            },
        }
    }

    fn companion(name: &str, scope: &str, path: &str) -> ArtifactCompanion {
        ArtifactCompanion {
            id: name.to_string(),
            name: name.to_string(),
            scope: scope.to_string(),
            path: path.to_string(),
        }
    }

    #[test]
    fn companion_tags_name_only_artifact_paths() {
        let tag = companion_tag("artifacts/scripts/helper.sh");
        assert_eq!(tag, "artifact:artifacts/scripts/helper.sh");
        assert_eq!(
            companion_tag_path(&tag),
            Some("artifacts/scripts/helper.sh")
        );
        assert_eq!(companion_tag_path("artifact:gist"), None);
        assert_eq!(companion_tag_path("tool:artifacts/scripts/helper.sh"), None);
    }

    #[test]
    fn warnings_cover_missing_mismatched_and_orphaned_companions() {
        let entries = [
            entry("artifacts/scripts/helper.sh", "global"),
            entry("artifacts/scripts/lonely.sh", "global"),
        ];
        let companions = [
            companion(
                "helper_usage",
                "project:example/service",
                "artifacts/scripts/helper.sh",
            ),
            companion("gone_usage", "global", "artifacts/scripts/gone.sh"),
        ];

        let codes = companion_warnings(&entries, &companions)
            .into_iter()
            .map(|warning| (warning.code, warning.path))
            .collect::<Vec<_>>();

        assert_eq!(
            codes,
            [
                (
                    "companion_scope_mismatch",
                    "artifacts/scripts/helper.sh".to_string()
                ),
                (
                    "artifact_without_companion",
                    "artifacts/scripts/lonely.sh".to_string()
                ),
                (
                    "companion_without_artifact",
                    "artifacts/scripts/gone.sh".to_string()
                ),
            ]
        );
    }

    #[test]
    fn matching_companions_raise_no_warning() {
        let entries = [entry("artifacts/scripts/helper.sh", "global")];
        let companions = [companion(
            "helper_usage",
            "global",
            "artifacts/scripts/helper.sh",
        )];
        assert!(companion_warnings(&entries, &companions).is_empty());
    }
}
