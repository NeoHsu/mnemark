use std::path::{Path, PathBuf};

use mem_core::config::expand_home;

pub(crate) const SHARED_SKILLS_DIR: &str = ".agents/skills";

/// How a platform lists its session-start hooks, and what a hook prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HookFormat {
    /// `hooks.SessionStart` holds groups, each with a `hooks` list of
    /// handlers, and the text a handler prints joins the model's context:
    /// the `settings.json` of Claude Code and the `hooks.json` of Codex.
    MatcherGroups,
    /// Each top-level key names a hook whose `SessionStart` lists handlers,
    /// and a handler prints JSON `injectSteps`: the `hooks.json` of
    /// Antigravity.
    NamedHooks,
}

/// Where a platform keeps its session-start hooks.
pub(crate) struct SessionHook {
    /// The file, relative to the user's home directory.
    pub(crate) file: &'static str,
    pub(crate) format: HookFormat,
    /// What is left for the user to do in the agent before the hook runs.
    pub(crate) next_step: Option<&'static str>,
}

/// One supported coding-agent platform. Paths are relative to the user's
/// home directory (overridable per call). `skills_dir` is the directory the
/// platform reads user skills from: [`SHARED_SKILLS_DIR`] where it reads the
/// shared one itself, as Pi and OpenCode do, and otherwise its own, which
/// setup links to the shared copy. `None` would mean a platform with no
/// skill directory, which relies on the policy block alone.
///
/// Antigravity's App, CLI, and IDE read user skills from
/// `~/.gemini/config/skills` and not from `~/.agents/skills`, and read
/// `~/.gemini/GEMINI.md`. The Gemini CLI that came before it reads the same
/// instruction file and `~/.agents/skills`, where the shared copy is, so one
/// wiring serves both.
/// `session_hook: None` means there is no session-start hook mechanism
/// and the policy block's contract-first, read-only prime instruction is the fallback.
pub(crate) struct PlatformSpec {
    pub(crate) name: &'static str,
    pub(crate) instructions: &'static str,
    pub(crate) skills_dir: Option<&'static str>,
    pub(crate) session_hook: Option<SessionHook>,
    /// An environment variable that the agent sets for the commands it
    /// runs, by which a write is known to be its own. `None` where no such
    /// variable is known; `MNEMARK_ACTOR` names the agent there.
    pub(crate) session_env: Option<&'static str>,
}

pub(crate) const PLATFORMS: &[PlatformSpec] = &[
    PlatformSpec {
        name: "claude-code",
        instructions: ".claude/CLAUDE.md",
        skills_dir: Some(".claude/skills"),
        session_hook: Some(SessionHook {
            file: ".claude/settings.json",
            format: HookFormat::MatcherGroups,
            next_step: None,
        }),
        session_env: Some("CLAUDECODE"),
    },
    PlatformSpec {
        name: "codex",
        instructions: ".codex/AGENTS.md",
        skills_dir: Some(".codex/skills"),
        session_hook: Some(SessionHook {
            file: ".codex/hooks.json",
            format: HookFormat::MatcherGroups,
            next_step: Some(
                "in Codex, run /hooks and trust the mnemark SessionStart hook: Codex skips a \
                 hook until it is trusted, and again after its command changes",
            ),
        }),
        session_env: Some("CODEX_THREAD_ID"),
    },
    PlatformSpec {
        name: "pi",
        instructions: ".pi/agent/AGENTS.md",
        skills_dir: Some(SHARED_SKILLS_DIR),
        session_hook: None,
        session_env: Some("PI_CODING_AGENT"),
    },
    PlatformSpec {
        name: "antigravity",
        instructions: ".gemini/GEMINI.md",
        skills_dir: Some(".gemini/config/skills"),
        session_hook: Some(SessionHook {
            file: ".gemini/config/hooks.json",
            format: HookFormat::NamedHooks,
            next_step: None,
        }),
        session_env: None,
    },
    PlatformSpec {
        name: "opencode",
        instructions: ".config/opencode/AGENTS.md",
        skills_dir: Some(SHARED_SKILLS_DIR),
        session_hook: None,
        session_env: None,
    },
];

/// The platform called `name`. `gemini-cli`, the name of the Antigravity
/// platform before 0.13, still finds it.
pub(crate) fn platform_by_name(name: &str) -> Option<&'static PlatformSpec> {
    let name = match name {
        "gemini-cli" => "antigravity",
        name => name,
    };
    PLATFORMS.iter().find(|platform| platform.name == name)
}

pub(crate) fn base_dir(explicit: Option<&Path>) -> PathBuf {
    explicit
        .map(Path::to_path_buf)
        .unwrap_or_else(|| expand_home("~"))
}
