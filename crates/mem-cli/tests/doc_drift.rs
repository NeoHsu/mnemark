use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::{CommandFactory, Parser, error::ErrorKind};

#[allow(dead_code)]
#[path = "../src/args/mod.rs"]
mod cli_args;
mod support;

use support::{TestRuntimeStore, contract_floor_release, floor_released, mem_bin};

const CLI_GUIDE: &str = include_str!("../../../skills/mnemark/references/cli-guide.md");

fn parse_help_subcommands(help: &str) -> BTreeSet<String> {
    let mut commands = BTreeSet::new();
    let mut in_commands = false;
    for line in help.lines() {
        if line.starts_with("Commands:") {
            in_commands = true;
            continue;
        }
        if in_commands {
            if line.starts_with("Options:") || line.trim().is_empty() {
                break;
            }
            if let Some(name) = line.split_whitespace().next() {
                commands.insert(name.to_string());
            }
        }
    }
    commands
}

fn help_for(args: &[String]) -> String {
    let help_home = std::env::temp_dir().join("mnemark-doc-drift-help");
    let output = Command::new(mem_bin())
        .arg("--home")
        .arg(help_home)
        .args(args)
        .arg("--help")
        .output()
        .unwrap_or_else(|err| panic!("run mem {} --help: {err}", args.join(" ")));
    assert!(
        output.status.success(),
        "mem {} --help failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap_or_else(|error| panic!("decode mem help as UTF-8: {error}"))
}

fn clap_subcommands() -> BTreeSet<String> {
    let commands = parse_help_subcommands(&help_for(&[]));
    assert!(
        commands.len() > 10,
        "failed to parse subcommands from mem --help"
    );
    commands
}

fn clap_command_paths() -> BTreeSet<Vec<String>> {
    let mut paths = BTreeSet::new();
    for command in clap_subcommands() {
        if command == "help" {
            continue;
        }
        let args = vec![command.clone()];
        let children = parse_help_subcommands(&help_for(&args));
        if children.is_empty() {
            paths.insert(vec![command]);
        } else {
            for child in children {
                if child != "help" {
                    paths.insert(vec![command.clone(), child]);
                }
            }
        }
    }
    paths
}

fn render_surface(command: &clap::Command, path: &str, output: &mut String) {
    let mut positionals = Vec::new();
    let mut options = Vec::new();
    for argument in command.get_arguments() {
        let id = argument.get_id().as_str();
        if argument.is_hide_set()
            || id == "help"
            || (id == "version" && path == "mem")
            || (path != "mem" && argument.is_global_set())
        {
            continue;
        }

        let value_name = argument
            .get_value_names()
            .and_then(|names| names.first())
            .map(ToString::to_string)
            .unwrap_or_else(|| id.to_uppercase());
        let repeated = argument
            .get_num_args()
            .is_some_and(|range| range.max_values() > 1);
        if argument.is_positional() {
            let mut rendered = format!("<{value_name}>");
            if repeated {
                rendered.push_str("...");
            }
            if !argument.is_required_set() {
                rendered = format!("[{rendered}]");
            }
            positionals.push(rendered);
            continue;
        }

        let mut names = Vec::new();
        if let Some(long) = argument.get_long() {
            names.push(format!("--{long}"));
        }
        if let Some(short) = argument.get_short() {
            names.push(format!("-{short}"));
        }
        if names.is_empty() {
            continue;
        }
        let mut rendered = names.join("/");
        if argument.get_action().takes_values() {
            rendered.push(' ');
            rendered.push('<');
            rendered.push_str(&value_name);
            rendered.push('>');
            if repeated {
                rendered.push_str("...");
            }
        }
        let defaults = argument
            .get_default_values()
            .iter()
            .map(|value| value.to_string_lossy())
            .collect::<Vec<_>>();
        if !defaults.is_empty() {
            rendered.push_str(&format!("{{default={}}}", defaults.join(",")));
        }
        let mut conflicts = command
            .get_arg_conflicts_with(argument)
            .into_iter()
            .filter(|conflict| !conflict.is_hide_set())
            .map(|conflict| conflict.get_id().to_string())
            .collect::<Vec<_>>();
        conflicts.sort();
        conflicts.dedup();
        if !conflicts.is_empty() {
            rendered.push_str(&format!("{{conflicts={}}}", conflicts.join(",")));
        }
        if !argument.is_required_set() {
            rendered = format!("[{rendered}]");
        }
        options.push(rendered);
    }
    options.sort();

    output.push_str(path);
    for positional in positionals {
        output.push(' ');
        output.push_str(&positional);
    }
    for option in options {
        output.push(' ');
        output.push_str(&option);
    }
    let aliases = command.get_all_aliases().collect::<Vec<_>>();
    if !aliases.is_empty() {
        output.push_str(&format!(" {{aliases={}}}", aliases.join(",")));
    }
    output.push('\n');

    for subcommand in command
        .get_subcommands()
        .filter(|subcommand| subcommand.get_name() != "help" && !subcommand.is_hide_set())
    {
        render_surface(
            subcommand,
            &format!("{path} {}", subcommand.get_name()),
            output,
        );
    }
}

fn guide_code_block_commands() -> BTreeSet<String> {
    code_block_mem_lines(CLI_GUIDE)
        .into_iter()
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_string))
        .filter(|command| !command.starts_with('-'))
        .collect()
}

