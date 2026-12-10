use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, error::ErrorKind};
use serde_json::json;

mod actor;
mod args;
mod cli_error;
mod command_effect;
mod commands;
mod read_only;

use args::*;
use cli_error::{StructuredCommandError, read_only_violation_error};
use command_effect::{CommandEffect, StoreAccess};
use commands::*;
use mem_core::app::{App, LockMode, with_store_lock};
use mem_core::error::MnemarkError;
use mem_core::index as memory_index;
use mem_core::util::strip_secrets;
use read_only::ReadOnlyPolicy;

fn main() -> ExitCode {
    let wants_json_errors = std::env::args_os().any(|arg| arg == "--json-errors");
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let exit_code = u8::try_from(error.exit_code()).unwrap_or(2);
            if wants_json_errors {
                let response = json!({
                    "status": "error",
                    "contract_version": CLI_OUTPUT_CONTRACT_VERSION,
                    "code": "cli_parse_error",
                    "message": safe_error_message(error.to_string()),
                    "exit_code": exit_code,
                    "retryable": false
                });
                let _ = write_stderr_line(&response.to_string());
            } else {
                let _ = write_stderr_line(&safe_error_message(error.to_string()));
            }
            return ExitCode::from(exit_code);
        }
    };
    let json_errors = cli.json_errors;
    let hook_output = match &cli.command {
        Command::Prime(args) => args.hook_output,
        _ => None,
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if is_broken_pipe(&error) => ExitCode::SUCCESS,
        // A session-start hook that prints JSON has to print it whatever
        // happened, and the model reads the reason only from there.
        Err(error) if hook_output.is_some() => {
            let message = safe_error_message(format!("{error:#}"));
            let unavailable = format!(
                "[mnemark unavailable: {message}; continue without memory reads or writes]"
            );
            if let Some(platform) = hook_output {
                let _ = print_text(format!("{}\n", platform.render(&unavailable)));
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let structured = error.downcast_ref::<StructuredCommandError>();
            let core = error.downcast_ref::<MnemarkError>();
            let exit_code = structured.map_or_else(
                || core.map_or(1, |error| error.code().exit_code()),
                StructuredCommandError::exit_code,
            );
            let code = structured.map_or_else(
                || core.map_or("command_failed", |error| error.code().as_str()),
                StructuredCommandError::code,
            );
            let message = safe_error_message(format!("{error:#}"));
            if json_errors {
                let mut response = json!({
                    "status": "error",
                    "contract_version": CLI_OUTPUT_CONTRACT_VERSION,
                    "code": code,
                    "message": message,
                    "exit_code": exit_code,
                    "retryable": structured.map_or_else(
                        || core.is_some_and(MnemarkError::retryable),
                        StructuredCommandError::retryable,
                    )
                });
                if let Some(structured) = structured {
                    response["details"] = structured.details().clone();
                } else if let Some(details) = core.and_then(MnemarkError::details) {
                    response["details"] = details.clone();
                }
                let _ = write_stderr_line(&response.to_string());
            } else {
                let _ = write_stderr_line(&format!("Error: {message}"));
            }
            ExitCode::from(exit_code)
        }
    }
}

fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

fn safe_error_message(message: String) -> String {
    let redacted = strip_secrets(&message)
        .unwrap_or_else(|_| "error details could not be rendered safely".into());
    terminal_safe(&redacted)
}

fn terminal_safe(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        if is_terminal_unsafe(character) {
            output.extend(character.escape_default());
        } else {
            output.push(character);
        }
    }
    output
}

