//! Near-duplicate detection between memory contents.
//!
//! A new memory is compared with existing ones before it is saved. The
//! comparison works on word pairs produced by the search analyzer, after the
//! `Trigger:` / `Action:` / `Why:` labels are removed, so two memories are
//! similar only when they share wording, not merely a format.

use std::collections::HashSet;

use anyhow::Result;

use crate::content_shape::without_labels;
use crate::index::TermAnalyzer;

/// Similarity at or above which a save is held back as a likely duplicate.
/// Calibrated with `SIMILARITY_CASES` in this module's tests.
pub const DUPLICATE_THRESHOLD: f64 = 0.45;

/// A text needs this many word pairs before "it is contained in the other
/// text" counts as evidence. Below it, a short phrase would match any longer
/// memory that happens to include the same few words.
const MIN_PAIRS_FOR_CONTAINMENT: usize = 8;

/// The comparable form of one text: its set of adjacent word pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pairs: HashSet<(String, String)>,
}

impl Fingerprint {
    /// How similar two texts are, in `0..=1`.
    ///
    /// The score is the Jaccard overlap of the word pairs. When the smaller
    /// text is long enough, the share of it found in the other text counts
    /// too, which catches a memory saved again with a clause removed or a
    /// sentence appended.
    pub fn similarity(&self, other: &Self) -> f64 {
        if self.pairs.is_empty() || other.pairs.is_empty() {
            return 0.0;
        }
        let shared = self.pairs.intersection(&other.pairs).count() as f64;
        let union = (self.pairs.len() + other.pairs.len()) as f64 - shared;
        let jaccard = shared / union;
        let smaller = self.pairs.len().min(other.pairs.len());
        if smaller < MIN_PAIRS_FOR_CONTAINMENT {
            return jaccard;
        }
        jaccard.max(shared / smaller as f64)
    }
}

/// Builds fingerprints with the analyzer the search index uses.
pub struct DuplicateDetector {
    analyzer: TermAnalyzer,
}

impl DuplicateDetector {
    pub fn new() -> Result<Self> {
        Ok(Self {
            analyzer: TermAnalyzer::new()?,
        })
    }

    pub fn fingerprint(&mut self, text: &str) -> Fingerprint {
        let terms = self.analyzer.terms(&without_labels(text));
        let pairs = match terms.as_slice() {
            [] => HashSet::new(),
            // One word has no pair; pair it with nothing so that two
            // one-word texts can still be compared.
            [only] => HashSet::from([(only.clone(), String::new())]),
            _ => terms
                .windows(2)
                .map(|pair| (pair[0].clone(), pair[1].clone()))
                .collect(),
        };
        Fingerprint { pairs }
    }