fn code_block_mem_lines(markdown: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("mem ") {
            lines.push(trimmed.to_string());
        }
    }
    lines
}

fn example_command_path(line: &str, valid_paths: &BTreeSet<Vec<String>>) -> Option<Vec<String>> {
    let mut tokens = line
        .strip_prefix("mem ")?
        .split_whitespace()
        .take_while(|token| !token.starts_with('#'))
        .map(str::to_string);
    let first = tokens.next()?;
    if first.starts_with('-') {
        return None;
    }
    let has_nested = valid_paths
        .iter()
        .any(|path| path.len() > 1 && path.first() == Some(&first));
    if has_nested {
        let Some(second) = tokens.next() else {
            return Some(vec![first]);
        };
        Some(vec![first, second])
    } else {
        Some(vec![first])
    }
}

fn mem_command_paths_from_markdown(
    markdown: &str,
    valid_paths: &BTreeSet<Vec<String>>,
) -> BTreeSet<Vec<String>> {
    code_block_mem_lines(markdown)
        .into_iter()
        .filter_map(|line| example_command_path(&line, valid_paths))
        .collect()
}

fn skill_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills/mnemark")
}

fn skill_markdown_files() -> Vec<PathBuf> {
    fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
        {
            let entry = entry.unwrap_or_else(|error| panic!("read directory entry: {error}"));
            let path = entry.path();
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                files.push(path);
            }
        }
    }

    let mut files = Vec::new();
    collect(&skill_root(), &mut files);
    files.sort();
    files
}

/// Every clap subcommand must appear in the skill CLI guide, and every
/// `mem <subcommand>` example in the guide must be a real subcommand. This
/// keeps the guide and the binary from drifting apart.
#[test]
fn cli_guide_matches_clap_subcommands() {
    let clap = clap_subcommands();
    let guide = guide_code_block_commands();

    let undocumented: Vec<&String> = clap
        .iter()
        .filter(|command| *command != "help")
        .filter(|command| !guide.contains(*command))
        .collect();
    assert!(
        undocumented.is_empty(),
        "subcommands missing from skills/mnemark/references/cli-guide.md: {undocumented:?}"
    );

    let unknown: Vec<&String> = guide
        .iter()
        .filter(|command| !clap.contains(*command))
        .collect();
    assert!(
        unknown.is_empty(),
        "cli-guide.md documents commands clap does not provide: {unknown:?}"
    );
}

/// Nested clap commands such as `mem workflow show` and `mem artifact add`
/// must also be represented in the CLI guide. Otherwise references can drift
/// even when every top-level subcommand is mentioned.
#[test]
fn cli_guide_matches_nested_clap_commands() {
    let clap = clap_command_paths();
    let guide = mem_command_paths_from_markdown(CLI_GUIDE, &clap);

    let undocumented: Vec<String> = clap
        .iter()
        .filter(|path| !guide.contains(*path))
        .map(|path| format!("mem {}", path.join(" ")))
        .collect();
    assert!(
        undocumented.is_empty(),
        "nested commands missing from skills/mnemark/references/cli-guide.md: {undocumented:?}"
    );
}

