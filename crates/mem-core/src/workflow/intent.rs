//! Finding the workflows that fit the intent of a task.
//!
//! An intent is the few words an agent has for what it is about to do, such
//! as `release mnemark`. A workflow fits when it carries the intent as an
//! `intent:` or `workflow:` tag, holds it verbatim, or shares enough of its
//! words. Words are the terms of the search analyzer, so Chinese is split
//! into words and case is ignored, but the search index is not read: a find
//! works on a store whose index is stale or missing.
//!
//! The two constants below are calibrated by this module's tests: an intent
//! such as `fix the failing unit test` must not return a deploy runbook whose
//! steps mention tests, and a runbook that holds one of two equally rare
//! words must not fit.

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::{matches_intent, rank, retain_scope};
use crate::db::Memory;
use crate::index::TermAnalyzer;

/// The share of an intent's weighted words that a workflow must hold to fit
/// by its words alone. One of two equally rare words is not enough; two of
/// three are.
pub const MIN_INTENT_FIT: f64 = 0.6;

/// What a word found only in the runbook's content counts, against `1.0` for
/// one in its name, description, or tags: the name says what a runbook is
/// for, while its steps mention much that it is not about. A runbook fits by
/// its content alone only when it holds nearly every word of the intent.
const CONTENT_ONLY_WORD: f64 = 0.7;

/// The distinct words of one workflow, by where they occur.
struct Words {
    /// Words of the name, the description, and the tags.
    heading: HashSet<String>,
    /// Words of the runbook itself.
    content: HashSet<String>,
}

impl Words {
    fn of(analyzer: &mut TermAnalyzer, memory: &Memory) -> Self {
        let mut heading = HashSet::new();
        for text in [
            Some(memory.name.as_str()),
            memory.description.as_deref(),
            Some(memory.tags.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            heading.extend(analyzer.terms(text));
        }
        let content = memory
            .content
            .as_deref()
            .map(|content| analyzer.terms(content).into_iter().collect())
            .unwrap_or_default();
        Self { heading, content }
    }

    fn holds(&self, word: &str) -> bool {
        self.heading.contains(word) || self.content.contains(word)
    }
}

/// The weight of a word that `held_by` of `total` workflows hold: the
/// inverse document frequency that BM25 uses, which stays positive for a
/// word that every workflow holds.
fn rarity(held_by: usize, total: usize) -> f64 {
    let (held_by, total) = (held_by as f64, total as f64);
    (1.0 + (total - held_by + 0.5) / (held_by + 0.5)).ln()
}

/// The distinct words of an intent, each with the weight it carries.
///
/// A word weighs more the fewer workflows hold it, so `the` and the name of
/// a project that many runbooks mention decide little, and the word that
/// names the task decides most. A word that no workflow holds weighs the
/// average of the others: one unfamiliar word among three does not hide a
/// runbook that holds the other two, but it still counts as missing.
struct IntentWords {
    weights: Vec<(String, f64)>,
    total: f64,
}

impl IntentWords {
    fn new(analyzer: &mut TermAnalyzer, intent: &str, workflows: &[Words]) -> Self {
        let mut seen = HashSet::new();
        let words = analyzer
            .terms(intent)
            .into_iter()
            .filter(|word| seen.insert(word.clone()))
            .collect::<Vec<_>>();
        let known = words
            .iter()
            .map(|word| {
                let held_by = workflows
                    .iter()
                    .filter(|workflow| workflow.holds(word))
                    .count();
                (held_by > 0).then(|| rarity(held_by, workflows.len()))
            })
            .collect::<Vec<_>>();
        let familiar = known.iter().flatten().count();
        let unfamiliar = if familiar == 0 {
            1.0
        } else {
            known.iter().flatten().sum::<f64>() / familiar as f64
        };
        let weights = words
            .into_iter()
            .zip(known)
            .map(|(word, weight)| (word, weight.unwrap_or(unfamiliar)))
            .collect::<Vec<_>>();
        let total = weights.iter().map(|(_, weight)| weight).sum();
        Self { weights, total }
    }

