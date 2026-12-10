use super::super::*;
use super::platform::HookFormat;
use super::versioned::{is_release_version, split_at_version};

pub(crate) const LEGACY_SILENT_HOOK_COMMAND: &str = "mem prime 2>/dev/null || true";
pub(crate) const LEGACY_HOOK_COMMAND: &str = "mem prime 2>&1 || { status=$?; printf '\\n[mnemark unavailable: mem prime failed with exit %s; continue without memory reads or writes]\\n' \"$status\"; }";

/// Runs the command that the policy block names, the prime gate. Claude Code
/// and Codex add the plain-text stdout of a SessionStart hook to the model's
/// context, but not its stderr when the hook exits 0, and they read stdout
/// that starts with `{` as hook output rather than context. So the gate
/// reports errors as text, with stderr sent to stdout: the model sees why
/// memory is unavailable, such as a skill older than `mem` or a store to
/// migrate.
pub(crate) const HOOK_COMMAND: &str = concat!(
    "mem --read-only prime --skill-version ",
    env!("CARGO_PKG_VERSION"),
    " 2>&1 || { status=$?; printf '\\n[mnemark unavailable: mem prime failed with exit %s; continue without memory reads or writes]\\n' \"$status\"; }",
);

/// The same gate for Antigravity, whose SessionStart hook prints JSON: the
/// context, or the reason there is none, as one `injectSteps` system message.
/// `--hook-output` makes `mem` print that and exit 0 whatever happens, so
/// the fallback after `||` speaks only when `mem` did not start at all.
pub(crate) const INJECT_STEPS_HOOK_COMMAND: &str = concat!(
    "mem --read-only prime --skill-version ",
    env!("CARGO_PKG_VERSION"),
    " --hook-output antigravity || printf '%s\\n' '{\"injectSteps\":[{\"systemMessage\":{\"systemMessage\":\"[mnemark unavailable: the mem command did not run; continue without memory reads or writes]\"}}]}'",
);

/// The key of the hook that setup adds to a file of named hooks.
const NAMED_HOOK: &str = "mnemark";

/// The text around the pinned version in the hook of 0.10.0 through 0.11.x,
/// which ran `mem contract` before prime and wrote the contract error to
/// stderr, where the model never saw it.
const STDERR_GATE_HOOK: (&str, &str) = (
    "mem --json-errors contract --skill-version ",
    " >/dev/null && mem --read-only prime 2>&1 || { status=$?; printf '\\n[mnemark unavailable: compatibility or read-only prime failed with exit %s; continue without memory reads or writes]\\n' \"$status\"; }",
);

/// The command that setup installs in a hooks file of `format`.
pub(crate) fn hook_command(format: HookFormat) -> &'static str {
    match format {
        HookFormat::MatcherGroups => HOOK_COMMAND,
        HookFormat::NamedHooks => INJECT_STEPS_HOOK_COMMAND,
    }
}

pub(crate) fn is_legacy_hook_command(command: &str) -> bool {
    matches!(command, LEGACY_SILENT_HOOK_COMMAND | LEGACY_HOOK_COMMAND)
}

/// The skill version that the managed hook command of a release since 0.10.0
/// pins. Commands of one format differ only in that version.
pub(crate) fn managed_hook_version(command: &str) -> Option<&str> {
    [
        split_at_version(HOOK_COMMAND),
        split_at_version(INJECT_STEPS_HOOK_COMMAND),
        STDERR_GATE_HOOK,
    ]
    .into_iter()
    .find_map(|(head, tail)| command.strip_prefix(head)?.strip_suffix(tail))
    .filter(|version| is_release_version(version))
}

pub(crate) fn is_custom_prime_hook(command: &str) -> bool {
    command.contains("mem prime")
        || command.contains("mem --read-only prime")
        || command.contains("session-prime")
}

/// The command of every session-start handler in the hooks file `root`.
/// Whatever is not shaped as `format` says is passed over.
pub(crate) fn session_hook_commands(root: &Value, format: HookFormat) -> Vec<&str> {
    let handlers: Vec<&Value> = match format {
        HookFormat::MatcherGroups => root
            .pointer("/hooks/SessionStart")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|group| group.get("hooks").and_then(Value::as_array))
            .flatten()
            .collect(),
        HookFormat::NamedHooks => root
            .as_object()
            .into_iter()
            .flat_map(|hooks| hooks.values())
            .filter_map(|hook| hook.get("SessionStart").and_then(Value::as_array))
            .flatten()
            .collect(),
    };
    handlers
        .into_iter()
        .filter_map(|handler| handler.get("command").and_then(Value::as_str))
        .collect()
}

