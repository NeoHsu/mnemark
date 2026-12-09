//! Managed setup text that pins the installing release's skill version.
//!
//! The policy block and the Claude Code hook command each embed the version
//! of the release that installed them. Setup and doctor match the text around
//! that version, so `mem setup` can replace what an earlier release
//! installed. Releases 0.10.0 through 0.11.x wrote the v6 policy and a hook
//! that ran `mem contract` before prime; later releases write the v7 policy
//! and a hook that run the prime gate alone, and `policy.rs` and `hook.rs`
//! still recognize the earlier forms. Changing the text around the version
//! needs a new policy marker or hook command with its own upgrade path, as
//! those forms have.

pub(crate) const RELEASE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether this release works with a skill, policy block, or session hook
/// that pins `pinned`. See [`accepts`].
pub(crate) fn release_accepts(pinned: &str) -> bool {
    accepts(pinned, RELEASE_VERSION)
}

/// The oldest and newest version that this release accepts as pinned.
pub(crate) fn accepted_range() -> (String, &'static str) {
    let oldest = match plain_release(RELEASE_VERSION) {
        Some([major, minor, _]) => format!("{major}.{minor}.0"),
        None => RELEASE_VERSION.to_string(),
    };
    (oldest, RELEASE_VERSION)
}

/// Whether `release` works with what a skill of version `pinned` expects.
///
/// Every release keeps the CLI and JSON contracts of the earlier patches of
/// its minor release, so text that an earlier patch of the same minor
/// release installed keeps working until a new minor release. A newer pinned
/// version may expect what this release lacks, and pre-release or build
/// labels promise nothing, so those must match exactly.
fn accepts(pinned: &str, release: &str) -> bool {
    pinned == release
        || matches!(
            (plain_release(pinned), plain_release(release)),
            (Some([major, minor, patch]), Some([release_major, release_minor, release_patch]))
                if major == release_major && minor == release_minor && patch <= release_patch
        )
}

/// Returns the `MAJOR.MINOR.PATCH` core of a version, ignoring pre-release and
/// build labels.
pub(crate) fn version_core(version: &str) -> Option<[u64; 3]> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

/// The numbers of a version that carries no pre-release or build label.
fn plain_release(version: &str) -> Option<[u64; 3]> {
    if version.contains(['-', '+']) {
        return None;
    }
    version_core(version)
}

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
    fn reads_the_numeric_core_of_a_version() {
        assert_eq!(version_core("0.10.1"), Some([0, 10, 1]));
        assert_eq!(version_core("1.2.3-rc.1+build.5"), Some([1, 2, 3]));
        for malformed in ["", "1.2", "1.2.3.4", "v1.2.3", "1..3", "1.2.x", "1.2.+3"] {
            assert_eq!(version_core(malformed), None, "{malformed}");
        }
    }

    #[test]
    fn a_release_accepts_earlier_patches_of_its_minor_release() {
        let cases = [
            // pinned, release, accepted
            ("0.12.0", "0.12.0", true),
            ("0.12.0", "0.12.3", true),
            ("0.12.2", "0.12.3", true),
            ("1.4.0", "1.4.9", true),
            ("0.12.0-rc.1", "0.12.0-rc.1", true),
            // A newer patch may expect what the release lacks.
            ("0.12.4", "0.12.3", false),
            // Another minor or major release may change the contracts.
            ("0.11.9", "0.12.0", false),
            ("0.12.0", "0.13.0", false),
            ("0.13.0", "0.12.9", false),
            ("1.4.0", "1.5.0", false),
            ("0.12.0", "1.12.0", false),
            // Labels promise nothing beyond an exact match.
            ("0.12.0-rc.1", "0.12.0", false),
            ("0.12.0", "0.12.1-rc.1", false),
            ("0.12.0+build.1", "0.12.1", false),
            ("0.12.0", "0.12.1+build.1", false),
            ("latest", "0.12.0", false),
            ("0.12", "0.12.0", false),
            ("", "0.12.0", false),
        ];
        for (pinned, release, accepted) in cases {
            assert_eq!(accepts(pinned, release), accepted, "{pinned} -> {release}");
        }
    }

    #[test]
    fn this_release_reports_the_range_it_accepts() {
        let (oldest, newest) = accepted_range();
        assert_eq!(newest, RELEASE_VERSION);
        assert!(release_accepts(&oldest));
        assert!(release_accepts(newest));
        if let Some([major, minor, patch]) = plain_release(RELEASE_VERSION) {
            assert_eq!(oldest, format!("{major}.{minor}.0"));
            assert!(!release_accepts(&format!("{major}.{minor}.{}", patch + 1)));
            assert!(!release_accepts(&format!("{major}.{}.0", minor + 1)));
        } else {
            assert_eq!(oldest, RELEASE_VERSION);
        }
    }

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