/// All fenced `mem ...` examples across the mnemark skill must name a real
/// clap command path. The test validates command shape through `--help` only;
/// it never executes the documented commands.
#[test]
fn skill_mem_examples_use_real_clap_commands() {
    let valid_paths = clap_command_paths();
    let mut unknown = Vec::new();

    for file in skill_markdown_files() {
        let markdown = fs::read_to_string(&file)
            .unwrap_or_else(|err| panic!("read {}: {err}", file.display()));
        for line in code_block_mem_lines(&markdown) {
            let Some(path) = example_command_path(&line, &valid_paths) else {
                continue;
            };
            if !valid_paths.contains(&path) {
                let display = file
                    .strip_prefix(skill_root())
                    .unwrap_or(&file)
                    .display()
                    .to_string();
                unknown.push(format!(
                    "{display}: `{line}` parsed as `mem {}`",
                    path.join(" ")
                ));
            }
        }
    }

    assert!(
        unknown.is_empty(),
        "skill markdown documents commands clap does not provide: {unknown:?}"
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExampleKind {
    ShellFence,
    Inline,
}

struct DocExample {
    line: usize,
    command: String,
    kind: ExampleKind,
}

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[test]
fn cli_surface_snapshot_matches_clap() {
    let mut command = cli_args::Cli::command();
    command.build();
    let mut actual = String::from(
        "# Generated by `UPDATE_CLI_SURFACE=1 cargo test -p mnemark --test doc_drift cli_surface_snapshot_matches_clap`.\n\
         # One line per command. Hidden compatibility flags are intentionally omitted.\n",
    );
    render_surface(&command, "mem", &mut actual);

    let path = repository_root().join("docs/cli-surface.txt");
    if std::env::var_os("UPDATE_CLI_SURFACE").is_some() {
        fs::write(&path, &actual).expect("write CLI surface snapshot");
        return;
    }
    let expected = normalize_line_endings(&fs::read_to_string(&path).unwrap_or_default());
    assert_eq!(
        expected, actual,
        "CLI surface changed. Run UPDATE_CLI_SURFACE=1 cargo test -p mnemark --test doc_drift cli_surface_snapshot_matches_clap, then update docs and skills."
    );
}

#[test]
fn cli_surface_snapshot_normalizes_windows_line_endings() {
    assert_eq!(normalize_line_endings("one\r\ntwo\r\n"), "one\ntwo\n");
}

#[test]
fn versioned_docs_match_package_version() {
    let root = repository_root();
    let expected = format!("source version `{}`", env!("CARGO_PKG_VERSION"));
    for relative in [
        "README.md",
        "docs/getting-started.md",
        "docs/performance.md",
        "skills/mnemark/references/cli-guide.md",
    ] {
        let path = root.join(relative);
        let markdown = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        assert!(
            markdown.contains(&expected),
            "{relative} must identify the current {expected}"
        );
    }
}

#[test]
fn agent_reference_tracks_split_module_paths() {
    let root = repository_root();
    let path = root.join("docs/agent-reference.md");
    let reference = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));

    for relative in [
        "crates/mem-cli/src/args/mod.rs",
        "crates/mem-cli/src/commands/memory/",
        "crates/mem-cli/src/commands/merge/",
        "crates/mem-cli/src/commands/bundle/",
        "crates/mem-cli/src/commands/workflow/mod.rs",
        "crates/mem-cli/src/commands/setup/mod.rs",
        "crates/mem-cli/src/commands/doctor/mod.rs",
        "crates/mem-cli/src/commands/admin/mod.rs",
        "crates/mem-core/src/graph/query/mod.rs",
        "crates/mem-core/src/graph/materialize/mod.rs",
        "crates/mem-core/src/artifact/mod.rs",
    ] {
        assert!(
            root.join(relative).exists(),
            "expected split module path to exist: {relative}"
        );
        assert!(
            reference.contains(relative),
            "agent reference must route readers to split module path: {relative}"
        );
    }

    for removed in [
        "crates/mem-cli/src/args.rs",
        "crates/mem-cli/src/commands/memory.rs",
        "crates/mem-cli/src/commands/merge.rs",
        "crates/mem-cli/src/commands/bundle.rs",
        "crates/mem-cli/src/commands/workflow.rs",
        "crates/mem-cli/src/commands/setup.rs",
        "crates/mem-cli/src/commands/doctor.rs",
        "crates/mem-cli/src/commands/admin.rs",
        "crates/mem-core/src/graph/query.rs",
        "crates/mem-core/src/graph/materialize.rs",
        "crates/mem-core/src/artifact.rs",
    ] {
        assert!(
            !reference.contains(removed),
            "agent reference must not point to removed module: {removed}"
        );
    }
}

