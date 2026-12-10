//! Detection and redaction of secret-like values in durable text.
//!
//! A rule pairs a pattern with a check on what the pattern captured. The
//! pattern finds a candidate, such as `password=<value>`; the check decides
//! whether the value has the shape of a credential or only of a reference,
//! a placeholder, or a sentence about credentials. `SECRET_CASES` in this
//! module's tests fixes both sides: extend it before changing a rule.

use std::borrow::Cow;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::{Captures, Regex};
use serde_json::{Value, json};

use crate::atomic_file::atomic_write;
use crate::error;

/// The largest file the secret scan reads, and so the largest file that can
/// become an artifact.
pub(crate) const MAX_SECRET_SCAN_FILE_BYTES: u64 = 134_217_728;
const REDACTED: &str = "[REDACTED]";

/// What a pattern match must also satisfy before it counts as a secret.
#[derive(Clone, Copy)]
enum Check {
    /// The pattern alone identifies a credential format.
    Format,
    /// The captured token must look generated rather than worded, so that
    /// `Bearer authentication-with-refresh` is not a bearer token.
    Generated { token: usize },
    /// `keyword = value` or `keyword: value`. The captured value is judged by
    /// its shape; see [`Assignment::holds_secret`].
    Assignment {
        keyword: usize,
        /// Capture group of the separator; `None` when the pattern only
        /// accepts a quoted value after a colon.
        separator: Option<usize>,
        value: usize,
        min_chars: usize,
    },
    /// The captured password of a `scheme://user:password@host` URL.
    UrlPassword { password: usize },
}

struct Rule {
    /// Stable identifier reported to the caller in place of the value.
    id: &'static str,
    pattern: Regex,
    check: Check,
    /// Capture group kept in front of the redaction marker, for the quoted
    /// form whose key and quotes must survive so JSON stays valid.
    keep_prefix: Option<usize>,
}

impl Rule {
    fn new(id: &'static str, pattern: &str, check: Check) -> Self {
        Self {
            id,
            pattern: Regex::new(pattern).expect("secret pattern"),
            check,
            keep_prefix: None,
        }
    }

    fn matches_secret(&self, haystack: &str, captures: &Captures<'_>) -> bool {
        let group = |index: usize| captures.get(index).map_or("", |found| found.as_str());
        match self.check {
            Check::Format => true,
            Check::Generated { token } => looks_generated(group(token)),
            Check::UrlPassword { password } => {
                let password = group(password);
                !is_reference(password) && !is_mask(password)
            }
            Check::Assignment {
                keyword,
                separator,
                value,
                min_chars,
            } => {
                let whole = captures.get(0).expect("whole match");
                Assignment {
                    keyword: group(keyword),
                    equals: separator.is_some_and(|index| group(index) == "="),
                    quoted: separator.is_none(),
                    min_chars,
                    haystack,
                    start: whole.start(),
                    end: whole.end(),
                }
                .holds_secret(group(value))
            }
        }
    }

    fn redaction(&self, captures: &Captures<'_>) -> String {
        match self.keep_prefix.and_then(|index| captures.get(index)) {
            Some(prefix) => format!("{}\"{REDACTED}\"", prefix.as_str()),
            None => REDACTED.to_string(),
        }
    }
}

const ASSIGNMENT_KEYWORDS: &str = "password|passwd|secret|client_secret|private_key|\
                                   aws_secret_access_key|api_key|apikey|access_key|access_token";