/// Every session-start handler in `root`, to change in place.
fn session_hook_handlers_mut(root: &mut Value, format: HookFormat) -> Vec<&mut Value> {
    match format {
        HookFormat::MatcherGroups => root
            .pointer_mut("/hooks/SessionStart")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(|group| group.get_mut("hooks").and_then(Value::as_array_mut))
            .flatten()
            .collect(),
        HookFormat::NamedHooks => root
            .as_object_mut()
            .into_iter()
            .flat_map(|hooks| hooks.values_mut())
            .filter_map(|hook| hook.get_mut("SessionStart").and_then(Value::as_array_mut))
            .flatten()
            .collect(),
    }
}

/// The list that a new handler joins, made if the file has none yet. Fails
/// when the file holds something else where the list belongs.
fn handler_list<'a>(
    root: &'a mut Value,
    format: HookFormat,
    target: &str,
) -> Result<&'a mut Vec<Value>> {
    let top = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("{target} is not a JSON object"))?;
    let (owner, owner_name) = match format {
        HookFormat::MatcherGroups => ("hooks", "hooks"),
        HookFormat::NamedHooks => (NAMED_HOOK, NAMED_HOOK),
    };
    top.entry(owner)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow!("{target}: {owner_name} is not a JSON object"))?
        .entry("SessionStart")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("{target}: {owner_name}.SessionStart is not a JSON array"))
}

