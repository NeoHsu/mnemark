mod checksum;
mod companion;
mod manifest;
mod operations;
mod origin;
mod path;

pub use checksum::{artifact_file_checksum, artifact_file_is_executable};
pub use companion::{
    ArtifactCompanion, ArtifactReadiness, ArtifactWarning, COMPANION_TAG_PREFIX,
    artifact_readiness, companion_tag, companion_tag_path, companion_warnings, companions_of,
    load_companions,
};
pub use manifest::{
    ArtifactEntry, ArtifactKind, ArtifactManifest, ArtifactOrigin, ArtifactRecord, ManifestMerge,
    manifest_digest,
};
pub use operations::{
    AddArtifact, AddArtifactFrom, ArtifactCheckReport, ArtifactChecksumMismatch, ArtifactPathIssue,
    add_artifact, add_artifact_from, check_artifacts, remove_artifact, update_artifact_checksum,
};
pub use origin::detect_origin;
pub use path::{validate_artifact_file, validate_artifact_path};