/// Rules in the order they run. A later rule sees the text the earlier ones
/// already redacted, so the most specific formats come first.
static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let quoted_assignment = Rule {
        keep_prefix: Some(1),
        ..Rule::new(
            "keyword_assignment",
            &format!(r#"(?i)(["']?({ASSIGNMENT_KEYWORDS}|token)["']?\s*:\s*)["']([^"'\r\n]+)["']"#),
            Check::Assignment {
                keyword: 2,
                separator: None,
                value: 3,
                min_chars: 4,
            },
        )
    };
    vec![
        quoted_assignment,
        Rule::new(
            "private_key_block",
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
            Check::Format,
        ),
        Rule::new(
            "jwt",
            r"\beyJ[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]+",
            Check::Format,
        ),
        Rule::new(
            "anthropic_api_key",
            r"\bsk-ant-[A-Za-z0-9_\-]{16,}",
            Check::Format,
        ),
        // The word boundary keeps `task-runner-configuration` out, and the
        // generated-token check keeps a hyphenated phrase that starts with
        // `sk-` out.
        Rule::new(
            "openai_api_key",
            r"\bsk-([A-Za-z0-9_\-]{16,})",
            Check::Generated { token: 1 },
        ),
        Rule::new(
            "stripe_api_key",
            r"(?i)\bsk_(?:live|test)_[A-Za-z0-9]{16,}",
            Check::Format,
        ),
        Rule::new(
            "github_token",
            r"\bgh[opusr]_[A-Za-z0-9_]{16,}",
            Check::Format,
        ),
        Rule::new(
            "github_token",
            r"\bgithub_pat_[A-Za-z0-9_]{20,}",
            Check::Format,
        ),
        Rule::new(
            "gitlab_token",
            r"\bglpat-[A-Za-z0-9_\-]{16,}",
            Check::Format,
        ),
        Rule::new(
            "google_api_key",
            r"\bAIza[0-9A-Za-z_\-]{20,}",
            Check::Format,
        ),
        Rule::new("npm_token", r"\bnpm_[A-Za-z0-9]{20,}", Check::Format),
        Rule::new("slack_token", r"\bxoxb-[A-Za-z0-9\-]{16,}", Check::Format),
        Rule::new("aws_access_key_id", r"\bAKIA[0-9A-Z]{16}", Check::Format),
        Rule::new(
            "bearer_token",
            r"(?i)\bbearer\s+([A-Za-z0-9._\-]{16,})",
            Check::Generated { token: 1 },
        ),
        Rule::new(
            "url_credentials",
            r"(?i)\b[a-z][a-z0-9+.\-]*://[^\s/:]+:([^\s/@]+)@[^\s]+",
            Check::UrlPassword { password: 1 },
        ),
        Rule::new(
            "keyword_assignment",
            &format!(r"(?i)({ASSIGNMENT_KEYWORDS})\s*([=:])\s*(\S+)"),
            Check::Assignment {
                keyword: 1,
                separator: Some(2),
                value: 3,
                min_chars: 4,
            },
        ),
        // `token` alone is a common word, so only the colon form with a
        // token-shaped value of some length is a candidate.
        Rule::new(
            "keyword_assignment",
            r"(?i)(token)\s*(:)\s*([A-Za-z0-9._\-]{8,})",
            Check::Assignment {
                keyword: 1,
                separator: Some(2),
                value: 3,
                min_chars: 8,
            },
        ),
    ]
});

/// One `keyword = value` candidate and where it sits in the scanned text.
struct Assignment<'a> {
    keyword: &'a str,
    /// The separator is `=`, the form configuration and code use.
    equals: bool,
    /// The value was quoted after a colon, as in JSON.
    quoted: bool,
    min_chars: usize,
    haystack: &'a str,
    start: usize,
    end: usize,
}

impl Assignment<'_> {
    /// Decides whether `raw`, the text after the separator, is a secret.
    ///
    /// Not secrets: a value that is too short; a reference to where the
    /// secret lives (`${VAR}`, `os.environ[...]`, `settings.API_KEY`, a file
    /// path); a placeholder or a statement of absence (`<token>`, `null`,
    /// `YOUR_API_KEY`); a quantity (`8k`); text in a non-Latin script; and a
    /// plain word that begins a sentence (`token: approximately 8k`). A plain
    /// word is a secret only where an assignment is unmistakable: after `=`,
    /// inside quotes, or alone on its line as in a config file.
    fn holds_secret(&self, raw: &str) -> bool {
        let value = if self.quoted {
            raw.trim()
        } else {
            trim_wrapping(raw)
        };
        if value.chars().count() < self.min_chars
            || is_reference(raw)
            || is_reference(value)
            || is_placeholder(raw)
            || is_placeholder(value)
            || value
                .chars()
                .any(|character| !character.is_ascii() && character.is_alphabetic())
        {
            return false;
        }
        if value.contains(char::is_whitespace) {
            // A quoted phrase. It holds a secret only when one of its words
            // looks generated: `"password": "Tr0ub4dor and more"`.
            return value
                .split_whitespace()
                .any(|word| word.chars().count() >= 8 && looks_generated(word));
        }
        if NUMERIC_QUANTITY.is_match(value) {
            let password_like = self.keyword.to_ascii_lowercase().starts_with("pass");
            return password_like
                && value.len() >= 6
                && value.bytes().all(|byte| byte.is_ascii_digit());
        }
        if is_path_or_url(value) || CODE_EXPRESSION.is_match(value) || names_a_credential(value) {
            return false;
        }
        if !is_worded(value) {
            return true;
        }
        if value.contains(['.', '_']) {
            // `settings.API_KEY`, `DB_PASSWORD`: an identifier, not a value.
            return false;
        }
        self.equals || self.quoted || self.stands_alone_on_line()
    }

    /// True when nothing but the key precedes the assignment on its line and
    /// nothing but a comment follows it, as in `.env` and YAML files.
    fn stands_alone_on_line(&self) -> bool {
        let line_start = self.haystack[..self.start]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let line_end = self.haystack[self.end..]
            .find('\n')
            .map_or(self.haystack.len(), |index| self.end + index);
        // The pattern starts at the keyword, so `DB_` of `DB_PASSWORD` is
        // still in front of it.
        let before = self.haystack[line_start..self.start]
            .trim_end_matches(|character: char| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
            })
            .trim();
        let after = self.haystack[self.end..line_end].trim();
        let key_leads = before.is_empty()
            || ["-", "*", "export", "set", "env", "arg"]
                .iter()
                .any(|marker| before.eq_ignore_ascii_case(marker));
        key_leads && (after.is_empty() || after.starts_with('#') || after.starts_with("//"))
    }
}