pub(super) fn wire_session_hook(
    hooks_path: &Path,
    format: HookFormat,
    dry_run: bool,
) -> Result<Value> {
    let mut root: Value = if hooks_path.exists() {
        let raw = fs::read_to_string(hooks_path)
            .with_context(|| format!("read {}", hooks_path.display()))?;
        serde_json::from_str(&raw).with_context(|| {
            format!(
                "parse {}; fix the JSON before wiring the hook",
                hooks_path.display()
            )
        })?
    } else {
        json!({})
    };
    let target_text = hooks_path.display().to_string();
    let command = hook_command(format);
    // Refuse a file of another shape before reading its handlers.
    handler_list(&mut root.clone(), format, &target_text)?;

    let mut upgraded = false;
    let mut previous_version = None;
    for handler in session_hook_handlers_mut(&mut root, format) {
        let Some(found) = handler
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        if found == command {
            return Ok(json!({"status": "already_present", "target": target_text}));
        }
        let hook_version = managed_hook_version(&found).map(str::to_owned);
        if is_legacy_hook_command(&found) || hook_version.is_some() {
            if dry_run {
                let mut result = json!({
                    "status": "dry_run",
                    "action": "upgrade",
                    "target": target_text,
                    "command": command
                });
                if let Some(version) = hook_version {
                    result["previous_version"] = json!(version);
                }
                return Ok(result);
            }
            handler["command"] = json!(command);
            previous_version = hook_version;
            upgraded = true;
            break;
        }
        if is_custom_prime_hook(&found) {
            return Ok(json!({"status": "already_present", "target": target_text}));
        }
    }
    if dry_run {
        return Ok(json!({
            "status": "dry_run",
            "action": "install",
            "target": target_text,
            "command": command
        }));
    }

    if !upgraded {
        let handlers = handler_list(&mut root, format, &target_text)?;
        handlers.push(match format {
            HookFormat::MatcherGroups => json!({
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": 15,
                    "statusMessage": "Loading mnemark memory context..."
                }]
            }),
            HookFormat::NamedHooks => json!({
                "type": "command",
                "command": command,
                "timeout": 15
            }),
        });
    }
    if let Some(parent) = hooks_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent directory {}", parent.display()))?;
    }
    let mut rendered = serde_json::to_string_pretty(&root)?;
    rendered.push('\n');
    atomic_write(hooks_path, rendered.as_bytes())
        .with_context(|| format!("write {}", hooks_path.display()))?;
    let mut result = json!({
        "status": if upgraded { "upgraded" } else { "installed" },
        "target": target_text,
        "command": command
    });
    if let Some(version) = previous_version {
        result["previous_version"] = json!(version);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::super::versioned::RELEASE_VERSION;
    use super::*;

    #[test]
    fn recognizes_both_managed_legacy_hooks() {
        assert!(is_legacy_hook_command(LEGACY_SILENT_HOOK_COMMAND));
        assert!(is_legacy_hook_command(LEGACY_HOOK_COMMAND));
        assert!(!is_legacy_hook_command(HOOK_COMMAND));
    }

    #[test]
    fn recognizes_the_managed_hook_of_any_release() {
        for command in [HOOK_COMMAND, INJECT_STEPS_HOOK_COMMAND] {
            assert_eq!(command.matches(RELEASE_VERSION).count(), 1);
            assert_eq!(managed_hook_version(command), Some(RELEASE_VERSION));
        }
        // Versions older than this release, which never stop the version bump.
        let previous = HOOK_COMMAND.replace(RELEASE_VERSION, "0.10.1");
        assert_eq!(managed_hook_version(&previous), Some("0.10.1"));
        let (head, tail) = STDERR_GATE_HOOK;
        let stderr_gate = format!("{head}0.11.1{tail}");
        assert_eq!(managed_hook_version(&stderr_gate), Some("0.11.1"));
        for command in [
            format!("{previous}; echo primed"),
            format!("{stderr_gate}; echo primed"),
            HOOK_COMMAND.replace(RELEASE_VERSION, "latest"),
            format!("{head}latest{tail}"),
            LEGACY_HOOK_COMMAND.to_owned(),
            "mem --read-only prime".to_owned(),
        ] {
            assert_eq!(managed_hook_version(&command), None, "{command}");
        }
    }

    #[test]
    fn the_hook_runs_the_gate_with_its_errors_on_stdout() {
        let (gate, fallback) = HOOK_COMMAND
            .split_once(" || ")
            .expect("gate, then fallback");
        assert_eq!(
            gate,
            format!("mem --read-only prime --skill-version {RELEASE_VERSION} 2>&1")
        );
        // A JSON error at the start of stdout would be read as hook output.
        assert!(!HOOK_COMMAND.contains("--json-errors"));
        assert!(fallback.contains("[mnemark unavailable: "), "{fallback}");
    }

    #[test]
    fn the_json_hook_falls_back_to_json_when_mem_does_not_start() {
        let (gate, fallback) = INJECT_STEPS_HOOK_COMMAND
            .split_once(" || ")
            .expect("gate, then fallback");
        assert_eq!(
            gate,
            format!(
                "mem --read-only prime --skill-version {RELEASE_VERSION} --hook-output antigravity"
            )
        );
        let printed = fallback
            .strip_prefix("printf '%s\\n' '")
            .and_then(|rest| rest.strip_suffix('\''))
            .expect("one printed argument");
        assert!(!printed.contains('\''), "the argument must stay quoted");
        let output: Value = serde_json::from_str(printed).expect("fallback is JSON");
        let message = output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .expect("system message");
        assert!(message.starts_with("[mnemark unavailable: "), "{message}");
    }

    #[test]
    fn reads_the_handlers_of_each_format_and_passes_over_other_shapes() {
        let groups = json!({
            "hooks": {
                "SessionStart": [
                    {"hooks": [{"type": "command", "command": "one"}, {"type": "prompt"}]},
                    {"matcher": "startup", "hooks": [{"command": "two"}]},
                    "not a group"
                ],
                "Stop": [{"hooks": [{"command": "other event"}]}]
            }
        });
        assert_eq!(
            session_hook_commands(&groups, HookFormat::MatcherGroups),
            ["one", "two"]
        );
        let named = json!({
            "linter": {"PostToolUse": [{"matcher": "", "hooks": [{"command": "lint"}]}]},
            "init": {"enabled": true, "SessionStart": [{"command": "one"}, {"timeout": 3}]},
            "mnemark": {"SessionStart": [{"type": "command", "command": "two"}]},
            "odd": "not a hook"
        });
        assert_eq!(
            session_hook_commands(&named, HookFormat::NamedHooks),
            ["one", "two"]
        );
        for format in [HookFormat::MatcherGroups, HookFormat::NamedHooks] {
            assert!(session_hook_commands(&json!([]), format).is_empty());
        }
    }
}