/// Control characters, and the bidirectional formatting characters that can
/// reorder or hide text on a terminal.
fn is_terminal_unsafe(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn run(cli: Cli) -> Result<()> {
    configure_output_limit(cli.max_bytes)?;
    let read_only_flag = cli.read_only;

    // Contract, schema, and operation introspection remain available even when
    // user/store configuration is missing or malformed.
    let command = match cli.command {
        Command::Contract(args) => return cmd_contract(args),
        Command::Schema { command } => return cmd_schema(command),
        Command::Operation { command } => return cmd_operation(command, cli.home.as_deref()),
        command => command,
    };
    // The session gate, like `mem contract`, judges the skill version before
    // it reads any configuration or store data.
    if let Command::Prime(PrimeArgs {
        skill_version: Some(skill_version),
        ..
    }) = &command
    {
        require_compatible_skill(skill_version)?;
    }

    // An operator's proposal hint makes the guard mandatory for every
    // store-facing command.
    let policy = ReadOnlyPolicy::resolve(read_only_flag)?;

    // Every store-facing command uses explicit/runtime discovery. A source
    // checkout is never selected implicitly; development stores must use
    // --home or MNEMARK_HOME.
    let mut app = App::discover_runtime_with_home(cli.home.as_deref())?;
    app.lock_timeout = std::time::Duration::from_secs(cli.lock_timeout);
    app.actor = actor::resolve();
    let effect = CommandEffect::classify(&command);
    if policy.enforced && effect.mutates() {
        return Err(read_only_violation_error(
            &effect,
            policy.proposal_hint.as_deref(),
        )?);
    }

    let lock_mode = match effect.store_access {
        // A command that reaches the network takes the lock itself, around
        // its local steps only, so that a slow remote never blocks writers.
        _ if effect.locks_in_steps() => None,
        StoreAccess::ExclusiveLock => Some(LockMode::Exclusive),
        StoreAccess::SharedLock => Some(LockMode::Shared),
        StoreAccess::None | StoreAccess::ReadOnly => None,
    };
    match lock_mode {
        Some(mode) => with_store_lock(&app, mode, || dispatch(&app, command, &policy)),
        None => dispatch(&app, command, &policy),
    }
}

fn dispatch(app: &App, command: Command, policy: &ReadOnlyPolicy) -> Result<()> {
    match command {
        Command::Init => {
            app.init()?;
            memory_index::refresh(&app.conn()?, &app.index_path)?;
            print_json(&json!({"status": "initialized", "root": app.root}))?;
        }
        Command::Migrate(args) => cmd_migrate(app, args)?,
        Command::Save(args) => cmd_save(app, args)?,
        Command::Query(args) => cmd_query(app, args)?,
        Command::Show(args) => cmd_show(app, args)?,
        Command::Prime(args) => cmd_prime(app, args, policy.proposal_hint.as_deref())?,
        Command::Doctor(args) => cmd_doctor(app, args)?,
        Command::Sync(args) => cmd_sync(app, args)?,
        Command::Update(args) => cmd_update(app, args)?,
        Command::Supersede(args) => cmd_supersede(app, args)?,
        Command::Delete(args) => cmd_delete(app, args)?,
        Command::Reindex => {
            app.require_schema()?;
            memory_index::rebuild(&app.conn()?, &app.index_path)?;
            print_json(&json!({"status": "reindexed"}))?;
        }
        Command::Context(args) => cmd_context(args)?,
        Command::Config { command } => cmd_config(app, command, policy)?,
        Command::Contract(_) | Command::Schema { .. } | Command::Operation { .. } => {
            unreachable!("store-independent discovery handled before store discovery")
        }
        Command::Setup { command } => cmd_setup(command)?,
        Command::History(args) => cmd_history(app, args)?,
        Command::Stats(args) => cmd_stats(app, args)?,
        Command::Audit(args) => cmd_audit(app, args)?,
        Command::Reconcile(args) => cmd_reconcile(app, args)?,
        Command::Gc(args) => cmd_gc(app, args)?,
        Command::Export(args) => cmd_export(app, args)?,
        Command::Import(args) => cmd_import(app, args)?,
        Command::Merge(args) => cmd_merge(app, args)?,
        Command::Bundle { command } => cmd_bundle(app, command)?,
        Command::Retro { command } => cmd_retro(app, command)?,
        Command::Workflow { command } => cmd_workflow(app, command)?,
        Command::Artifact { command } => cmd_artifact(app, command)?,
        Command::Ambiguity { command } => cmd_ambiguity(app, command)?,
        Command::Graph { command } => cmd_graph(app, command)?,
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_error_text_escapes_controls_and_bidi_overrides() {
        assert_eq!(
            terminal_safe("safe\n\u{1b}[31m\u{202e}txt"),
            r"safe\n\u{1b}[31m\u{202e}txt"
        );
    }
}
