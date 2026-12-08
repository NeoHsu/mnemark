use super::super::*;
use super::schema::schema_names;
use crate::cli_error::version_mismatch_error;

const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Installs the skill embedded in this binary and replaces the policy block and
/// session hook that pin another release; the caller names its own platform.
const SETUP_COMMAND: &str = "mem setup <platform>";

/// How the version that a skill, policy, or hook pins relates to this binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mismatch {
    /// The caller pins an older release, so setup installs the matching skill.
    SkillOlder,
    /// This binary predates the caller, so `mem` itself needs the upgrade.
    CliOlder,
    /// The versions do not order, such as a malformed or pre-release version.
    Unordered,
}

/// What a caller whose version differs from this binary should do.
struct MismatchAdvice {
    message: String,
    recommended_action: String,
    update_command: Option<&'static str>,
}

/// Returns the `MAJOR.MINOR.PATCH` core of a version, ignoring pre-release and
/// build labels.
fn version_core(version: &str) -> Option<[u64; 3]> {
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

fn classify(skill_version: &str, cli_version: &str) -> Mismatch {
    match (version_core(skill_version), version_core(cli_version)) {
        (Some(skill), Some(cli)) if skill < cli => Mismatch::SkillOlder,
        (Some(skill), Some(cli)) if skill > cli => Mismatch::CliOlder,
        _ => Mismatch::Unordered,
    }
}

/// Advises the side of a mismatch that is older. Installing the skill that
/// matches an older binary would downgrade the skill, so a binary older than
/// its caller suggests no command.
fn mismatch_advice(skill_version: &str) -> MismatchAdvice {
    let relation = match classify(skill_version, CLI_VERSION) {
        Mismatch::CliOlder => {
            return MismatchAdvice {
                message: format!(
                    "mem {CLI_VERSION} is older than mnemark skill {skill_version}; upgrade \
                     mem, or restart the agent if PATH still resolves an older mem"
                ),
                recommended_action: format!(
                    "upgrade mem to {skill_version} with the installer that manages it; if \
                     it is already upgraded, restart the agent so PATH resolves the new \
                     binary. Do not install an older skill to match this mem"
                ),
                update_command: None,
            };
        }
        Mismatch::SkillOlder => "is older than",
        Mismatch::Unordered => "does not match",
    };
    MismatchAdvice {
        message: format!(
            "mnemark skill {skill_version} {relation} mem {CLI_VERSION}; rerun \
             `{SETUP_COMMAND}` for each wired agent"
        ),
        recommended_action: format!(
            "rerun `{SETUP_COMMAND}` for each agent wired with setup, after previewing it \
             with --dry-run; it installs the skill for mem {CLI_VERSION} and replaces the \
             policy block and session hook. If `npx skills add` installed the skill, rerun \
             it for v{CLI_VERSION} instead. Then rerun this gate in a new agent session"
        ),
        update_command: Some(SETUP_COMMAND),
    }
}

pub(crate) fn cmd_contract(args: ContractArgs) -> Result<()> {
    let skill_version = args.skill_version.as_deref();
    let advice = skill_version
        .filter(|version| *version != CLI_VERSION)
        .map(mismatch_advice);
    let skill_compatibility = skill_version.map(|skill_version| {
        json!({
            "cli_version": CLI_VERSION,
            "skill_version": skill_version,
            "target_version": CLI_VERSION,
            "compatible": advice.is_none(),
            "recommended_action": advice
                .as_ref()
                .map_or("proceed", |advice| advice.recommended_action.as_str()),
            "update_command": advice.as_ref().and_then(|advice| advice.update_command)
        })
    });

    print_json_pretty(&json!({
        "status": "ok",
        "contract_version": CLI_OUTPUT_CONTRACT_VERSION,
        "cli_version": CLI_VERSION,
        "compatibility": {
            "successful_json": "required fields remain compatible within a minor release; additive fields are allowed",
            "json_errors": "versioned by contract_version and emitted only with --json-errors",
            "pre_1_0_breaking_changes": "may occur only in a documented minor release"
        },
        "json_errors": {
            "version": CLI_OUTPUT_CONTRACT_VERSION,
            "required_fields": ["status", "contract_version", "code", "message", "exit_code", "retryable"],
            "optional_fields": ["details"],
            "known_codes": [
                "cli_parse_error",
                "command_failed",
                "compatibility",
                "conflict",
                "index_stale_after_write",
                "integrity",
                "not_found",
                "safety_violation",
                "usage",
                "version_mismatch"
            ]
        },
        "schemas": {
            "store": supported_schema_version(),
            "bundle": super::super::bundle::BUNDLE_FORMAT_VERSION,
            "workflow": mem_core::workflow::WORKFLOW_SCHEMA_VERSION,
            "graph": mem_core::graph::GRAPH_SCHEMA_VERSION,
            "benchmark_report": BENCHMARK_REPORT_CONTRACT_VERSION
        },
        "published_schemas": schema_names(),
        "skill_compatibility": skill_compatibility
    }))?;

    match (skill_version, advice) {
        (Some(skill_version), Some(advice)) => Err(version_mismatch_error(
            skill_version,
            advice.message,
            &advice.recommended_action,
            advice.update_command,
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_numeric_core_of_a_version() {
        assert_eq!(version_core("0.11.2"), Some([0, 11, 2]));
        assert_eq!(version_core("1.2.3-rc.1+build.5"), Some([1, 2, 3]));
        for malformed in ["", "1.2", "1.2.3.4", "v1.2.3", "1..3", "1.2.x", "1.2.+3"] {
            assert_eq!(version_core(malformed), None, "{malformed}");
        }
    }

    #[test]
    fn orders_the_pinned_version_against_the_cli() {
        assert_eq!(classify("0.10.1", "0.11.0"), Mismatch::SkillOlder);
        assert_eq!(classify("0.9.10", "0.10.0"), Mismatch::SkillOlder);
        assert_eq!(classify("0.12.0", "0.11.9"), Mismatch::CliOlder);
        assert_eq!(classify("1.0.0", "0.99.99"), Mismatch::CliOlder);
        assert_eq!(classify("0.11.2-rc.1", "0.11.2"), Mismatch::Unordered);
        assert_eq!(classify("latest", "0.11.2"), Mismatch::Unordered);
    }

    #[test]
    fn suggests_setup_only_when_the_cli_is_not_older() {
        let older_skill = mismatch_advice("0.0.1");
        assert_eq!(older_skill.update_command, Some(SETUP_COMMAND));
        assert!(older_skill.message.contains("is older than mem"));

        let newer_skill = mismatch_advice("999.0.0");
        assert_eq!(newer_skill.update_command, None);
        assert!(
            newer_skill
                .recommended_action
                .starts_with("upgrade mem to 999.0.0")
        );

        let malformed = mismatch_advice("latest");
        assert_eq!(malformed.update_command, Some(SETUP_COMMAND));
        assert!(malformed.message.contains("does not match mem"));
    }
}
