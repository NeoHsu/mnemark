use super::super::*;
use super::versioned::{is_release_version, split_at_version};

pub(crate) const LEGACY_SILENT_HOOK_COMMAND: &str = "mem prime 2>/dev/null || true";
pub(crate) const LEGACY_HOOK_COMMAND: &str = "mem prime 2>&1 || { status=$?; printf '\\n[mnemark unavailable: mem prime failed with exit %s; continue without memory reads or writes]\\n' \"$status\"; }";

/// Runs the command that the policy block names, the prime gate. Claude Code
/// adds the plain-text stdout of a SessionStart hook to the model's context,
/// but never its stderr when the hook exits 0, and it reads stdout that
/// starts with `{` as hook output rather than context. So the gate reports
/// errors as text, with stderr sent to stdout: the model sees why memory is
/// unavailable, such as a skill older than `mem` or a store to migrate.
pub(crate) const HOOK_COMMAND: &str = concat!(
    "mem --read-only prime --skill-version ",
    env!("CARGO_PKG_VERSION"),
    " 2>&1 || { status=$?; printf '\\n[mnemark unavailable: mem prime failed with exit %s; continue without memory reads or writes]\\n' \"$status\"; }",
);

/// The text around the pinned version in the hook of 0.10.0 through 0.11.x,
/// which ran `mem contract` before prime and wrote the contract error to
/// stderr, where the model never saw it.
const STDERR_GATE_HOOK: (&str, &str) = (
    "mem --json-errors contract --skill-version ",
    " >/dev/null && mem --read-only prime 2>&1 || { status=$?; printf '\\n[mnemark unavailable: compatibility or read-only prime failed with exit %s; continue without memory reads or writes]\\n' \"$status\"; }",
);

pub(crate) fn is_legacy_hook_command(command: &str) -> bool {
    matches!(command, LEGACY_SILENT_HOOK_COMMAND | LEGACY_HOOK_COMMAND)
}

/// The skill version that the managed hook command of a release since 0.10.0
/// pins. Commands of one format differ only in that version.
pub(crate) fn managed_hook_version(command: &str) -> Option<&str> {
    [split_at_version(HOOK_COMMAND), STDERR_GATE_HOOK]
        .into_iter()
        .find_map(|(head, tail)| command.strip_prefix(head)?.strip_suffix(tail))
        .filter(|version| is_release_version(version))
}

pub(crate) fn is_custom_prime_hook(command: &str) -> bool {
    command.contains("mem prime")
        || command.contains("mem --read-only prime")
        || command.contains("session-prime")
}

pub(super) fn wire_claude_hook(settings_path: &Path, dry_run: bool) -> Result<Value> {
    let mut root: Value = if settings_path.exists() {
        let raw = fs::read_to_string(settings_path)
            .with_context(|| format!("read {}", settings_path.display()))?;
        serde_json::from_str(&raw).with_context(|| {
            format!(
                "parse {}; fix the JSON before wiring the hook",
                settings_path.display()
            )
        })?
    } else {
        json!({})
    };
    let target_text = settings_path.display().to_string();

    let entries = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("{target_text} is not a JSON object"))?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow!("{target_text}: hooks is not a JSON object"))?
        .entry("SessionStart")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("{target_text}: hooks.SessionStart is not a JSON array"))?;

    let mut upgraded = false;
    let mut previous_version = None;
    for entry in entries.iter_mut() {
        let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        for hook in hooks {
            let Some(command) = hook
                .get("command")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            if command == HOOK_COMMAND {
                return Ok(json!({"status": "already_present", "target": target_text}));
            }
            let hook_version = managed_hook_version(&command).map(str::to_owned);
            if is_legacy_hook_command(&command) || hook_version.is_some() {
                if dry_run {
                    let mut result = json!({
                        "status": "dry_run",
                        "action": "upgrade",
                        "target": target_text,
                        "command": HOOK_COMMAND
                    });
                    if let Some(version) = hook_version {
                        result["previous_version"] = json!(version);
                    }
                    return Ok(result);
                }
                hook["command"] = json!(HOOK_COMMAND);
                previous_version = hook_version;
                upgraded = true;
                break;
            }
            if is_custom_prime_hook(&command) {
                return Ok(json!({"status": "already_present", "target": target_text}));
            }
        }
        if upgraded {
            break;
        }
    }
    if dry_run {
        return Ok(json!({
            "status": "dry_run",
            "action": "install",
            "target": target_text,
            "command": HOOK_COMMAND
        }));
    }

    if !upgraded {
        entries.push(json!({
            "hooks": [{
                "type": "command",
                "command": HOOK_COMMAND,
                "timeout": 15,
                "statusMessage": "Loading mnemark memory context..."
            }]
        }));
    }
    if let Some(parent) = settings_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent directory {}", parent.display()))?;
    }
    let mut rendered = serde_json::to_string_pretty(&root)?;
    rendered.push('\n');
    atomic_write(settings_path, rendered.as_bytes())
        .with_context(|| format!("write {}", settings_path.display()))?;
    let mut result = json!({
        "status": if upgraded { "upgraded" } else { "installed" },
        "target": target_text,
        "command": HOOK_COMMAND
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
        assert_eq!(HOOK_COMMAND.matches(RELEASE_VERSION).count(), 1);
        assert_eq!(managed_hook_version(HOOK_COMMAND), Some(RELEASE_VERSION));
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
}