static ENVIRONMENT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\$[A-Za-z_][A-Za-z0-9_]*|%[A-Za-z_][A-Za-z0-9_]*%)$").expect("pattern")
});
static NUMERIC_QUANTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9][0-9.,_]*[A-Za-z%]{0,3}$").expect("pattern"));
static CODE_EXPRESSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.]*[(\[]").expect("pattern"));
static PATH_OR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:/|~/|\.\.?/|[A-Za-z]:[\\/]|[A-Za-z][A-Za-z0-9+.\-]*://)").expect("pattern")
});
/// One word of an identifier or phrase: `password`, `API`, `apiKey`, `sha256`.
static WORDED_SEGMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Z]+|[A-Z]?[a-z]+(?:[A-Z][a-z]*)*)[0-9]{0,3}$").expect("pattern")
});

/// Expressions that read a secret from somewhere else.
const REFERENCE_PREFIXES: [&str; 13] = [
    "process.env",
    "os.environ",
    "os.getenv",
    "getenv(",
    "env.",
    "env(",
    "env[",
    "env:",
    "secrets.",
    "var.",
    "vault:",
    "op://",
    "1password",
];

/// Values that state a type or an absence, or name a secret manager.
const PLACEHOLDER_WORDS: [&str; 26] = [
    "null",
    "none",
    "nil",
    "undefined",
    "true",
    "false",
    "empty",
    "unset",
    "missing",
    "n/a",
    "tbd",
    "todo",
    "hidden",
    "masked",
    "omitted",
    "required",
    "optional",
    "string",
    "str",
    "text",
    "bytes",
    "varchar",
    "secretstr",
    "secretstring",
    "bitwarden",
    "keychain",
];

/// Words that mark a worded value as a stand-in: `example-token`,
/// `dummy_secret`. A value that only contains one, such as `Example123`, is
/// still judged by its shape.
const STAND_IN_WORDS: [&str; 6] = [
    "example",
    "placeholder",
    "changeme",
    "redacted",
    "dummy",
    "sample",
];

const WORD_SEPARATORS: [char; 5] = ['.', '_', '-', '/', '\''];

/// Names a variable that holds a credential is usually given, as in
/// `login(password=password)`.
const CREDENTIAL_NAMES: [&str; 13] = [
    "password",
    "passwd",
    "pass",
    "pwd",
    "secret",
    "token",
    "key",
    "apikey",
    "credentials",
    "creds",
    "auth",
    "value",
    "bearer",
];

/// The value itself: without the quotes, parentheses, or sentence
/// punctuation around it, and without what follows its closing quote in
/// compact JSON such as `["secret:rotation","next"]`.
fn trim_wrapping(raw: &str) -> &str {
    let opened = raw.trim_start_matches(['"', '\'', '`', '(']);
    let closed = opened
        .char_indices()
        .find(|(index, character)| {
            matches!(character, '"' | '\'' | '`')
                && opened[index + character.len_utf8()..]
                    .chars()
                    .next()
                    .is_none_or(|next| matches!(next, ',' | ']' | '}' | ')' | ';'))
        })
        .map_or(opened, |(index, _)| &opened[..index]);
    closed.trim_end_matches(['"', '\'', '`', ')', ',', ';', '.', ':', '!', '?'])
}

