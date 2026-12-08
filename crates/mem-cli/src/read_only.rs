use anyhow::Result;

use crate::cli_error::usage_error;
use crate::is_terminal_unsafe;

/// Names the environment variable an operator sets when this environment may
/// only read the store.
pub(crate) const PROPOSAL_HINT_ENV: &str = "MNEMARK_PROPOSAL_HINT";
const PROPOSAL_HINT_MAX_CHARS: usize = 1_000;

/// The process-wide read-only guard and the reason agents see for it.
#[derive(Debug, Default)]
pub(crate) struct ReadOnlyPolicy {
    /// Set by `--read-only`, `MNEMARK_READ_ONLY=true`, or a proposal hint.
    pub(crate) enforced: bool,
    /// The operator's instruction for proposing changes instead of writing
    /// them, normalized to one line.
    pub(crate) proposal_hint: Option<String>,
}

impl ReadOnlyPolicy {
    /// Read the proposal hint from the environment. A hint only adds
    /// enforcement: it can turn the guard on, never off.
    pub(crate) fn resolve(read_only_flag: bool) -> Result<Self> {
        let proposal_hint = match std::env::var_os(PROPOSAL_HINT_ENV) {
            None => None,
            Some(raw) => {
                let raw = raw.to_str().ok_or_else(|| {
                    usage_error(format!("{PROPOSAL_HINT_ENV} must be valid UTF-8"))
                })?;
                normalize_proposal_hint(raw)?
            }
        };
        Ok(Self {
            enforced: read_only_flag || proposal_hint.is_some(),
            proposal_hint,
        })
    }
}

/// Collapse the hint to one line of plain text. Control and bidirectional
/// formatting characters become spaces, so the hint cannot add lines to prime
/// output or hide text. A blank hint counts as unset; an oversized or
/// secret-like one is rejected rather than shown to every agent.
fn normalize_proposal_hint(raw: &str) -> Result<Option<String>> {
    let spaced: String = raw
        .chars()
        .map(|character| {
            if is_terminal_unsafe(character) {
                ' '
            } else {
                character
            }
        })
        .collect();
    let hint = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if hint.is_empty() {
        return Ok(None);
    }
    if hint.chars().count() > PROPOSAL_HINT_MAX_CHARS {
        return Err(usage_error(format!(
            "{PROPOSAL_HINT_ENV} cannot exceed {PROPOSAL_HINT_MAX_CHARS} characters"
        )));
    }
    if mem_core::util::strip_secrets(&hint)? != hint {
        return Err(mem_core::error::safety_violation(format!(
            "{PROPOSAL_HINT_ENV} contains a secret-like value; remove it from the environment"
        )));
    }
    Ok(Some(hint))
}

#[cfg(test)]
mod tests {
    use super::normalize_proposal_hint;
    use crate::cli_error::StructuredCommandError;
    use mem_core::error::{ErrorCode, MnemarkError};

    #[test]
    fn hint_is_collapsed_to_one_plain_line() {
        let hint = normalize_proposal_hint(
            "  Propose changes\nwith\tpropose_memory.\u{202e}\u{1b}[31m done  ",
        )
        .expect("valid hint");
        assert_eq!(
            hint.as_deref(),
            Some("Propose changes with propose_memory. [31m done")
        );
    }

    #[test]
    fn blank_hint_counts_as_unset() {
        assert_eq!(normalize_proposal_hint(" \n\t ").expect("blank"), None);
    }

    #[test]
    fn oversized_hint_is_a_usage_error() {
        let error = normalize_proposal_hint(&"x".repeat(1_001)).expect_err("too long");
        let structured = error
            .downcast_ref::<StructuredCommandError>()
            .expect("structured error");
        assert_eq!(structured.code(), "usage");
        assert!(normalize_proposal_hint(&"x".repeat(1_000)).is_ok());
    }

    #[test]
    fn secret_like_hint_is_rejected_without_echoing_it() {
        let secret = ["ghp", "_", "abcdefghijklmnop", "1234567890"].concat();
        let error = normalize_proposal_hint(&format!("propose with {secret}"))
            .expect_err("secret-like hint");
        let code = error
            .downcast_ref::<MnemarkError>()
            .map(MnemarkError::code)
            .expect("typed error");
        assert_eq!(code, ErrorCode::SafetyViolation);
        assert!(!format!("{error:#}").contains(&secret));
    }
}