#[test]
fn agent_entrypoints_describe_runtime_only_store_discovery() {
    let root = repository_root();
    for relative in ["AGENTS.md", "CLAUDE.md"] {
        let path = root.join(relative);
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        assert!(
            content.contains("docs/agent-reference.md"),
            "{relative} must route repository work through the canonical agent reference"
        );
    }

    let canonical = fs::read_to_string(root.join("docs/agent-reference.md"))
        .expect("read canonical agent reference");
    assert!(
        canonical.contains("Runtime-only discovery never selects this checkout"),
        "the canonical agent reference must describe runtime-only store discovery"
    );
}

#[test]
fn mnemark_skill_keeps_safety_and_routing_boundaries() {
    let root = repository_root();
    let skill_path = root.join("skills/mnemark/SKILL.md");
    let guide_path = root.join("skills/mnemark/references/cli-guide.md");
    let skill = fs::read_to_string(&skill_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", skill_path.display()));
    let guide = fs::read_to_string(&guide_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", guide_path.display()));
    let combined = format!("{skill}\n{guide}");
    let normalized = combined.split_whitespace().collect::<Vec<_>>().join(" ");

    for required in [
        "store_source",
        "remember this",
        "記住",
        "查一下之前記住的",
        "刪除這段記憶",
        "匯入記憶庫",
        "備份記憶庫",
        "查看記憶之間的關聯",
        "把這個流程存成 runbook",
        "mem --read-only prime",
        "mem operation inspect",
        "allowed_in_read_only",
        "mem sync --dry-run",
        "fetch/merge",
        "generic Git sync",
        "ordinary data import/export",
        "CI workflows",
        "sprint retrospectives",
        "codebase architecture",
        "auditing/developing a skill",
        "Stores and bundles are plaintext",
        "do not authenticate the bundle publisher",
        "capture one only on a yes",
        "refuses to replace an existing file or entry without `--force`",
        "never install an older skill",
        "run a fix only after the user approves it",
    ] {
        assert!(
            normalized.contains(required),
            "mnemark skill docs must retain safety/routing contract: {required}"
        );
    }

    let session_gate = skill.find("## Session Gate").expect("session gate");
    let safety_gates = skill.find("## Safety Gates").expect("safety gates");
    let save_workflow = skill
        .find("## Save Durable Knowledge")
        .expect("save workflow");
    assert!(
        session_gate < safety_gates && safety_gates < save_workflow,
        "the session and safety gates must precede memory actions"
    );
    assert!(
        guide.lines().count() <= 400,
        "CLI guide must stay progressively disclosed; found {} lines",
        guide.lines().count()
    );
    assert!(
        !skill.contains("The default creates only a local checkpoint"),
        "sync docs must not hide fetch/merge side effects"
    );
}

#[test]
fn mnemark_skill_description_fits_the_skill_format_limit() {
    let path = repository_root().join("skills/mnemark/SKILL.md");
    let skill = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let description = skill
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .expect("skill description");
    // The Agent Skills format caps a description at 1024 characters. Counting
    // UTF-8 bytes keeps the CJK trigger phrases within that cap for a loader
    // that measures bytes.
    assert!(
        description.len() <= 1024,
        "the skill description is {} bytes; keep it within 1024",
        description.len()
    );
}

fn repository_markdown_files() -> Vec<PathBuf> {
    fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
        {
            let entry = entry.unwrap_or_else(|error| panic!("read directory entry: {error}"));
            let path = entry.path();
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                files.push(path);
            }
        }
    }

    let root = repository_root();
    let mut files = fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("read repository root: {error}"))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file() && path.extension().is_some_and(|extension| extension == "md")
        })
        .collect::<Vec<_>>();
    for directory in [root.join("docs"), root.join("skills")] {
        collect(&directory, &mut files);
    }
    files.sort();
    files
}