    pub fn similarity(&mut self, left: &str, right: &str) -> f64 {
        self.fingerprint(left).similarity(&self.fingerprint(right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONCISE: &str =
        "Trigger: user-facing replies. Action: answer concisely. Why: explicit preference.";
    const NO_EMOJI: &str =
        "Trigger: user-facing replies. Action: do not use emoji. Why: explicit preference.";
    const RUST_TESTS: &str = "Trigger: running Rust tests in this repository. Action: unset CC and CXX before cargo test. Why: the pinned C toolchain breaks native builds.";
    const SQL_FILTER: &str = "Trigger: filtering rows by id. Action: write WHERE id IN (1, 2) AND status IS NOT NULL. Why: the planner uses the index.";
    const RELEASE_APPROVAL: &str = "Trigger: publishing a production release. Action: require explicit approval after checks pass and record who approved it. Why: a published release cannot be withdrawn from downstream mirrors.";
    const DEPLOY_GATE_ZH: &str = "Trigger: 執行正式部署前。Action: 驗證備份、checksum 與回滾流程。Why: 部署前檢查可降低中斷風險。";

    /// Labeled pairs that fix the meaning of the threshold. A pair marked
    /// `true` is the same memory saved again and must be held back; a pair
    /// marked `false` is two different memories and must save without
    /// `--force`. Extend this table before changing the metric or threshold.
    const SIMILARITY_CASES: &[(&str, &str, &str, bool)] = &[
        // Different memories.
        (
            "documented examples share a trigger and a reason",
            CONCISE,
            NO_EMOJI,
            false,
        ),
        (
            "unrelated rules in the same format",
            RUST_TESTS,
            CONCISE,
            false,
        ),
        (
            "unrelated Chinese rules in the same format",
            "Trigger: 建立 GitHub Gist 時。Action: 預設使用 secret gist。Why: 使用者明確要求。",
            "Trigger: 執行測試或建置時。Action: 優先使用專案的 task runner。Why: 使用者明確要求。",
            false,
        ),
        (
            "a two-word label against a long memory",
            "IN PROGRESS",
            SQL_FILTER,
            false,
        ),
        ("two short fragments", "AND, OR, NOT", "IN PROGRESS", false),
        (
            "a short phrase that occurs inside a long memory",
            "explicit approval",
            RELEASE_APPROVAL,
            false,
        ),
        (
            "same trigger, different action",
            "Trigger: writing a commit message. Action: use Conventional Commits with a scope. Why: the changelog is generated from commits.",
            "Trigger: writing a commit message. Action: never add co-author trailers. Why: the user asked for a clean history.",
            false,
        ),
        (
            "unrelated long memories",
            RELEASE_APPROVAL,
            RUST_TESTS,
            false,
        ),
        ("different single words", "emoji", "checklist", false),
        (
            "Chinese and English versions of different rules",
            DEPLOY_GATE_ZH,
            RELEASE_APPROVAL,
            false,
        ),
        // The same memory saved again.
        ("identical text", RELEASE_APPROVAL, RELEASE_APPROVAL, true),
        (
            "letter case, punctuation, and spacing differ",
            RELEASE_APPROVAL,
            "trigger:  PUBLISHING a production release -- action: require explicit approval, after checks pass, and record who approved it; why: a published release cannot be withdrawn from downstream mirrors",
            true,
        ),
        (
            "labels removed",
            RELEASE_APPROVAL,
            "Publishing a production release. Require explicit approval after checks pass and record who approved it. A published release cannot be withdrawn from downstream mirrors.",
            true,
        ),
        (
            "reason dropped",
            RELEASE_APPROVAL,
            "Trigger: publishing a production release. Action: require explicit approval after checks pass and record who approved it.",
            true,
        ),
        (
            "sentence appended",
            RELEASE_APPROVAL,
            "Trigger: publishing a production release. Action: require explicit approval after checks pass and record who approved it. Why: a published release cannot be withdrawn from downstream mirrors. Confirmed again during the March incident review.",
            true,
        ),
        (
            "a few words replaced",
            RELEASE_APPROVAL,
            "Trigger: publishing a production release. Action: require written approval after checks pass and record who approved it. Why: a shipped release cannot be withdrawn from downstream mirrors.",
            true,
        ),
        (
            "Chinese memory with a clause appended",
            DEPLOY_GATE_ZH,
            "Trigger: 執行正式部署前。Action: 驗證備份、checksum 與回滾流程，並通知值班人員。Why: 部署前檢查可降低中斷風險。",
            true,
        ),
        ("the same single word", "emoji", "Emoji", true),
        (
            "the same short phrase",
            "do not use emoji",
            "Do NOT use emoji.",
            true,
        ),
    ];

    #[test]
    fn labeled_pairs_fall_on_the_expected_side_of_the_threshold() {
        let mut detector = DuplicateDetector::new().expect("detector");
        let mut failures = Vec::new();
        for (label, left, right, duplicate) in SIMILARITY_CASES {
            let score = detector.similarity(left, right);
            let reverse = detector.similarity(right, left);
            assert!((score - reverse).abs() < 1e-12, "{label}: not symmetric");
            if (score >= DUPLICATE_THRESHOLD) != *duplicate {
                failures.push(format!(
                    "{label}: score {score:.3}, expected duplicate={duplicate}"
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn labeled_pairs_keep_a_margin_around_the_threshold() {
        let mut detector = DuplicateDetector::new().expect("detector");
        let (mut highest_distinct, mut lowest_duplicate) = (0.0_f64, 1.0_f64);
        for (_, left, right, duplicate) in SIMILARITY_CASES {
            let score = detector.similarity(left, right);
            if *duplicate {
                lowest_duplicate = lowest_duplicate.min(score);
            } else {
                highest_distinct = highest_distinct.max(score);
            }
        }
        assert!(
            highest_distinct < DUPLICATE_THRESHOLD - 0.1,
            "highest distinct pair scores {highest_distinct:.3}"
        );
        assert!(
            lowest_duplicate > DUPLICATE_THRESHOLD + 0.1,
            "lowest duplicate pair scores {lowest_duplicate:.3}"
        );
    }

    #[test]
    fn structure_labels_do_not_count_as_shared_wording() {
        let mut detector = DuplicateDetector::new().expect("detector");
        let labeled =
            detector.fingerprint("Trigger: alpha beta. Action: gamma delta. Why: epsilon zeta.");
        let plain = detector.fingerprint("alpha beta. gamma delta. epsilon zeta.");
        let full_width =
            detector.fingerprint("Trigger：alpha beta。Action：gamma delta。Why：epsilon zeta。");

        assert_eq!(labeled, plain);
        assert_eq!(labeled, full_width);
        // The words themselves stay when they are not labels.
        assert_ne!(
            detector.fingerprint("explain why the trigger fired"),
            detector.fingerprint("explain the fired")
        );
    }

    #[test]
    fn empty_and_punctuation_only_texts_are_similar_to_nothing() {
        let mut detector = DuplicateDetector::new().expect("detector");

        assert_eq!(detector.similarity("", ""), 0.0);
        assert_eq!(detector.similarity("...", "!!!"), 0.0);
        assert_eq!(detector.similarity("", RELEASE_APPROVAL), 0.0);
    }

    #[test]
    fn containment_needs_enough_wording_in_the_shorter_text() {
        let mut detector = DuplicateDetector::new().expect("detector");
        let long =
            "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi";

        // Seven pairs: below the floor, so only the Jaccard overlap counts.
        let short = "alpha beta gamma delta epsilon zeta eta theta";
        assert!(detector.similarity(short, long) < DUPLICATE_THRESHOLD + 0.03);
        assert!((detector.similarity(short, long) - 7.0 / 15.0).abs() < 1e-12);
        // Eight pairs: the shorter text is wholly contained in the longer.
        let enough = "alpha beta gamma delta epsilon zeta eta theta iota";
        assert!((detector.similarity(enough, long) - 1.0).abs() < 1e-12);
    }
}
