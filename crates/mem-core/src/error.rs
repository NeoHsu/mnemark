use std::fmt;

use anyhow::Error;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorCode {
    /// Another process holds what the command needs; the command can be
    /// repeated as it is.
    Busy,
    Compatibility,
    Conflict,
    Integrity,
    NotFound,
    SafetyViolation,
    Usage,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Compatibility => "compatibility",
            Self::Conflict => "conflict",
            Self::Integrity => "integrity",
            Self::NotFound => "not_found",
            Self::SafetyViolation => "safety_violation",
            Self::Usage => "usage",
        }
    }

    pub fn exit_code(self) -> u8 {
        match self {
            // EX_TEMPFAIL: the caller is invited to try again later.
            Self::Busy => 75,
            Self::Compatibility | Self::SafetyViolation | Self::Usage => 2,
            Self::NotFound => 4,
            Self::Conflict | Self::Integrity => 1,
        }
    }
}

#[derive(Debug)]
pub struct MnemarkError {
    code: ErrorCode,
    message: String,
    details: Option<Value>,
    retryable: bool,
}

impl MnemarkError {
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// Machine-readable facts about the failure, for the JSON error envelope.
    /// Never holds the rejected value itself.
    pub fn details(&self) -> Option<&Value> {
        self.details.as_ref()
    }

    /// True when repeating the same command unchanged can succeed.
    pub fn retryable(&self) -> bool {
        self.retryable
    }
}

impl fmt::Display for MnemarkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MnemarkError {}

fn classified(code: ErrorCode, message: impl Into<String>) -> Error {
    MnemarkError {
        code,
        message: message.into(),
        details: None,
        retryable: false,
    }
    .into()
}

/// A failure that repeating the same command can get past, because another
/// process held what this one needed.
pub fn busy(message: impl Into<String>, details: Value) -> Error {
    MnemarkError {
        code: ErrorCode::Busy,
        message: message.into(),
        details: Some(details),
        retryable: true,
    }
    .into()
}

pub fn compatibility(message: impl Into<String>) -> Error {
    classified(ErrorCode::Compatibility, message)
}

pub fn conflict(message: impl Into<String>) -> Error {
    classified(ErrorCode::Conflict, message)
}

pub fn integrity(message: impl Into<String>) -> Error {
    classified(ErrorCode::Integrity, message)
}

pub fn not_found(message: impl Into<String>) -> Error {
    classified(ErrorCode::NotFound, message)
}

pub fn safety_violation(message: impl Into<String>) -> Error {
    classified(ErrorCode::SafetyViolation, message)
}

/// A safety violation that also reports structured `details`.
pub fn safety_violation_with_details(message: impl Into<String>, details: Value) -> Error {
    MnemarkError {
        code: ErrorCode::SafetyViolation,
        message: message.into(),
        details: Some(details),
        retryable: false,
    }
    .into()
}

pub fn usage(message: impl Into<String>) -> Error {
    classified(ErrorCode::Usage, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifications_keep_stable_codes_and_exit_statuses() {
        let cases = [
            (busy("busy", serde_json::json!({})), "busy", 75),
            (compatibility("compatibility"), "compatibility", 2),
            (conflict("conflict"), "conflict", 1),
            (integrity("integrity"), "integrity", 1),
            (not_found("not found"), "not_found", 4),
            (safety_violation("unsafe"), "safety_violation", 2),
            (usage("invalid input"), "usage", 2),
        ];

        for (error, expected_code, expected_exit) in cases {
            let actual = error
                .downcast_ref::<MnemarkError>()
                .map(|classified| (classified.code().as_str(), classified.code().exit_code()));
            assert_eq!(actual, Some((expected_code, expected_exit)));
        }
    }

    #[test]
    fn details_are_carried_only_when_given() {
        let plain = safety_violation("unsafe");
        let plain = plain.downcast_ref::<MnemarkError>().expect("classified");
        assert_eq!(plain.details(), None);
        assert!(!plain.retryable());

        let detailed =
            safety_violation_with_details("unsafe", serde_json::json!({"rules": ["jwt"]}));
        let detailed = detailed.downcast_ref::<MnemarkError>().expect("classified");
        assert_eq!(detailed.code(), ErrorCode::SafetyViolation);
        assert_eq!(
            detailed.details(),
            Some(&serde_json::json!({"rules": ["jwt"]}))
        );
    }

    #[test]
    fn only_a_busy_failure_invites_a_retry() {
        let waiting = busy("locked", serde_json::json!({"waited_ms": 5}));
        let waiting = waiting.downcast_ref::<MnemarkError>().expect("classified");
        assert!(waiting.retryable());
        assert_eq!(
            waiting.details(),
            Some(&serde_json::json!({"waited_ms": 5}))
        );

        for error in [
            compatibility("x"),
            conflict("x"),
            integrity("x"),
            not_found("x"),
            safety_violation("x"),
            usage("x"),
        ] {
            let error = error.downcast_ref::<MnemarkError>().expect("classified");
            assert!(!error.retryable(), "{}", error.code().as_str());
        }
    }
}
