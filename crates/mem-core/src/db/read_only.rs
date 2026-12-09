use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, params};

/// Open an existing SQLite database for reading without creating files beside
/// it.
///
/// A reader of a WAL database needs `-wal` and `-shm` files next to the
/// database. When its directory is not writable, as on a read-only mount or
/// after `chmod a-w`, SQLite cannot create them, and the first read fails with
/// `SQLITE_CANTOPEN` or `SQLITE_READONLY_DIRECTORY`. For those two errors only,
/// the database is opened again as immutable, which reads the main file without
/// locks or a WAL. That is safe only when nothing writes the database while it
/// is read, as with a published snapshot, so a non-empty `-wal` file is refused:
/// an immutable reader would silently miss the changes it holds.
///
/// Any other failure of the probe read is left for the caller's first read to
/// report in its own context. Platforms other than Unix keep the plain open.
pub fn open_read_only_database(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, read_only_flags())
        .with_context(|| format!("open {} read-only", path.display()))?;
    #[cfg(unix)]
    {
        if let Err(probe) = read_user_version(&conn)
            && needs_immutable_read(&probe)
        {
            drop(conn);
            return immutable::open(path, &probe);
        }
    }
    Ok(conn)
}

/// Attach the existing database at `path` to `conn` as `schema`, for reading.
///
/// The attachment opens like `conn` itself. When the directory of `path` is not
/// writable and the database uses a WAL, it is attached again as an immutable
/// snapshot, under the same conditions and with the same refusal of unapplied
/// WAL changes as [`open_read_only_database`]. `schema` must be an SQL
/// identifier the caller owns, never input. `conn` must accept URI filenames,
/// as connections from `Connection::open` and this module do.
pub(crate) fn attach_read_only_database(
    conn: &Connection,
    path: &Path,
    schema: &str,
) -> Result<()> {
    let attach = |file: &str| {
        conn.execute(&format!("ATTACH DATABASE ?1 AS {schema}"), params![file])
            .map(|_| ())
    };
    match attach(&path.to_string_lossy()) {
        Ok(()) => Ok(()),
        #[cfg(unix)]
        Err(probe) if needs_immutable_read(&probe) => {
            immutable::refuse_unapplied_wal(path)?;
            attach(&immutable::uri(path)?).with_context(|| {
                format!(
                    "attach {} read-only: its directory is not writable ({probe}), \
                     and the immutable snapshot read also failed",
                    path.display()
                )
            })
        }
        Err(error) => Err(error).with_context(|| format!("attach {}", path.display())),
    }
}

fn read_only_flags() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI
}

fn read_user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// True only for the errors SQLite returns when a reader cannot create the WAL
/// side files because the directory is not writable.
fn needs_immutable_read(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.extended_code == rusqlite::ffi::SQLITE_CANTOPEN
                || failure.extended_code == rusqlite::ffi::SQLITE_READONLY_DIRECTORY
    )
}

