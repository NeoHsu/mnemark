//! The actor of a connection: the coding agent on whose behalf it writes.
//!
//! A durable event, a changelog entry or a workflow run, records who wrote
//! it as well as how far to trust it. `source` is the trust: `agent` or
//! `manual`. The actor is the name of the program, such as `codex`. The
//! caller names the actor once per connection, and every event written
//! through that connection carries it, so no write path passes it along.

use super::*;

use crate::error;

/// The longest actor name.
pub const MAX_ACTOR_LEN: usize = 64;

/// Check `name` as an actor: 1 to [`MAX_ACTOR_LEN`] characters of lowercase
/// ASCII letters, digits, `.`, `_`, and `-`, the first a letter or a digit.
/// The name is stored in every event, shown in reports, and synced, so it
/// holds nothing that could be a secret or a terminal control.
pub fn validate_actor(name: &str) -> Result<()> {
    let starts_plain = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit());
    let plain = name
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-'));
    if name.len() > MAX_ACTOR_LEN || !starts_plain || !plain {
        return Err(error::usage(format!(
            "invalid actor name; use 1 to {MAX_ACTOR_LEN} lowercase letters, digits, `.`, `_`, \
             or `-`, starting with a letter or a digit, such as `codex`"
        )));
    }
    Ok(())
}

/// Name the actor of every event written through `conn` from now on, or
/// with `None` record no actor. The name lives in a temporary table of the
/// connection: it is never written to the store file.
pub fn set_session_actor(conn: &Connection, actor: Option<&str>) -> Result<()> {
    if let Some(actor) = actor {
        validate_actor(actor)?;
    }
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS mnemark_session_actor (name TEXT NOT NULL);
         DELETE FROM temp.mnemark_session_actor;",
    )?;
    if let Some(actor) = actor {
        conn.execute(
            "INSERT INTO temp.mnemark_session_actor (name) VALUES (?1)",
            params![actor],
        )?;
    }
    Ok(())
}

/// The actor that [`set_session_actor`] named for `conn`, if any.
pub fn session_actor(conn: &Connection) -> Result<Option<String>> {
    let named: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master
                       WHERE type = 'table' AND name = 'mnemark_session_actor')",
        [],
        |row| row.get(0),
    )?;
    if !named {
        return Ok(None);
    }
    conn.query_row(
        "SELECT name FROM temp.mnemark_session_actor LIMIT 1",
        [],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// An actor name read from another store, kept only when it is a valid one.
pub(crate) fn trusted_actor(name: Option<String>) -> Option<String> {
    name.filter(|name| validate_actor(name).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_names_are_short_plain_slugs() {
        for name in ["codex", "claude-code", "pi", "agent_2", "v1.2"] {
            validate_actor(name).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
        let long = "a".repeat(MAX_ACTOR_LEN + 1);
        for name in [
            "",
            "Codex",
            "-codex",
            "two words",
            "tab\tname",
            "naïve",
            long.as_str(),
        ] {
            assert!(validate_actor(name).is_err(), "{name:?} was accepted");
        }
        assert!(validate_actor(&"a".repeat(MAX_ACTOR_LEN)).is_ok());
    }

    #[test]
    fn a_connection_keeps_the_actor_it_was_given() {
        let conn = Connection::open_in_memory().expect("open");
        assert_eq!(session_actor(&conn).expect("actor"), None);

        set_session_actor(&conn, Some("codex")).expect("set");
        assert_eq!(
            session_actor(&conn).expect("actor").as_deref(),
            Some("codex")
        );
        set_session_actor(&conn, Some("pi")).expect("replace");
        assert_eq!(session_actor(&conn).expect("actor").as_deref(), Some("pi"));
        set_session_actor(&conn, None).expect("clear");
        assert_eq!(session_actor(&conn).expect("actor"), None);

        assert!(set_session_actor(&conn, Some("Not Valid")).is_err());
        assert_eq!(
            trusted_actor(Some("codex".to_string())).as_deref(),
            Some("codex")
        );
        assert_eq!(trusted_actor(Some("Not Valid".to_string())), None);
    }
}
