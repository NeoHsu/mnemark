//! Managed setup text that pins the installing release's skill version.
//!
//! The v6 policy block and the Claude Code hook command each embed the version
//! of the release that installed them, and every release since 0.10.0 writes
//! the same text around that version. Setup and doctor match the text around
//! the version, so `mem setup` can replace what an earlier release installed.
//! Changing that surrounding text needs a new policy marker or hook command
//! with its own upgrade path, as the older policy versions have.

pub(crate) const RELEASE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Splits managed text around the release version that it embeds once.
pub(super) fn split_at_version(text: &'static str) -> (&'static str, &'static str) {
    text.split_once(RELEASE_VERSION).unwrap_or((text, ""))
}

/// Whether `candidate` can be the version that a release embedded: it starts
/// with a digit and uses only the characters of a SemVer version.
pub(super) fn is_release_version(candidate: &str) -> bool {
    candidate.len() <= 64
        && candidate.starts_with(|c: char| c.is_ascii_digit())
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_release_versions() {
        for version in ["0.10.1", RELEASE_VERSION, "1.0.0-rc.1", "2.3.4+build.5"] {
            assert!(is_release_version(version), "{version}");
        }
        for candidate in ["", "v0.10.1", "latest", "0.10.1 ", "0.10`1", "0.10.1\n"] {
            assert!(!is_release_version(candidate), "{candidate:?}");
        }
    }
}
