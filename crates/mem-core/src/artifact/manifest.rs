use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::atomic_file::atomic_write_private;
use crate::error;

const MANIFEST_FILE: &str = "manifest.toml";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ArtifactManifest {
    pub version: u64,
    #[serde(default)]
    pub artifacts: BTreeMap<String, BTreeMap<String, ArtifactRecord>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ArtifactRecord {
    pub path: String,
    pub kind: ArtifactKind,
    pub scope: String,
    pub checksum: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Where `artifact add --from` copied the file from. It stays last: TOML
    /// writes a table after the plain values of its parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ArtifactOrigin>,
}

/// The Git checkout a copied file came from: the project scope of its
/// `origin` remote, when it has one, the file's path inside the checkout,
/// and the commit the file matched, when it was tracked and unchanged.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ArtifactOrigin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Script,
    Template,
    Snippet,
    Reference,
}

impl ArtifactRecord {
    /// Whether two records register the same artifact: all but the times
    /// they were written, which differ when two machines register one file.
    fn registers_the_same(&self, other: &Self) -> bool {
        let timeless = |record: &Self| Self {
            created_at: None,
            updated_at: None,
            ..record.clone()
        };
        timeless(self) == timeless(other)
    }
}

/// What merging another store's manifest into this one changed here, by
/// artifact name.
#[derive(Debug, Default, Clone, Serialize, PartialEq, Eq)]
pub struct ManifestMerge {
    /// Registered by the other store alone.
    pub added: Vec<String>,
    /// Changed by the other store alone.
    pub updated: Vec<String>,
    /// Removed by the other store, and unchanged here.
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactEntry {
    pub name: String,
    pub short_name: String,
    pub group: String,
    #[serde(flatten)]
    pub record: ArtifactRecord,
}

/// A digest of the manifest file, or `none` when the store has none. The
/// graph projection records it, so an artifact change that reached the store
/// without a write to `memory.db` (a `git pull`, an `artifact add`) still
/// makes the projection stale.
pub fn manifest_digest(root: &Path) -> Result<String> {
    let path = root.join(MANIFEST_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("none".to_string()),
        _ => super::checksum::file_sha256(&path),
    }
}

impl ArtifactManifest {
    pub fn empty() -> Self {
        Self {
            version: 1,
            artifacts: BTreeMap::new(),
        }
    }

    pub fn load(root: &Path) -> Result<Option<Self>> {
        let path = root.join(MANIFEST_FILE);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(error::safety_violation(format!(
                    "refusing unsafe artifact manifest path: {}",
                    path.display()
                )));
            }
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if metadata.len() > 8_388_608 {
            return Err(error::safety_violation(
                "artifact manifest exceeds 8388608 bytes",
            ));
        }
        let content =
            fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        Self::parse(&content, &path.display().to_string()).map(Some)
    }

    /// Read a manifest from `content`. `origin` names where the text came
    /// from in the error for one that does not parse.
    pub fn parse(content: &str, origin: &str) -> Result<Self> {
        toml::from_str(content).map_err(|source| {
            error::integrity(format!("parse artifact manifest {origin}: {source}"))
        })
    }

    /// Merge `theirs` into `ours`, entry by entry. `base` is the manifest
    /// both descend from, when there is one. An artifact that one side alone
    /// registered, changed, or removed since the base ends up as that side
    /// has it; one that a side changed stays when the other removed it. The
    /// error names the artifacts that both sides registered or changed in
    /// different ways, which no rule here decides.
    pub fn merge(
        base: Option<&Self>,
        ours: &Self,
        theirs: &Self,
    ) -> std::result::Result<(Self, ManifestMerge), Vec<String>> {
        let record = |manifest: &Self, group: &str, name: &str| {
            manifest
                .artifacts
                .get(group)
                .and_then(|records| records.get(name))
                .cloned()
        };
        let keys = ours
            .artifacts
            .iter()
            .chain(&theirs.artifacts)
            .flat_map(|(group, records)| records.keys().map(move |name| (group, name)))
            .collect::<std::collections::BTreeSet<_>>();

        let mut merged = Self {
            version: ours.version.max(theirs.version),
            artifacts: BTreeMap::new(),
        };
        let mut changes = ManifestMerge::default();
        let mut conflicts = Vec::new();
        for (group, name) in keys {
            let full_name = format!("{group}.{name}");
            let before = base.and_then(|base| record(base, group, name));
            let unchanged = |side: &ArtifactRecord| {
                before
                    .as_ref()
                    .is_some_and(|before| side.registers_the_same(before))
            };
            let kept = match (record(ours, group, name), record(theirs, group, name)) {
                (Some(mine), Some(other)) if mine.registers_the_same(&other) => Some(mine),
                (Some(mine), Some(other)) if unchanged(&mine) => {
                    changes.updated.push(full_name);
                    Some(other)
                }
                (Some(mine), Some(other)) => {
                    if !unchanged(&other) {
                        conflicts.push(full_name);
                    }
                    Some(mine)
                }
                (Some(mine), None) if unchanged(&mine) => {
                    changes.removed.push(full_name);
                    None
                }
                (Some(mine), None) => Some(mine),
                (None, Some(other)) if unchanged(&other) => None,
                (None, Some(other)) => {
                    changes.added.push(full_name);
                    Some(other)
                }
                (None, None) => None,
            };
            if let Some(kept) = kept {
                merged
                    .artifacts
                    .entry(group.clone())
                    .or_default()
                    .insert(name.clone(), kept);
            }
        }
        if conflicts.is_empty() {
            Ok((merged, changes))
        } else {
            Err(conflicts)
        }
    }