    /// The share of the intent's weight that `workflow` holds, in `0..=1`,
    /// with a word found only in the content counted for less.
    fn fit(&self, workflow: &Words) -> f64 {
        if self.total <= 0.0 {
            return 0.0;
        }
        let held = self
            .weights
            .iter()
            .map(|(word, weight)| {
                if workflow.heading.contains(word) {
                    *weight
                } else if workflow.content.contains(word) {
                    weight * CONTENT_ONLY_WORD
                } else {
                    0.0
                }
            })
            .sum::<f64>();
        held / self.total
    }
}

/// The workflows among `workflows` that fit `intent`, best first.
///
/// `workflows` is every current workflow of the store, which is what the
/// weight of a word is measured against; `scope_filter` then keeps the ones
/// in scope. A workflow fits when it carries the intent as an `intent:` or
/// `workflow:` tag or holds it verbatim, which counts as holding all of it,
/// or when it holds at least [`MIN_INTENT_FIT`] of the intent's weighted
/// words. Results are ordered by how much of the intent they hold, in
/// tenths, and within one tenth by [`rank`]: project scope, confidence, and
/// tag and name matches. A blank intent fits every workflow.
pub fn find(
    mut workflows: Vec<Memory>,
    intent: &str,
    scope_filter: Option<&[String]>,
) -> Result<Vec<Memory>> {
    let mut analyzer = TermAnalyzer::new()?;
    let words = workflows
        .iter()
        .map(|workflow| Words::of(&mut analyzer, workflow))
        .collect::<Vec<_>>();
    let intent_words = IntentWords::new(&mut analyzer, intent, &words);

    let mut fits = HashMap::new();
    for (workflow, words) in workflows.iter().zip(&words) {
        fits.insert(workflow.id.clone(), intent_words.fit(words));
    }
    retain_scope(&mut workflows, scope_filter);

    let mut found = workflows
        .into_iter()
        .filter_map(|workflow| {
            let fit = if matches_intent(&workflow, intent) {
                1.0
            } else {
                fits.get(&workflow.id).copied().unwrap_or_default()
            };
            if fit < MIN_INTENT_FIT {
                return None;
            }
            let tenths = (fit * 10.0).round() as i64;
            let rank = rank(&workflow, intent, scope_filter);
            Some((tenths, rank, workflow))
        })
        .collect::<Vec<_>>();
    // The sort is stable, so equal workflows keep the order they came in.
    found.sort_by_key(|(tenths, rank, _)| std::cmp::Reverse((*tenths, *rank)));
    Ok(found.into_iter().map(|(_, _, workflow)| workflow).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workflow(name: &str, scope: &str, tags: &str, description: &str, content: &str) -> Memory {
        Memory {
            id: name.to_string(),
            r#type: "workflow".to_string(),
            name: name.to_string(),
            description: (!description.is_empty()).then(|| description.to_string()),
            content: Some(content.to_string()),
            tags: tags.to_string(),
            scope: scope.to_string(),
            source: "agent".to_string(),
            confidence: "high".to_string(),
            protected: false,
            created_at: "2026-12-11T00:00:00Z".to_string(),
            updated_at: "2026-12-11T00:00:00Z".to_string(),
            expires_at: None,
            valid_until: None,
            superseded_by: None,
            version: 1,
            access_count: 0,
            last_accessed_at: None,
            origin: "direct".to_string(),
            origin_ref: None,
            user_confirmed_at: None,
        }
    }

    /// A store with a release runbook, an upgrade runbook that mentions a
    /// release, a deploy runbook, and a review runbook.
    fn store() -> Vec<Memory> {
        vec![
            workflow(
                "tool_global_upgrade",
                "global",
                r#"["workflow:tool-global-upgrade","intent:upgrade-tool"]"#,
                "",
                "goal: Upgrade the global tool to the newest verified release.\n\
                 steps:\n  - id: check\n    check: the installed version is older\n",
            ),
            workflow(
                "tool_release",
                "project:example/tool",
                r#"["workflow:tool_release","intent:release","project:example/tool"]"#,
                "Release runbook for the tool repository",
                "goal: Publish a version of the tool.\n\
                 steps:\n  - id: bump\n    run: scripts/bump-version.py\n",
            ),
            workflow(
                "service_server_deploy",
                "project:example/service",
                r#"["workflow:service-deploy","project:example/service"]"#,
                "",
                "goal: Deploy the service to the staging server.\n\
                 steps:\n  - id: build\n    run: scripts/build.sh\n  - id: test\n    check: the unit test suite passes\n",
            ),
            workflow(
                "pull_request_comment_review",
                "global",
                r#"["workflow:pr-review"]"#,
                "",
                "goal: Review the comments on a pull request and reply to each.\n\
                 steps:\n  - id: list\n    run: gh pr view --comments\n",
            ),
        ]
    }

    fn names(found: &[Memory]) -> Vec<&str> {
        found.iter().map(|memory| memory.name.as_str()).collect()
    }

    #[test]
    fn an_intent_of_several_words_fits_without_occurring_verbatim() {
        let found = find(store(), "release tool", None).expect("find");
        assert_eq!(
            names(&found),
            ["tool_release", "tool_global_upgrade"],
            "the runbook named for both words comes before the one that mentions a release"
        );

        let found = find(store(), "deploy the service to the server", None).expect("find");
        assert_eq!(names(&found), ["service_server_deploy"]);

        let found = find(store(), "review PR comments", None).expect("find");
        assert_eq!(names(&found), ["pull_request_comment_review"]);
    }

    #[test]
    fn an_intent_that_shares_only_a_common_or_passing_word_fits_nothing() {
        // `the` is in every runbook, and `test` and `unit` only in one step.
        let found = find(store(), "fix the failing unit test in parser", None).expect("find");
        assert_eq!(names(&found), [] as [&str; 0]);

        let found = find(store(), "the", None).expect("find");
        assert_eq!(
            names(&found).len(),
            4,
            "a word that occurs verbatim still fits, as it did before words were compared"
        );
    }

    #[test]
    fn one_unfamiliar_word_among_three_does_not_hide_a_workflow() {
        let found = find(store(), "upgrade tool everywhere", None).expect("find");
        assert_eq!(names(&found).first(), Some(&"tool_global_upgrade"));

        // Half of the intent is unfamiliar: the one familiar word is not enough.
        let found = find(store(), "upgrade everywhere", None).expect("find");
        assert_eq!(names(&found), [] as [&str; 0]);
    }

    #[test]
    fn one_of_two_equally_rare_words_is_not_enough() {
        // Each word names one runbook, and no runbook holds both.
        let found = find(store(), "deploy review", None).expect("find");
        assert_eq!(names(&found), [] as [&str; 0]);
    }

    #[test]
    fn words_found_only_in_the_content_must_cover_nearly_all_of_the_intent() {
        // Both words are in the steps of the deploy runbook, and nowhere in
        // its name, description, or tags.
        let found = find(store(), "unit suite", None).expect("find");
        assert_eq!(names(&found), ["service_server_deploy"]);
        // With a third word that it lacks, its content no longer fits.
        let found = find(store(), "unit suite coverage", None).expect("find");
        assert_eq!(names(&found), [] as [&str; 0]);
    }

    #[test]
    fn scope_orders_workflows_that_hold_the_intent_equally_well() {
        let mut workflows = store();
        workflows.push(workflow(
            "tool_release_notes",
            "global",
            r#"["workflow:tool-release-notes"]"#,
            "",
            "goal: Write the notes of a tool release.\nsteps:\n  - id: draft\n    manual: draft\n",
        ));
        let scopes = ["global".to_string(), "project:example/tool".to_string()];

        let found = find(workflows.clone(), "tool release", Some(&scopes)).expect("find");
        assert_eq!(
            names(&found)[..2],
            ["tool_release", "tool_release_notes"],
            "both hold the intent in their names; the project's runbook comes first"
        );

        let other = ["global".to_string(), "project:example/other".to_string()];
        let found = find(workflows, "tool release", Some(&other)).expect("find");
        assert!(
            !names(&found).contains(&"tool_release"),
            "a workflow of another project is out of scope"
        );
    }

    #[test]
    fn chinese_intents_are_compared_word_by_word() {
        let workflows = vec![
            workflow(
                "production_deploy_gate",
                "global",
                r#"["workflow:deploy-gate"]"#,
                "",
                "goal: 執行正式部署前，驗證備份、checksum 與回滾流程。\nsteps:\n  - id: backup\n    check: 備份已完成\n",
            ),
            workflow(
                "weekly_report",
                "global",
                r#"["workflow:weekly-report"]"#,
                "",
                "goal: 整理每週報告並寄給團隊。\nsteps:\n  - id: collect\n    manual: 收集資料\n",
            ),
        ];

        let found = find(workflows.clone(), "部署前驗證備份", None).expect("find");
        assert_eq!(names(&found), ["production_deploy_gate"]);
        // Simplified characters find the traditional text.
        let found = find(workflows, "验证备份", None).expect("find");
        assert_eq!(names(&found), ["production_deploy_gate"]);
    }

    #[test]
    fn a_blank_intent_fits_every_workflow_in_scope() {
        assert_eq!(find(store(), "  ", None).expect("find").len(), 4);
        let scopes = ["global".to_string()];
        assert_eq!(find(store(), "", Some(&scopes)).expect("find").len(), 2);
        assert_eq!(find(store(), "!!!", None).expect("find").len(), 0);
    }
}