fn markdown_mem_examples(markdown: &str) -> Vec<DocExample> {
    let mut examples = Vec::new();
    let mut in_fence = false;
    let mut shell_fence = false;
    let mut pending = String::new();
    let mut pending_line = 0;

    for (index, line) in markdown.lines().enumerate() {
        let line_number = index + 1;
        let trimmed = line.trim_start();
        if let Some(info) = trimmed.strip_prefix("```") {
            if in_fence {
                if shell_fence && !pending.is_empty() {
                    push_shell_example(&mut examples, pending_line, &pending);
                    pending.clear();
                }
                in_fence = false;
                shell_fence = false;
            } else {
                in_fence = true;
                shell_fence = matches!(
                    info.trim().to_ascii_lowercase().as_str(),
                    "bash" | "sh" | "shell" | "zsh" | "console"
                );
            }
            continue;
        }

        if in_fence {
            if !shell_fence {
                continue;
            }
            let command_line = trimmed.strip_prefix("$ ").unwrap_or(trimmed).trim_end();
            if pending.is_empty() {
                pending_line = line_number;
            }
            if let Some(prefix) = command_line.strip_suffix('\\') {
                pending.push_str(prefix.trim_end());
                pending.push(' ');
                continue;
            }
            pending.push_str(command_line);
            push_shell_example(&mut examples, pending_line, &pending);
            pending.clear();
            continue;
        }

        for (span_index, span) in line.split('`').enumerate() {
            if span_index % 2 == 1 && (span.trim() == "mem" || span.trim().starts_with("mem ")) {
                examples.push(DocExample {
                    line: line_number,
                    command: span.trim().to_string(),
                    kind: ExampleKind::Inline,
                });
            }
        }
    }
    examples
}

fn push_shell_example(examples: &mut Vec<DocExample>, line: usize, command: &str) {
    let command = command.trim();
    if command.starts_with("mem ") || command == "mem" {
        examples.push(DocExample {
            line,
            command: command.to_string(),
            kind: ExampleKind::ShellFence,
        });
    }
}

fn placeholder_value(previous: Option<&str>, command: &[String], index: usize) -> &'static str {
    match previous {
        Some("--scope" | "--new-scope" | "--set-scope") => "global",
        Some("--source") => "agent",
        Some("--type") => "reference",
        Some("--confidence") => "medium",
        Some("--expires-at" | "--changed-since") => "2026-01-01T00:00:00Z",
        Some("--tags" | "--set-tags" | "--add-tags" | "--remove-tags") => "[]",
        Some("--memory-ids") => "[]",
        Some("--result") => "success",
        Some("--format") => "json",
        Some("--expected-version" | "--limit" | "--depth" | "--max-depth" | "--days") => "1",
        Some("--budget") => "4000",
        _ if index == 1
            && command
                .get(index)
                .is_some_and(|token| token == "<subcommand>") =>
        {
            "help"
        }
        _ if index == 2 && command.get(1).is_some_and(|token| token == "setup") => "pi",
        _ => "dummy",
    }
}

fn replace_placeholders(token: &str, replacement: &str) -> String {
    let mut output = String::new();
    let mut rest = token;
    while let Some(start) = rest.find('<') {
        output.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('>') else {
            output.push_str(&rest[start..]);
            return output;
        };
        output.push_str(replacement);
        rest = &after_start[end + 1..];
    }
    output.push_str(rest);
    if output == "..." || output == "…" {
        replacement.to_string()
    } else {
        output
    }
}

fn token_alternatives(token: &str) -> Vec<String> {
    let separator = if token.contains('|') {
        '|'
    } else if token.contains('/')
        && token
            .chars()
            .all(|character| character.is_ascii_lowercase() || matches!(character, '-' | '/'))
    {
        '/'
    } else {
        return vec![token.to_string()];
    };
    if token.contains(['[', '{', '"', '\'', '=']) || token.split(separator).any(str::is_empty) {
        return vec![token.to_string()];
    }
    let alternatives = token
        .split(separator)
        .map(str::to_string)
        .collect::<Vec<_>>();
    if alternatives.len() > 8 {
        vec![token.to_string()]
    } else {
        alternatives
    }
}