    pub fn load_or_default(root: &Path) -> Result<Self> {
        Ok(Self::load(root)?.unwrap_or_else(Self::empty))
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
        let path = root.join(MANIFEST_FILE);
        let content = toml::to_string_pretty(self).context("serialize artifact manifest")?;
        if content.len() > 8_388_608 {
            return Err(error::safety_violation(
                "artifact manifest exceeds 8388608 bytes",
            ));
        }
        atomic_write_private(&path, content.as_bytes())
            .with_context(|| format!("write {}", path.display()))
    }

    pub fn entries(&self) -> Vec<ArtifactEntry> {
        let mut entries = Vec::new();
        for (group, records) in &self.artifacts {
            for (short_name, record) in records {
                entries.push(ArtifactEntry {
                    name: format!("{group}.{short_name}"),
                    short_name: short_name.clone(),
                    group: group.clone(),
                    record: record.clone(),
                });
            }
        }
        entries
    }

    pub fn find_entry(&self, reference: &str) -> Result<ArtifactEntry> {
        let entries = self.entries();
        if let Some(entry) = entries.iter().find(|entry| entry.name == reference) {
            return Ok(entry.clone());
        }
        let matches = entries
            .into_iter()
            .filter(|entry| entry.short_name == reference)
            .collect::<Vec<_>>();
        match matches.as_slice() {
            [entry] => Ok(entry.clone()),
            [] => Err(error::not_found(format!("artifact not found: {reference}"))),
            _ => Err(error::conflict(format!(
                "artifact reference is ambiguous: {reference}"
            ))),
        }
    }