/// `${VAR}`, `$VAR`, `%VAR%`, `$(command)`, `{{ template }}`, `<name>`,
/// `[name]`, and expressions that read the environment or a secret manager.
fn is_reference(value: &str) -> bool {
    let bracketed = |open: char, close: char| {
        value.strip_prefix(open).is_some_and(|rest| {
            rest.ends_with(close) || rest.starts_with(|next: char| next.is_ascii_alphabetic())
        })
    };
    let lower = value.to_ascii_lowercase();
    value.starts_with("${")
        || value.starts_with("$(")
        || value.starts_with("{{")
        || ENVIRONMENT_NAME.is_match(value)
        || bracketed('<', '>')
        || bracketed('[', ']')
        || bracketed('{', '}')
        || REFERENCE_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// `********`, `xxxx-xxxx`, `...`: a value that was already masked.
fn is_mask(value: &str) -> bool {
    value.chars().count() >= 3
        && value.chars().all(|character| {
            matches!(
                character,
                '*' | 'x' | 'X' | '.' | '•' | '-' | '_' | '#' | '?'
            )
        })
}

fn is_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    is_mask(value)
        || PLACEHOLDER_WORDS.contains(&lower.as_str())
        || lower.starts_with("your_")
        || lower.starts_with("your-")
        || (is_worded(value)
            && lower
                .split(WORD_SEPARATORS)
                .any(|segment| STAND_IN_WORDS.contains(&segment)))
}

fn is_path_or_url(value: &str) -> bool {
    PATH_OR_URL.is_match(value)
}

fn names_a_credential(value: &str) -> bool {
    CREDENTIAL_NAMES.contains(&value.to_ascii_lowercase().as_str())
}

/// True when every part of `value` between `.`, `_`, `-`, `/`, and `'` is a
/// word: letters in a usual casing, optionally followed by a short number.
fn is_worded(value: &str) -> bool {
    let mut segments = value
        .split(WORD_SEPARATORS)
        .filter(|segment| !segment.is_empty())
        .peekable();
    segments.peek().is_some() && segments.all(|segment| WORDED_SEGMENT.is_match(segment))
}

/// A token looks generated unless it reads as a phrase: several words joined
/// by separators, as in `authentication-with-refresh`. A random token of the
/// lengths these rules require holds a digit run or an irregular mix of
/// cases, and an unbroken run of that many letters is not a word either.
fn looks_generated(token: &str) -> bool {
    !(is_worded(token) && token.contains(WORD_SEPARATORS))
}

/// The result of scanning one text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretScan {
    /// The text with every detected value replaced by `[REDACTED]`.
    pub redacted: String,
    /// Identifiers of the rules that matched, in the order first seen.
    pub rules: Vec<&'static str>,
}

impl SecretScan {
    pub fn found(&self) -> bool {
        !self.rules.is_empty()
    }
}

pub fn scan_secrets(input: &str) -> SecretScan {
    let mut text = input.to_string();
    let mut rules: Vec<&'static str> = Vec::new();
    for rule in RULES.iter() {
        let replaced = rule.pattern.replace_all(&text, |captures: &Captures<'_>| {
            if rule.matches_secret(&text, captures) {
                if !rules.contains(&rule.id) {
                    rules.push(rule.id);
                }
                rule.redaction(captures)
            } else {
                captures[0].to_string()
            }
        });
        if let Cow::Owned(replaced) = replaced {
            text = replaced;
        }
    }
    SecretScan {
        redacted: text,
        rules,
    }
}

pub fn strip_secrets(input: &str) -> Result<String> {
    Ok(scan_secrets(input).redacted)
}

/// What a rejected text write tells the agent. Redaction changes what the
/// store keeps, so the message says to redact only with the user's approval:
/// an agent that reads only this error must not pass the flag on its own.
const REJECTED_WRITE: &str = "write rejected without exposing the value. Remove the secret or \
     reword text that only resembles one; pass --redact-secrets only when the user approves \
     redaction";

