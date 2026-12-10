mod contract_floor;
mod hook;
mod platform;
mod policy;
mod skill;
mod transaction;
mod versioned;

use super::*;
use hook::wire_session_hook;
use policy::install_policy;
use skill::install_shared_skill;
use transaction::SetupTransaction;

pub(crate) use hook::{
    hook_command, is_custom_prime_hook, is_legacy_hook_command, managed_hook_version,
    session_hook_commands,
};
pub(crate) use platform::{PLATFORMS, PlatformSpec, SHARED_SKILLS_DIR, base_dir, platform_by_name};
pub(crate) use policy::{
    POLICY_MARKER_V2, POLICY_MARKER_V3, POLICY_MARKER_V4, POLICY_MARKER_V5, POLICY_MARKER_V6,
    POLICY_MARKER_V7, POLICY_MARKER_V8, has_current_policy, has_v4_policy, has_v5_policy,
    other_release_policy_version, v6_policy_version, v7_policy_version,
};
pub(crate) use skill::{skill_files_current, skill_link_points_to};
pub(crate) use versioned::{RELEASE_VERSION, accepted_range, release_accepts, version_core};

pub(crate) fn cmd_setup(command: SetupCommand) -> Result<()> {
    match command {
        SetupCommand::List => cmd_setup_list(),
        SetupCommand::ClaudeCode(args) => cmd_setup_platform("claude-code", args),
        SetupCommand::Codex(args) => cmd_setup_platform("codex", args),
        SetupCommand::Pi(args) => cmd_setup_platform("pi", args),
        SetupCommand::Antigravity(args) => cmd_setup_platform("antigravity", args),
        SetupCommand::Opencode(args) => cmd_setup_platform("opencode", args),
    }
}

fn cmd_setup_list() -> Result<()> {
    let base = base_dir(None);
    let shared_skill = base.join(SHARED_SKILLS_DIR).join("mnemark");
    let rows = PLATFORMS
        .iter()
        .map(|platform| {
            json!({
                "name": platform.name,
                "instructions": base.join(platform.instructions).display().to_string(),
                "shared_skill": shared_skill.display().to_string(),
                "skills_dir": platform
                    .skills_dir
                    .map(|dir| base.join(dir).join("mnemark").display().to_string()),
                "skill_mode": match platform.skills_dir {
                    Some(SHARED_SKILLS_DIR) => "shared",
                    Some(_) => "symlink",
                    None => "unsupported"
                },
                "session_hook": platform
                    .session_hook
                    .as_ref()
                    .map(|hook| base.join(hook.file).display().to_string()),
                "session_start": if platform.session_hook.is_some() {
                    "hook"
                } else {
                    "policy_prose (read-only prime with --skill-version)"
                },
                "actor_env": platform.session_env
            })
        })
        .collect::<Vec<_>>();
    print_json_pretty(&rows)
}

fn cmd_setup_platform(name: &str, args: SetupPlatformArgs) -> Result<()> {
    let platform = platform_by_name(name).ok_or_else(|| anyhow!("unknown platform: {name}"))?;
    let base = base_dir(args.base_dir.as_deref());
    let instructions = args
        .instructions
        .unwrap_or_else(|| base.join(platform.instructions));
    let platform_skill_root = args
        .skills_dir
        .or_else(|| platform.skills_dir.map(|dir| base.join(dir)))
        .map(|parent| parent.join("mnemark"));
    let shared_skill_root = args
        .shared_skills_dir
        .unwrap_or_else(|| base.join(SHARED_SKILLS_DIR))
        .join("mnemark");
    let session_hook = platform.session_hook.as_ref().filter(|_| !args.no_hook);
    let hook_path = session_hook.map(|hook| base.join(hook.file));

    let transaction = if args.dry_run {
        None
    } else {
        let mut paths = vec![instructions.clone()];
        if !args.no_skill {
            paths.push(shared_skill_root.clone());
            if let Some(root) = &platform_skill_root {
                paths.push(root.clone());
            }
        }
        if let Some(path) = &hook_path {
            paths.push(path.clone());
        }
        Some(SetupTransaction::begin(paths)?)
    };

    let configured = (|| -> Result<(Value, Value, Value)> {
        let policy = install_policy(&instructions, args.dry_run)?;
        let skill = if args.no_skill {
            json!({"status": "skipped"})
        } else {
            install_shared_skill(
                &shared_skill_root,
                platform_skill_root.as_deref(),
                args.dry_run,
            )?
        };
        let hook = if args.no_hook {
            json!({"status": "skipped"})
        } else if let (Some(spec), Some(path)) = (session_hook, &hook_path) {
            let mut wired = wire_session_hook(path, spec.format, args.dry_run)?;
            if let Some(next_step) = spec.next_step
                && wired["status"] != "already_present"
            {
                wired["next_step"] = json!(next_step);
            }
            wired
        } else {
            json!({
                "status": "policy_prose",
                "detail": "no session-start hook mechanism; the policy block has the agent run the read-only prime gate before its first reply"
            })
        };
        Ok((policy, skill, hook))
    })();

    let (policy, skill, hook) = match configured {
        Ok(result) => result,
        Err(error) => {
            if let Some(transaction) = transaction
                && let Err(rollback) = transaction.rollback()
            {
                return Err(anyhow!(
                    "{error:#}; setup rollback also failed: {rollback:#}"
                ));
            }
            return Err(error);
        }
    };

    print_json_pretty(&json!({
        "status": if args.dry_run { "dry_run" } else { "configured" },
        "platform": platform.name,
        "policy": policy,
        "skill": skill,
        "session_hook": hook
    }))
}
