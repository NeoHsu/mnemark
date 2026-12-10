//! Managed setup text that pins the installing release's skill version.
//!
//! The policy block and the Claude Code hook command each embed the version
//! of the release that installed them. Setup and doctor match the text around
//! that version, so `mem setup` can replace what an earlier release
//! installed. Releases 0.10.0 through 0.11.x wrote the v6 policy and a hook
//! that ran `mem contract` before prime; 0.12.x wrote the v7 policy and later
//! releases write the shorter v8, each with a hook that runs the prime gate
//! alone. `policy.rs` and `hook.rs` still recognize the earlier forms.
//! Changing the text around the version needs a new policy marker or hook
//! command with its own upgrade path, as those forms have.

use super::contract_floor::CONTRACT_FLOOR;

pub(crate) const RELEASE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether this release works with a skill, policy block, or session hook
/// that pins `pinned`. See [`accepts`].
pub(crate) fn release_accepts(pinned: &str) -> bool {
    accepts(pinned, RELEASE_VERSION, CONTRACT_FLOOR)
}

/// The oldest and newest version that this release accepts as pinned.
pub(crate) fn accepted_range() -> (String, &'static str) {
    let oldest = match plain_release(RELEASE_VERSION) {
        Some(release) => {
            let [major, minor] = applied_floor(release, CONTRACT_FLOOR);
            format!("{major}.{minor}.0")
        }
        None => RELEASE_VERSION.to_string(),
    };
    (oldest, RELEASE_VERSION)
}

/// Whether `release` works with what a skill of version `pinned` expects.
///
/// A release keeps every contract that the skill, policy block, and session
/// hook of its contract floor and later releases use (ADR 0009), so it
/// accepts a plain version from the floor's first release up to itself. A
/// newer pinned version may expect what this release lacks, and pre-release
/// or build labels promise nothing, so those must match exactly.
fn accepts(pinned: &str, release: &str, floor: [u64; 2]) -> bool {
    pinned == release
        || match (plain_release(pinned), plain_release(release)) {
            (Some(pinned), Some(release)) => {
                let [major, minor] = applied_floor(release, floor);
                [major, minor, 0] <= pinned && pinned <= release
            }
            _ => false,
        }
}

/// The floor that `release` applies. A source tree that raised the floor to
/// the minor release it prepares still carries the previous release's
/// version until the version bump, so until then it applies its own minor
/// release, as the previous release did.
fn applied_floor([major, minor, _]: [u64; 3], floor: [u64; 2]) -> [u64; 2] {
    floor.min([major, minor])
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
    fn a_release_accepts_plain_versions_back_to_its_contract_floor() {
        // A floor in the past keeps these versions out of the way of the
        // version bump.
        let floor = [0, 7];
        let cases = [
            // pinned, release, accepted
            ("0.7.0", "0.7.0", true),
            ("0.7.0", "0.7.3", true),
            ("0.7.2", "0.7.3", true),
            ("0.7.0", "0.8.0", true),
            ("0.7.7", "0.8.1", true),
            ("0.8.1", "0.8.1", true),
            ("0.7.0", "0.10.4", true),
            ("0.7.0-rc.1", "0.7.0-rc.1", true),
            // Text from before the floor may use what a later release broke.
            ("0.6.9", "0.7.0", false),
            ("0.6.2", "0.8.0", false),
            ("0.4.0", "0.7.0", false),
            // A newer version may expect what the release lacks.
            ("0.7.4", "0.7.3", false),
            ("0.8.0", "0.7.9", false),
            ("1.0.0", "0.8.0", false),
            // Labels promise nothing beyond an exact match.
            ("0.7.0-rc.1", "0.7.0", false),
            ("0.7.0", "0.7.1-rc.1", false),
            ("0.7.0+build.1", "0.7.1", false),
            ("0.7.0", "0.7.1+build.1", false),
            ("latest", "0.7.0", false),
            ("0.7", "0.7.0", false),
            ("", "0.7.0", false),
        ];
        for (pinned, release, accepted) in cases {
            assert_eq!(
                accepts(pinned, release, floor),
                accepted,
                "{pinned} -> {release}"
            );
        }
    }

    #[test]
    fn a_tree_before_its_floor_release_applies_its_own_minor_release() {
        // The floor is raised to 0.9 while the workspace still says 0.8.4.
        let floor = [0, 9];
        for (pinned, accepted) in [
            ("0.8.0", true),
            ("0.8.4", true),
            ("0.7.9", false),
            ("0.8.5", false),
            ("0.9.0", false),
        ] {
            assert_eq!(accepts(pinned, "0.8.4", floor), accepted, "{pinned}");
        }
    }

    #[test]
    fn this_release_reports_the_range_it_accepts() {
        let (oldest, newest) = accepted_range();
        assert_eq!(newest, RELEASE_VERSION);
        assert!(release_accepts(&oldest));
        assert!(release_accepts(newest));
        if let Some(release @ [major, minor, patch]) = plain_release(RELEASE_VERSION) {
            let [floor_major, floor_minor] = applied_floor(release, CONTRACT_FLOOR);
            assert_eq!(oldest, format!("{floor_major}.{floor_minor}.0"));
            assert!(!release_accepts(&format!("{major}.{minor}.{}", patch + 1)));
            assert!(!release_accepts(&format!("{major}.{}.0", minor + 1)));
            if floor_minor > 0 {
                let before = format!("{floor_major}.{}.999", floor_minor - 1);
                assert!(!release_accepts(&before), "{before}");
            }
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