fn rejection(field: &str, rules: &[&'static str], consequence: &str) -> anyhow::Error {
    error::safety_violation_with_details(
        format!(
            "secret-like value detected in {field} (rule: {}); {consequence}",
            rules.join(", ")
        ),
        json!({"field": field, "rules": rules}),
    )
}

pub fn sanitize_secret_field(input: &str, field: &str, allow_redaction: bool) -> Result<String> {
    let scan = scan_secrets(input);
    if scan.found() && !allow_redaction {
        return Err(rejection(field, &scan.rules, REJECTED_WRITE));
    }
    Ok(scan.redacted)
}

/// [`sanitize_secret_field`] for every string in a JSON value, object keys
/// included: the value with each detected secret redacted, or a rejection
/// that names `field` and every rule that matched anywhere in it.
pub fn sanitize_secret_json(value: &Value, field: &str, allow_redaction: bool) -> Result<Value> {
    let mut rules = Vec::new();
    let redacted = redact_json(value, &mut rules);
    if !rules.is_empty() && !allow_redaction {
        return Err(rejection(field, &rules, REJECTED_WRITE));
    }
    Ok(redacted)
}

fn redact_json(value: &Value, rules: &mut Vec<&'static str>) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text(text, rules)),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| redact_json(value, rules))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (redact_text(key, rules), redact_json(value, rules)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `text` with its secrets redacted; adds the rules that matched to `rules`.
fn redact_text(text: &str, rules: &mut Vec<&'static str>) -> String {
    let scan = scan_secrets(text);
    for rule in scan.rules {
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    scan.redacted
}

/// Validate a text or binary file for secret-like values and optionally redact
/// UTF-8 text in place. Binary data is never rewritten because doing so could
/// silently corrupt an executable or archive.
pub fn sanitize_secret_file(path: &Path, field: &str, allow_redaction: bool) -> Result<bool> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error::safety_violation(format!(
            "refusing to scan non-regular {field}: {}",
            path.display()
        )));
    }
    let file_bytes = metadata.len();
    if file_bytes > MAX_SECRET_SCAN_FILE_BYTES {
        return Err(error::safety_violation(format!(
            "{field} exceeds the {MAX_SECRET_SCAN_FILE_BYTES}-byte secret-scan limit"
        )));
    }
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let (sanitized, redacted) = sanitize_secret_bytes(bytes, field, allow_redaction)?;
    if redacted {
        atomic_write(path, &sanitized).with_context(|| format!("redact {}", path.display()))?;
    }
    Ok(redacted)
}