    pub(super) fn find_entry_key(&self, reference: &str) -> Result<(String, String)> {
        let entry = self.find_entry(reference)?;
        Ok((entry.group, entry.short_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_entries() {
        let manifest: ArtifactManifest = toml::from_str(
            r#"
version = 1

[artifacts.scripts.ci-triage]
path = "artifacts/scripts/ci-triage.sh"
kind = "script"
scope = "global"
checksum = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
executable = true
"#,
        )
        .expect("manifest");

        let entry = manifest
            .find_entry("ci-triage")
            .expect("entry by short name");
        assert_eq!(entry.name, "scripts.ci-triage");
        assert_eq!(entry.record.kind, ArtifactKind::Script);
        assert_eq!(entry.record.origin, None);
    }

    fn record(path: &str, checksum_digit: char) -> ArtifactRecord {
        ArtifactRecord {
            path: path.to_string(),
            kind: ArtifactKind::Script,
            scope: "global".to_string(),
            checksum: format!("sha256:{}", checksum_digit.to_string().repeat(64)),
            description: None,
            executable: Some(true),
            tags: None,
            created_at: None,
            updated_at: None,
            origin: None,
        }
    }

    fn manifest(scripts: &[(&str, ArtifactRecord)]) -> ArtifactManifest {
        let mut manifest = ArtifactManifest::empty();
        for (name, record) in scripts {
            manifest
                .artifacts
                .entry("scripts".to_string())
                .or_default()
                .insert(name.to_string(), record.clone());
        }
        manifest
    }

    fn names(manifest: &ArtifactManifest) -> Vec<String> {
        manifest
            .entries()
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    }

    #[test]
    fn merge_keeps_what_each_side_registered_alone() {
        let shared = record("artifacts/scripts/shared.sh", 'a');
        let base = manifest(&[("shared", shared.clone())]);
        let ours = manifest(&[
            ("shared", shared.clone()),
            ("mine", record("artifacts/scripts/mine.sh", 'b')),
        ]);
        let theirs = manifest(&[
            ("shared", shared),
            ("other", record("artifacts/scripts/other.sh", 'c')),
        ]);

        let (merged, changes) =
            ArtifactManifest::merge(Some(&base), &ours, &theirs).expect("merge");
        assert_eq!(
            names(&merged),
            ["scripts.mine", "scripts.other", "scripts.shared"]
        );
        assert_eq!(changes.added, ["scripts.other"]);
        assert!(changes.updated.is_empty() && changes.removed.is_empty());

        // Two stores with no manifest in common merge the same way.
        let (merged, _) = ArtifactManifest::merge(None, &ours, &theirs).expect("merge");
        assert_eq!(merged.entries().len(), 3);
    }

    #[test]
    fn merge_applies_a_change_or_a_removal_that_one_side_made() {
        let old = record("artifacts/scripts/tool.sh", 'a');
        let new = record("artifacts/scripts/tool.sh", 'b');
        let gone = record("artifacts/scripts/gone.sh", 'c');
        let dropped = record("artifacts/scripts/dropped.sh", 'd');
        let base = manifest(&[
            ("tool", old.clone()),
            ("gone", gone.clone()),
            ("dropped", dropped.clone()),
        ]);
        // They changed `tool` and removed `gone`; we removed `dropped`.
        let ours = manifest(&[("tool", old), ("gone", gone)]);
        let theirs = manifest(&[("tool", new.clone()), ("dropped", dropped)]);

        let (merged, changes) =
            ArtifactManifest::merge(Some(&base), &ours, &theirs).expect("merge");
        assert_eq!(names(&merged), ["scripts.tool"]);
        assert_eq!(merged.find_entry("tool").expect("tool").record, new);
        assert_eq!(changes.updated, ["scripts.tool"]);
        assert_eq!(changes.removed, ["scripts.gone"]);
        assert!(changes.added.is_empty());
    }

    #[test]
    fn merge_keeps_a_change_over_a_removal() {
        let old = record("artifacts/scripts/tool.sh", 'a');
        let new = record("artifacts/scripts/tool.sh", 'b');
        let base = manifest(&[("tool", old)]);
        let changed = manifest(&[("tool", new.clone())]);
        let removed = manifest(&[]);

        let (merged, changes) =
            ArtifactManifest::merge(Some(&base), &changed, &removed).expect("merge");
        assert_eq!(merged.find_entry("tool").expect("tool").record, new);
        assert_eq!(changes, ManifestMerge::default());

        let (merged, changes) =
            ArtifactManifest::merge(Some(&base), &removed, &changed).expect("merge");
        assert_eq!(merged.find_entry("tool").expect("tool").record, new);
        assert_eq!(changes.added, ["scripts.tool"]);
    }

    #[test]
    fn merge_names_an_artifact_that_both_sides_registered_differently() {
        let ours = manifest(&[("tool", record("artifacts/scripts/tool.sh", 'a'))]);
        let theirs = manifest(&[("tool", record("artifacts/scripts/tool.sh", 'b'))]);
        assert_eq!(
            ArtifactManifest::merge(None, &ours, &theirs).expect_err("conflict"),
            ["scripts.tool"]
        );

        // The same file registered at two times is one registration.
        let mut later = record("artifacts/scripts/tool.sh", 'a');
        later.created_at = Some("2026-12-01T00:00:00Z".to_string());
        let theirs = manifest(&[("tool", later)]);
        let (merged, changes) = ArtifactManifest::merge(None, &ours, &theirs).expect("merge");
        assert_eq!(
            merged.find_entry("tool").expect("tool").record.created_at,
            None
        );
        assert_eq!(changes, ManifestMerge::default());
    }

    #[test]
    fn origin_round_trips_after_the_plain_values() {
        let mut manifest = ArtifactManifest::empty();
        manifest
            .artifacts
            .entry("scripts".to_string())
            .or_default()
            .insert(
                "xml-extract".to_string(),
                ArtifactRecord {
                    path: "artifacts/scripts/xml-extract.py".to_string(),
                    kind: ArtifactKind::Script,
                    scope: "global".to_string(),
                    checksum:
                        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                            .to_string(),
                    description: None,
                    executable: Some(true),
                    tags: Some(vec!["lang:python".to_string()]),
                    created_at: None,
                    updated_at: None,
                    origin: Some(ArtifactOrigin {
                        scope: Some("project:example/service".to_string()),
                        path: "tools/xml-extract.py".to_string(),
                        commit: None,
                    }),
                },
            );

        let text = toml::to_string_pretty(&manifest).expect("serialize manifest");
        let parsed: ArtifactManifest = toml::from_str(&text).expect("parse manifest");
        let entry = parsed.find_entry("xml-extract").expect("entry");
        let origin = entry.record.origin.expect("origin");
        assert_eq!(origin.scope.as_deref(), Some("project:example/service"));
        assert_eq!(origin.path, "tools/xml-extract.py");
        assert_eq!(origin.commit, None);
    }
}
