use std::fmt;

use anyhow::{Error, Result};
use serde_json::{Map, Value, json};

use crate::command_effect::CommandEffect;
use crate::read_only::PROPOSAL_HINT_ENV;

pub(crate) const INDEX_STALE_AFTER_WRITE: &str = "index_stale_after_write";
pub(crate) const NOT_FOUND: &str = "not_found";
pub(crate) const SAFETY_VIOLATION: &str = "safety_violation";
pub(crate) const USAGE: &str = "usage";
pub(crate) const VERSION_MISMATCH: &str = "version_mismatch";

#[derive(Debug)]
pub(crate) struct StructuredCommandError {
    code: &'static str,
    message: String,
    exit_code: u8,
    retryable: bool,
    details: Value,
}

impl StructuredCommandError {
    pub(crate) fn code(&self) -> &'static str {
        self.code
    }

    pub(crate) fn exit_code(&self) -> u8 {
        self.exit_code
    }

    pub(crate) fn retryable(&self) -> bool {
        self.retryable
    }

    pub(crate) fn details(&self) -> &Value {
        &self.details
    }
}

impl fmt::Display for StructuredCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for StructuredCommandError {}

fn structured_error(
    code: &'static str,
    message: impl Into<String>,
    exit_code: u8,
    details: Value,
) -> Error {
    StructuredCommandError {
        code,
        message: message.into(),
        exit_code,
        retryable: false,
        details,
    }
    .into()
}

pub(crate) fn not_found_error(message: impl Into<String>) -> Error {
    structured_error(NOT_FOUND, message, 4, Value::Object(Map::new()))
}

pub(crate) fn usage_error(message: impl Into<String>) -> Error {
    structured_error(USAGE, message, 2, Value::Object(Map::new()))
}

/// A command the read-only guard blocked. `details.effects` carries the
/// classified effects, and `details.proposal_hint`, when the operator set one,
/// says how this environment takes changes instead.
pub(crate) fn read_only_violation_error(
    effect: &CommandEffect,
    proposal_hint: Option<&str>,
) -> Result<Error> {
    let effects = serde_json::to_string(effect)?;
    let mut details = Map::new();
    details.insert("effects".to_string(), serde_json::to_value(effect)?);
    let message = match proposal_hint {
        None => format!("command is blocked by --read-only; classified effects: {effects}"),
        Some(hint) => {
            details.insert("proposal_hint".to_string(), json!(hint));
            format!(
                "command is blocked by --read-only, which {PROPOSAL_HINT_ENV} implies; \
                 classified effects: {effects}; operator proposal hint: {hint}"
            )
        }
    };
    Ok(structured_error(
        SAFETY_VIOLATION,
        message,
        2,
        Value::Object(details),
    ))
}

pub(crate) fn version_mismatch_error(
    skill_version: &str,
    message: String,
    recommended_action: &str,
    update_command: Option<&str>,
) -> Error {
    structured_error(
        VERSION_MISMATCH,
        message,
        2,
        json!({
            "cli_version": env!("CARGO_PKG_VERSION"),
            "skill_version": skill_version,
            "compatible": false,
            "recommended_action": recommended_action,
            "update_command": update_command,
            // Every fix changes the installed wiring or the binary, so an
            // agent runs one only after the user approves it.
            "requires_approval": true
        }),
    )
}

pub(crate) fn committed_index_error(
    operation: &str,
    operation_details: Value,
    source: Error,
) -> Error {
    let mut details = match operation_details {
        Value::Object(details) => details,
        _ => Map::new(),
    };
    details.insert("operation".to_string(), json!(operation));
    details.insert("durable_write_committed".to_string(), json!(true));
    details.insert("index_stale".to_string(), json!(true));
    details.insert("recovery".to_string(), json!("mem reindex"));

    structured_error(
        INDEX_STALE_AFTER_WRITE,
        format!(
            "durable {operation} committed, but the search index update failed; run `mem reindex`: {source:#}"
        ),
        1,
        Value::Object(details),
    )
}
