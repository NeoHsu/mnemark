//! Which coding agent this process writes for.
//!
//! `MNEMARK_ACTOR` names it outright. Without it, the name is read from the
//! environment that an agent gives the commands it runs: each platform that
//! sets a variable of its own is listed in the platform table. Nothing here
//! asks the agent to pass its name, so an agent that follows the skill needs
//! no instruction to be recorded.

use std::ffi::OsString;

use crate::commands::PLATFORMS;

/// Names the actor of this process. An empty value records none, which also
/// turns the detection off.
pub(crate) const ACTOR_ENV: &str = "MNEMARK_ACTOR";

/// The actor of this process, if one is named or detected. The name is not
/// checked here: an invalid one fails the commands that write.
pub(crate) fn resolve() -> Option<String> {
    resolve_from(|name| std::env::var_os(name))
}

fn resolve_from(env: impl Fn(&str) -> Option<OsString>) -> Option<String> {
    if let Some(named) = env(ACTOR_ENV) {
        let named = named.to_string_lossy().trim().to_string();
        return (!named.is_empty()).then_some(named);
    }
    // An agent started from inside another leaves both of their variables
    // set, and nothing tells which one runs this command: record neither.
    let mut detected = PLATFORMS.iter().filter(|platform| {
        platform
            .session_env
            .and_then(&env)
            .is_some_and(|value| !value.is_empty())
    });
    match (detected.next(), detected.next()) {
        (Some(platform), None) => Some(platform.name.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_with(vars: &[(&str, &str)]) -> Option<String> {
        resolve_from(|name| {
            vars.iter()
                .find(|(var, _)| *var == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn an_agent_is_known_by_the_variable_it_sets() {
        assert_eq!(resolve_with(&[]), None);
        for (var, actor) in [
            ("CLAUDECODE", "claude-code"),
            ("CODEX_THREAD_ID", "codex"),
            ("PI_CODING_AGENT", "pi"),
        ] {
            assert_eq!(resolve_with(&[(var, "1")]).as_deref(), Some(actor));
            assert_eq!(resolve_with(&[(var, "")]), None);
        }
    }

    #[test]
    fn two_agents_at_once_name_no_actor() {
        assert_eq!(
            resolve_with(&[("CLAUDECODE", "1"), ("CODEX_THREAD_ID", "t")]),
            None
        );
    }

    #[test]
    fn the_named_actor_wins_over_the_detected_one() {
        let vars = [("CLAUDECODE", "1"), (ACTOR_ENV, " release-bot ")];
        assert_eq!(resolve_with(&vars).as_deref(), Some("release-bot"));
        // An empty name records no actor at all.
        assert_eq!(resolve_with(&[("CLAUDECODE", "1"), (ACTOR_ENV, "")]), None);
        // An invalid name is kept, so that a write can refuse it.
        assert_eq!(
            resolve_with(&[(ACTOR_ENV, "Not Valid")]).as_deref(),
            Some("Not Valid")
        );
    }
}