fn normalized_invocations(command: &str) -> Result<Vec<Vec<String>>, String> {
    let mut tokens = shell_words::split(command).map_err(|error| error.to_string())?;
    if tokens.first().is_some_and(|token| token == "$") {
        tokens.remove(0);
    }
    let stop = tokens
        .iter()
        .position(|token| matches!(token.as_str(), "#" | ";" | "&&" | "||" | "|" | ">" | ">>"))
        .unwrap_or(tokens.len());
    tokens.truncate(stop);
    if tokens.first().is_none_or(|token| token != "mem") {
        return Err("example does not start with mem".to_string());
    }

    let original = tokens.clone();
    for (index, token) in tokens.iter_mut().enumerate() {
        let previous = index
            .checked_sub(1)
            .and_then(|previous| original.get(previous));
        let replacement = placeholder_value(previous.map(String::as_str), &original, index);
        *token = replace_placeholders(token, replacement);
    }

    let mut invocations = vec![Vec::new()];
    for token in tokens {
        let alternatives = token_alternatives(&token);
        let mut expanded = Vec::new();
        for invocation in &invocations {
            for alternative in &alternatives {
                let mut next = invocation.clone();
                next.push(alternative.clone());
                expanded.push(next);
            }
        }
        if expanded.len() > 64 {
            return Err("example expands to more than 64 command variants".to_string());
        }
        invocations = expanded;
    }

    Ok(invocations)
}

/// Every fenced shell command and inline `mem ...` span in repository-facing
/// Markdown is parsed by the real Clap definition. Inline command-name
/// references may omit required operands, but unknown commands, flags, and
/// invalid values always fail.
#[test]
fn repository_mem_examples_parse_with_real_clap() {
    let root = repository_root();
    let mut invalid = Vec::new();
    for file in repository_markdown_files() {
        let markdown = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        let label = file.strip_prefix(&root).unwrap_or(&file).display();
        invalid.extend(clap_rejections(&label.to_string(), &markdown));
    }
    assert!(
        invalid.is_empty(),
        "Markdown mem examples rejected by Clap:\n{}",
        invalid.join("\n")
    );
}