/// The content of a file named `field` with each secret-like value redacted,
/// and whether any was. Without `allow_redaction` a detected value rejects the
/// content. UTF-8 text can be redacted; binary data never is, because
/// rewriting it could silently corrupt an executable or archive.
pub fn sanitize_secret_bytes(
    bytes: Vec<u8>,
    field: &str,
    allow_redaction: bool,
) -> Result<(Vec<u8>, bool)> {
    match String::from_utf8(bytes) {
        Ok(text) => {
            let sanitized = sanitize_secret_field(&text, field, allow_redaction)?;
            if sanitized == text {
                Ok((text.into_bytes(), false))
            } else {
                Ok((sanitized.into_bytes(), true))
            }
        }
        Err(error) => {
            let bytes = error.into_bytes();
            let scan = scan_secrets(&String::from_utf8_lossy(&bytes));
            if scan.found() {
                return Err(rejection(
                    field,
                    &scan.rules,
                    "binary files cannot be redacted safely",
                ));
            }
            Ok((bytes, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_common_secret_patterns() {
        let token = ["abcdefgh", "ijklmnop"].concat();
        let password = ["hun", "ter2"].concat();
        let input = format!("token=Bearer {token} password={password}");
        let stripped = strip_secrets(&input).expect("strip secrets");
        assert!(stripped.contains("[REDACTED]"));
        assert!(!stripped.contains(&password));
    }

    #[test]
    fn strips_api_key_patterns() {
        let first = ["abc123", "supersecret"].concat();
        let second = ["xyzXYZ", "9876543210"].concat();
        let first_label = ["api", "_key"].concat();
        let second_label = ["api", "key"].concat();
        let input = format!("{first_label}={first} {second_label}: {second}");
        let stripped = strip_secrets(&input).expect("strip API keys");
        assert!(stripped.contains("[REDACTED]"));
        assert!(!stripped.contains(&first));
    }

    #[test]
    fn redacts_json_secret_values_without_breaking_json() {
        let password = ["hun", "ter2"].concat();
        let input = serde_json::json!({"password": password, "safe": "value"}).to_string();
        let stripped = strip_secrets(&input).expect("strip JSON secret");
        let parsed: serde_json::Value =
            serde_json::from_str(&stripped).expect("parse redacted JSON");
        assert_eq!(parsed["password"], "[REDACTED]");
        assert_eq!(parsed["safe"], "value");
    }

    #[test]
    fn strips_token_without_bearer() {
        let token = ["abcdefgh", "ijklmnop"].concat();
        let stripped = strip_secrets(&format!("token: {token}")).expect("strip token");
        assert!(stripped.contains("[REDACTED]"));
    }

    #[test]
    fn strips_jwt_token() {
        let jwt = [
            ["eyJhbGci", "OiJIUzI1NiJ9"].concat(),
            ["eyJzdWIi", "OiJ1c2VyIn0"].concat(),
            ["SflKxwRJSMeKKF2Q", "T4fwpMeJf36POk6yJV_adQssw5c"].concat(),
        ]
        .join(".");
        let stripped = strip_secrets(&jwt).expect("strip JWT");
        assert!(stripped.contains("[REDACTED]"));
        assert!(!stripped.contains("eyJ"));
    }

    #[test]
    fn strips_pem_private_key() {
        let begin = ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat();
        let end = ["-----END RSA ", "PRIVATE KEY-----"].concat();
        let body = ["MIIEowIB", "AAKCAQEA"].concat();
        let pem = format!("{begin}\n{body}\n{end}");
        let stripped = strip_secrets(&pem).expect("strip PEM");
        assert!(stripped.contains("[REDACTED]"));
        assert!(!stripped.contains(&body));
    }

    #[test]
    fn strips_every_supported_credential_family() {
        // Assemble all synthetic values at runtime so repository secret
        // scanners do not mistake test fixtures for live credentials.
        let samples = [
            ["sk-", "placeholder1234567890"].concat(),
            ["ghp_", "placeholder1234567890"].concat(),
            ["github_", "pat_", "placeholder1234567890"].concat(),
            ["glpat-", "placeholder1234567890"].concat(),
            ["sk-ant-", "placeholder1234567890"].concat(),
            ["sk_", "live_", "placeholder1234567890"].concat(),
            ["AI", "za", "0123456789abcdefghijklmnop"].concat(),
            ["npm_", "placeholder1234567890123456"].concat(),
            ["xoxb-", "placeholder-1234567890123456"].concat(),
            ["Bearer ", "placeholder.token-1234567890"].concat(),
            [
                "https://user:",
                "placeholder-password@example.invalid/private",
            ]
            .concat(),
            ["access_", "token=", "placeholder1234567890"].concat(),
            ["AK", "IA", "0123456789ABCDEF"].concat(),
        ];
        for sample in &samples {
            let stripped = strip_secrets(sample)
                .unwrap_or_else(|error| panic!("strip credential family: {error}"));
            assert_ne!(&stripped, sample, "credential family was not detected");
            assert!(stripped.contains("[REDACTED]"));
        }
    }

    fn joined(parts: &[&str]) -> String {
        parts.concat()
    }

    /// Texts that hold a secret, with the rule that must report each. The
    /// parts are joined at run time so that repository secret scanners do
    /// not take a fixture for a live credential.
    const SECRET_CASES: &[(&[&str], &str)] = &[
        // Keyword assignments.
        (&["password=", "hun", "ter2"], "keyword_assignment"),
        (&["DB_PASSWORD=", "hun", "ter2"], "keyword_assignment"),
        (
            &[
                "Action: connect to staging with password=",
                "hun",
                "ter2",
                " and rotate it.",
            ],
            "keyword_assignment",
        ),
        (&["passwd=", "let", "mein"], "keyword_assignment"),
        (&["password: ", "sword", "fish"], "keyword_assignment"),
        (
            &["database:\n  - password: ", "sword", "fish", "  # staging"],
            "keyword_assignment",
        ),
        (
            &["export API_KEY=", "abc123", "def456ghi789"],
            "keyword_assignment",
        ),
        (
            &["{\"password\": \"", "sword", "fish", "\"}"],
            "keyword_assignment",
        ),
        (&["password=\"", "Tr0ub4dor", "\""], "keyword_assignment"),
        (
            &["\"password\": \"", "Tr0ub4dor", " and more\""],
            "keyword_assignment",
        ),
        (
            &["client_secret: ", "9f8e7d6c", "5b4a3210"],
            "keyword_assignment",
        ),
        (
            &[
                "aws_secret_access_key = ",
                "wJalrXUtnFEMI",
                "/K7MDENG/bPxRfiCY",
            ],
            "keyword_assignment",
        ),
        (&["token: ", "abcdefgh", "12345678"], "keyword_assignment"),
        (&["token: ", "abcdefgh", "ijklmnop"], "keyword_assignment"),
        (&["password: ", "1234", "5678"], "keyword_assignment"),
        (&["password=", "Example", "123"], "keyword_assignment"),
        (
            &["[\"token:", "abcdef12", "3456\",\"x\"]"],
            "keyword_assignment",
        ),
        // Credential formats.
        (&["sk-", "proj-", "A1b2C3d4E5f6G7h8"], "openai_api_key"),
        (
            &["sk-ant-", "api", "03-", "A1b2C3d4E5f6G7h8"],
            "anthropic_api_key",
        ),
        (&["ghp_", "A1b2C3d4E5f6G7h8I9j0"], "github_token"),
        (
            &["github_", "pat_", "A1b2C3d4E5f6G7h8I9j0K1"],
            "github_token",
        ),
        (&["glpat-", "A1b2C3d4E5f6G7h8"], "gitlab_token"),
        (&["sk_", "live_", "A1b2C3d4E5f6G7h8"], "stripe_api_key"),
        (&["AI", "za", "A1b2C3d4E5f6G7h8I9j0K1l2"], "google_api_key"),
        (&["npm_", "A1b2C3d4E5f6G7h8I9j0K1"], "npm_token"),
        (&["xoxb-", "1234567890-", "A1b2C3d4E5"], "slack_token"),
        (&["AK", "IA", "ABCDEFGHIJKLMNOP"], "aws_access_key_id"),
        (
            &["Authorization: Bearer ", "A1b2C3d4", "E5f6G7h8I9"],
            "bearer_token",
        ),
        (
            &["Authorization: Bearer ", "abcdefgh", "ijklmnop"],
            "bearer_token",
        ),
        (&["sk-", "abcdefghijkl", "mnopqrstuvwx"], "openai_api_key"),
        (
            &["postgres://admin:", "s3cr3tpw", "@db.internal.invalid/app"],
            "url_credentials",
        ),
        (
            &[
                "https://user:",
                "password",
                "@registry.internal.invalid/simple",
            ],
            "url_credentials",
        ),
        (
            &[
                "eyJhbGci",
                "OiJIUzI1NiJ9",
                ".",
                "eyJzdWIi",
                "OiJ1c2VyIn0",
                ".",
                "SflKxwRJSMeKKF2Q",
            ],
            "jwt",
        ),
        (
            &[
                "-----BEGIN ",
                "PRIVATE KEY-----\nMIIEowIB\n-----END ",
                "PRIVATE KEY-----",
            ],
            "private_key_block",
        ),
    ];

    /// Texts that mention credentials without holding one. Each was, or
    /// resembles, a write the scanner once rejected.
    const NOT_SECRET_CASES: &[&str] = &[
        // Sentences about credentials.
        "token: approximately 8k",
        "secret: 一律放 1Password",
        "password:請放在1Password裡",
        "secret: 1Password vault \"Infra\"",
        "password: required for every admin login",
        "secret: keep it in the team password manager",
        "Rotate the API token: quarterly, and after any incident.",
        "Keep each chunk under one token: tokenization differs per model.",
        "Trigger: storing a credential. Action: put the secret: in the vault. Why: memories sync.",
        "\"secret\": \"stored in the team vault\"",
        "token: 1000000000",
        "max_token: 4096",
        "Trigger: user-facing replies. Action: do not use emoji. Why: explicit preference.",
        // References to where the secret lives.
        "password=${DB_PASSWORD}",
        "API_KEY=$OPENAI_API_KEY",
        "password=%DB_PASSWORD%",
        "access_token: ${{ secrets.DEPLOY_TOKEN }}",
        "api_key=$(op read op://infra/openai/key)",
        "password=os.environ[\"DB_PASSWORD\"]",
        "apiKey: process.env.API_KEY",
        "api_key=settings.API_KEY",
        "private_key: ~/.ssh/id_ed25519",
        "private_key=/etc/ssl/private/server.key",
        "api_key: https://console.example.invalid/keys",
        "postgres://app:${DB_PASSWORD}@db.internal.invalid/app",
        "https://x-access-token:<token>@github.com/example/repo.git",
        "ssh://git@ssh.github.com:443/example/repo.git",
        // Placeholders and statements of absence.
        "access_token: null",
        "secret=false",
        "password: \"\"",
        "API_KEY=YOUR_API_KEY",
        "api_key=your-api-key-here",
        "password=<your-password>",
        "password=********",
        "password=[REDACTED]",
        "\"password\": \"[REDACTED]\"",
        "client_secret=example-client-secret",
        // Code that passes a credential along.
        "login(user=name, password=password)",
        "client = Client(api_key=get_secret(\"prod\"))",
        "password: str",
        "password: SecretStr",
        "api_key: Optional[str] = None",
        "token: response.json()[\"token\"]",
        // Words that only contain a credential prefix or keyword.
        "task-runner-configuration",
        "risk-assessment-checklist",
        "Use the desk-booking-reservation-flow and mask-sensitive-output-fields helpers.",
        "sk-learn-compatible-estimators",
        "Bearer authentication-with-refresh",
        "The API supports Bearer authentication-with-refresh.",
        "[\"topic:secrets\",\"secret:rotation-policy\",\"token:budget\"]",
    ];

    #[test]
    fn secret_cases_are_detected_by_the_expected_rule() {
        let mut failures = Vec::new();
        for (parts, rule) in SECRET_CASES {
            let text = joined(parts);
            let scan = scan_secrets(&text);
            if !scan.rules.contains(rule) {
                failures.push(format!(
                    "{parts:?}: expected {rule}, found {:?}",
                    scan.rules
                ));
            }
            if !scan.redacted.contains(REDACTED) {
                failures.push(format!("{parts:?}: not redacted"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn texts_about_credentials_are_not_secrets() {
        let failures = NOT_SECRET_CASES
            .iter()
            .filter_map(|text| {
                let scan = scan_secrets(text);
                (scan.found() || scan.redacted != *text)
                    .then(|| format!("{text:?}: reported {:?}", scan.rules))
            })
            .collect::<Vec<_>>();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn redaction_is_stable_when_repeated() {
        for (parts, _) in SECRET_CASES {
            let once = scan_secrets(&joined(parts));
            let twice = scan_secrets(&once.redacted);
            assert!(!twice.found(), "{parts:?}: {:?}", twice.rules);
            assert_eq!(twice.redacted, once.redacted);
        }
    }

    #[test]
    fn a_rejected_candidate_does_not_hide_a_later_secret() {
        let text = joined(&[
            "password: required for login; token: approximately 8k; password=",
            "hun",
            "ter2",
        ]);
        let scan = scan_secrets(&text);

        assert_eq!(scan.rules, ["keyword_assignment"]);
        assert!(
            scan.redacted
                .starts_with("password: required for login; token: approximately 8k; ")
        );
        assert!(!scan.redacted.contains(&joined(&["hun", "ter2"])));
    }

    #[test]
    fn rejection_names_the_rule_and_field_but_never_the_value() {
        let value = joined(&["ghp_", "A1b2C3d4E5f6G7h8I9j0"]);
        let error = sanitize_secret_field(&format!("deploy with {value}"), "content", false)
            .expect_err("secret must be rejected");
        let classified = error
            .downcast_ref::<crate::error::MnemarkError>()
            .expect("classified error");

        assert_eq!(classified.code().as_str(), "safety_violation");
        assert_eq!(
            classified.details(),
            Some(&json!({"field": "content", "rules": ["github_token"]}))
        );
        let message = error.to_string();
        assert!(message.contains("secret-like value detected in content (rule: github_token)"));
        assert!(!message.contains(&value));

        let redacted = sanitize_secret_field(&format!("deploy with {value}"), "content", true)
            .expect("explicit redaction");
        assert_eq!(redacted, "deploy with [REDACTED]");
    }

    #[test]
    fn quoted_redaction_keeps_the_key_and_valid_json() {
        let input = joined(&[
            "{\"api_key\": \"",
            "abc123",
            "def456\", \"note\": \"token: approximately 8k\"}",
        ]);
        let scan = scan_secrets(&input);
        let parsed: serde_json::Value =
            serde_json::from_str(&scan.redacted).expect("redacted JSON");

        assert_eq!(parsed["api_key"], REDACTED);
        assert_eq!(parsed["note"], "token: approximately 8k");
    }

    #[test]
    fn json_values_are_scanned_in_every_string_and_key() {
        let token = joined(&["ghp_", "A1b2C3d4E5f6G7h8I9j0"]);
        let assignment = joined(&["password=", "Zx81kQm2Lp"]);
        let value = json!({
            "path": "README.md",
            "line": 3,
            "notes": ["fine", {"deeper": format!("use {token}")}],
            assignment.clone(): true
        });

        let error = sanitize_secret_json(&value, "semantic edge source_spans", false)
            .expect_err("secrets must be rejected");
        let classified = error
            .downcast_ref::<crate::error::MnemarkError>()
            .expect("classified error");
        assert_eq!(
            classified.details(),
            // Rules appear in the order first found; object keys are visited
            // in sorted order.
            Some(&json!({
                "field": "semantic edge source_spans",
                "rules": ["github_token", "keyword_assignment"]
            }))
        );
        assert!(!error.to_string().contains(&token));

        let redacted =
            sanitize_secret_json(&value, "semantic edge source_spans", true).expect("redaction");
        let text = redacted.to_string();
        assert!(
            !text.contains(&token) && !text.contains("Zx81kQm2Lp"),
            "{text}"
        );
        assert_eq!(redacted["path"], "README.md");
        assert_eq!(redacted["line"], 3);
        assert_eq!(redacted["notes"][1]["deeper"], "use [REDACTED]");

        let clean = json!([{"path": "src/lib.rs", "note": "token: approximately 8k"}]);
        assert_eq!(
            sanitize_secret_json(&clean, "semantic edge source_spans", false).expect("clean"),
            clean
        );
    }

    #[test]
    fn ordinary_operational_text_is_not_redacted() {
        let text =
            "Run mem doctor, verify project:example/app, then inspect the release checklist.";
        assert_eq!(strip_secrets(text).expect("scan safe text"), text);
    }
}