#[cfg(unix)]
mod immutable {
    use std::fmt::Write as _;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};
    use rusqlite::Connection;

    use super::{read_only_flags, read_user_version};
    use crate::error;

    pub(super) fn open(path: &Path, probe: &rusqlite::Error) -> Result<Connection> {
        refuse_unapplied_wal(path)?;
        let uri = uri(path)?;
        Connection::open_with_flags(&uri, read_only_flags())
            .and_then(|conn| read_user_version(&conn).map(|_| conn))
            .with_context(|| {
                format!(
                    "open {} read-only: its directory is not writable ({probe}), \
                     and the immutable snapshot read also failed",
                    path.display()
                )
            })
    }

    pub(super) fn refuse_unapplied_wal(path: &Path) -> Result<()> {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let wal = PathBuf::from(wal);
        match fs::symlink_metadata(&wal) {
            Ok(metadata) if metadata.len() > 0 => Err(error::safety_violation(format!(
                "refusing to read {} as an immutable snapshot: its directory is not writable \
                 and {} holds committed changes that such a read would miss; copy the store \
                 while no mem process has it open, or restore write access",
                path.display(),
                wal.display()
            ))),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("inspect {}", wal.display())),
        }
    }

    /// Build a `file:` URI for an immutable read. Bytes outside the unreserved
    /// set are percent-encoded, so `?`, `#` and `%` in a path stay part of it.
    pub(super) fn uri(path: &Path) -> Result<String> {
        let absolute = std::path::absolute(path)
            .with_context(|| format!("resolve {} to an absolute path", path.display()))?;
        let mut uri = String::from("file://");
        for &byte in absolute.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
                uri.push(char::from(byte));
            } else {
                write!(uri, "%{byte:02X}").expect("writing to a String cannot fail");
            }
        }
        uri.push_str("?mode=ro&immutable=1");
        Ok(uri)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use rusqlite::Connection;

    use super::{
        attach_read_only_database, immutable, needs_immutable_read, open_read_only_database,
    };
    use crate::error::{ErrorCode, MnemarkError};

    /// Restores write access on drop, so a failed assertion still lets the
    /// temporary directory be removed.
    struct ReadOnlyDir<'a>(&'a Path);

    impl<'a> ReadOnlyDir<'a> {
        /// Returns `None` when permissions are not enforced, as for root.
        fn new(path: &'a Path) -> Option<Self> {
            fs::set_permissions(path, fs::Permissions::from_mode(0o500)).expect("chmod a-w");
            let guard = Self(path);
            let enforced = fs::write(path.join("write-probe"), b"").is_err();
            enforced.then_some(guard)
        }
    }

    impl Drop for ReadOnlyDir<'_> {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o700));
        }
    }

    fn wal_database(path: &Path) -> Connection {
        let conn = Connection::open(path).expect("create database");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA user_version = 7;
             CREATE TABLE facts (value TEXT);
             INSERT INTO facts VALUES ('kept');",
        )
        .expect("seed database");
        conn
    }

    fn count_facts(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM facts", [], |row| row.get(0))
            .expect("read facts")
    }

    #[test]
    fn uri_percent_encodes_reserved_and_non_ascii_bytes() {
        let uri = immutable::uri(Path::new("/stores/a b?c#d%e/記憶/memory.db")).expect("uri");
        assert_eq!(
            uri,
            "file:///stores/a%20b%3Fc%23d%25e/%E8%A8%98%E6%86%B6/memory.db?mode=ro&immutable=1"
        );
    }

    #[test]
    fn writable_directory_keeps_the_ordinary_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("memory.db");
        drop(wal_database(&path));

        let conn = open_read_only_database(&path).expect("open read-only");
        assert_eq!(count_facts(&conn), 1);
        assert!(conn.execute("INSERT INTO facts VALUES ('x')", []).is_err());
    }

    #[test]
    fn non_writable_directory_reads_a_checkpointed_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        fs::create_dir(&store).expect("store dir");
        let path = store.join("memory.db");
        drop(wal_database(&path));
        assert!(!store.join("memory.db-wal").exists());
        let Some(_read_only) = ReadOnlyDir::new(&store) else {
            return;
        };

        let plain = Connection::open_with_flags(&path, super::read_only_flags()).expect("open");
        let error = super::read_user_version(&plain).expect_err("WAL read needs side files");
        assert!(needs_immutable_read(&error), "unexpected error: {error:?}");

        let conn = open_read_only_database(&path).expect("immutable fallback");
        assert_eq!(count_facts(&conn), 1);
        let entries: Vec<_> = fs::read_dir(&store)
            .expect("list store")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("memory.db")]);
    }

    #[test]
    fn attaching_from_a_non_writable_directory_reads_a_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        fs::create_dir(&store).expect("store dir");
        let path = store.join("derived.db");
        drop(wal_database(&path));
        let main_path = dir.path().join("main.db");
        let Some(_read_only) = ReadOnlyDir::new(&store) else {
            return;
        };

        // A writable connection, as `Connection::open` makes, and a read-only
        // one, as `open_read_only_database` makes, both fall back.
        let writable = Connection::open(&main_path).expect("open main database");
        attach_read_only_database(&writable, &path, "derived").expect("attach");
        let facts: i64 = writable
            .query_row("SELECT count(*) FROM derived.facts", [], |row| row.get(0))
            .expect("read the attached facts");
        assert_eq!(facts, 1);
        assert!(
            writable
                .execute("INSERT INTO derived.facts VALUES ('x')", [])
                .is_err()
        );
        let read_only = open_read_only_database(&main_path).expect("open read-only");
        attach_read_only_database(&read_only, &path, "derived").expect("attach read-only");
        let entries: Vec<_> = fs::read_dir(&store)
            .expect("list store")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("derived.db")]);
    }

    #[test]
    fn non_writable_directory_refuses_unapplied_wal_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let live = dir.path().join("live.db");
        let writer = wal_database(&live);
        writer
            .execute("INSERT INTO facts VALUES ('only in the WAL')", [])
            .expect("write to WAL");

        let store = dir.path().join("store");
        fs::create_dir(&store).expect("store dir");
        let path = store.join("memory.db");
        fs::copy(&live, &path).expect("copy database");
        fs::copy(dir.path().join("live.db-wal"), store.join("memory.db-wal")).expect("copy WAL");
        drop(writer);
        let Some(_read_only) = ReadOnlyDir::new(&store) else {
            return;
        };

        let error = open_read_only_database(&path).expect_err("unapplied WAL must be refused");
        let code = error
            .downcast_ref::<MnemarkError>()
            .map(MnemarkError::code)
            .expect("typed error");
        assert_eq!(code, ErrorCode::SafetyViolation);
        assert!(format!("{error:#}").contains("memory.db-wal"));
    }
}