/// The `mem` examples in `markdown` that the real Clap definition rejects,
/// each named by `label` and its line.
fn clap_rejections(label: &str, markdown: &str) -> Vec<String> {
    let mut invalid = Vec::new();
    for example in markdown_mem_examples(markdown) {
        let invocations = match normalized_invocations(&example.command) {
            Ok(invocations) => invocations,
            Err(error) => {
                invalid.push(format!(
                    "{}:{} `{}`: {error}",
                    label, example.line, example.command
                ));
                continue;
            }
        };
        for invocation in invocations {
            if let Err(error) = cli_args::Cli::try_parse_from(&invocation) {
                let partial_inline = example.kind == ExampleKind::Inline
                    && matches!(
                        error.kind(),
                        ErrorKind::MissingRequiredArgument
                            | ErrorKind::MissingSubcommand
                            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                    );
                if partial_inline
                    || matches!(
                        error.kind(),
                        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
                    )
                {
                    continue;
                }

                if example.kind == ExampleKind::Inline
                    && let Some(option) = invocation
                        .last()
                        .filter(|token| token.starts_with("--"))
                        .cloned()
                {
                    let mut completed = invocation.clone();
                    completed
                        .push(placeholder_value(Some(&option), &completed, completed.len()).into());
                    match cli_args::Cli::try_parse_from(&completed) {
                        Ok(_) => continue,
                        Err(completed_error)
                            if matches!(
                                completed_error.kind(),
                                ErrorKind::MissingRequiredArgument
                                    | ErrorKind::MissingSubcommand
                                    | ErrorKind::DisplayHelp
                                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                                    | ErrorKind::DisplayVersion
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => {}
                    }
                }

                invalid.push(format!(
                    "{}:{} `{}` as `{}`: {}",
                    label,
                    example.line,
                    example.command,
                    invocation.join(" "),
                    error.to_string().replace('\n', " ")
                ));
            }
        }
    }
    invalid
}

/// The copy of the contract floor release's agent text (ADR 0009): the skill
/// that its setup installed, the policy block, and the Claude Code hook
/// command, with [`FLOOR_VERSION`] wherever that release wrote its version.
const FLOOR_FIXTURE: &str = "crates/mem-cli/tests/fixtures/contract-floor";
const FLOOR_VERSION: &str = "{{version}}";

/// The skill, policy block, and hook that the contract floor release
/// installed still work with this CLI: every `mem` invocation in them parses,
/// and the gate and the hook prime for their version. While this tree
/// prepares the floor release, the copy must be what this tree installs; once
/// that release is out, it stays as the release wrote it until the floor
/// rises again.
#[test]
fn contract_floor_agent_text_works_with_this_cli() {
    let root = repository_root().join(FLOOR_FIXTURE);
    let floor = contract_floor_release();
    let update = std::env::var_os("UPDATE_CONTRACT_FLOOR").is_some();
    let store = TestRuntimeStore::new("contract-floor");
    store.run(&["init"]);

    let version = if floor_released() {
        assert!(
            !update,
            "{FLOOR_FIXTURE} keeps the agent text that {floor} installed; raise \
             CONTRACT_FLOOR before replacing it"
        );
        floor
    } else {
        let installed = installed_agent_text(&store);
        if update {
            if root.exists() {
                fs::remove_dir_all(&root).expect("remove the floor fixture");
            }
            for (path, content) in &installed {
                let file = root.join(path);
                fs::create_dir_all(file.parent().expect("fixture directory"))
                    .expect("create the floor fixture");
                fs::write(&file, content).expect("write the floor fixture");
            }
        }
        let fixture = fixture_text(&root);
        let differing = installed
            .keys()
            .chain(fixture.keys())
            .filter(|path| installed.get(*path) != fixture.get(*path))
            .collect::<BTreeSet<_>>();
        assert!(
            differing.is_empty(),
            "{FLOOR_FIXTURE} must hold the agent text that {floor} will install; these \
             files differ: {differing:?}. Run `mise run contract:floor-update`."
        );
        // Until the version bump, that text pins this tree's version.
        env!("CARGO_PKG_VERSION").to_string()
    };

    let fixture = fixture_text(&root)
        .into_iter()
        .map(|(path, content)| (path, content.replace(FLOOR_VERSION, &version)))
        .collect::<BTreeMap<_, _>>();
    assert!(
        fixture.contains_key("skill/SKILL.md"),
        "{FLOOR_FIXTURE} is empty"
    );
    let invalid = fixture
        .iter()
        .filter(|(path, _)| path.ends_with(".md"))
        .flat_map(|(path, content)| clap_rejections(&format!("{FLOOR_FIXTURE}/{path}"), content))
        .collect::<Vec<_>>();
    assert!(
        invalid.is_empty(),
        "The agent text of {version} uses what this CLI rejects. If that break is \
         deliberate, raise CONTRACT_FLOOR and replace the fixture (ADR 0009):\n{}",
        invalid.join("\n")
    );

    let primed = store.run(&["--read-only", "prime", "--skill-version", &version]);
    assert!(primed.contains("=== mnemark context"), "{primed}");
    #[cfg(unix)]
    {
        let output = store.shell(fixture["hook-command.txt"].trim_end());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        assert!(
            stdout.contains("=== mnemark context") && !stdout.contains("mnemark unavailable"),
            "{stdout}"
        );
    }
}

/// The agent text that `mem setup claude-code` installs, keyed by its path in
/// the floor fixture, with this release's version written as
/// [`FLOOR_VERSION`].
fn installed_agent_text(store: &TestRuntimeStore) -> BTreeMap<String, String> {
    let base = store.run_dir().join("setup-base");
    fs::create_dir_all(&base).expect("setup base");
    store.run(&[
        "setup",
        "claude-code",
        "--base-dir",
        base.to_str().expect("UTF-8 setup base"),
    ]);
    let mut installed = BTreeMap::new();
    let skill = base.join(".agents/skills/mnemark");
    for file in files_under(&skill) {
        installed.insert(
            format!("skill/{}", relative_path(&skill, &file)),
            read_text(&file),
        );
    }
    installed.insert(
        "policy.md".to_string(),
        read_text(&base.join(".claude/CLAUDE.md")),
    );
    let settings: serde_json::Value =
        serde_json::from_str(&read_text(&base.join(".claude/settings.json")))
            .expect("Claude Code settings");
    let command = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .expect("SessionStart hook command");
    installed.insert("hook-command.txt".to_string(), format!("{command}\n"));
    let release = env!("CARGO_PKG_VERSION");
    installed
        .into_iter()
        .map(|(path, content)| (path, content.replace(release, FLOOR_VERSION)))
        .collect()
}

/// The files of the floor fixture, keyed by their path in it; empty when it
/// does not exist.
fn fixture_text(root: &Path) -> BTreeMap<String, String> {
    if !root.exists() {
        return BTreeMap::new();
    }
    files_under(root)
        .into_iter()
        .map(|file| (relative_path(root, &file), read_text(&file)))
        .collect()
}

fn files_under(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
    {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            files.push(path);
        }
    }
    files
}

fn relative_path(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .expect("file under its root")
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_text(path: &Path) -> String {
    normalize_line_endings(
        &fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
    )
}
