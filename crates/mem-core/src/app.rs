use std::env;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use fs2::FileExt;
use rusqlite::Connection;
use uuid::Uuid;

use crate::config::{Config, expand_home};
use crate::db::{
    ensure_store_id, install_revision_tracking, migrate_schema, open_read_only_database,
    schema_compatibility_required, supported_schema_version, validate_store_schema_objects,
};
use crate::error;

const MEMORY_SCHEMA: &str = include_str!("../../../schema/memory-schema.sql");

/// Previews the migration that a store with an older schema, or one that
/// needs a compatibility repair, requires before this binary reads it.
const MIGRATION_PREVIEW: &str = "mem migrate --dry-run";

/// Details for a failure that keeps a store from being read: what to do, and
/// the command that starts it when one does. Every such fix changes the
/// store, the configuration that selects it, or the binary, so it waits for
/// the user's approval.
fn store_fix(
    recommended_action: impl Into<String>,
    update_command: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "recommended_action": recommended_action.into(),
        "update_command": update_command,
        "requires_approval": true,
    })
}

/// The error for a store whose schema is newer than this binary reads.
/// Nothing migrates a store back, so only a newer `mem` can read it.
pub fn newer_schema_error(actual: i64, supported: i64) -> anyhow::Error {
    error::compatibility_with_details(
        format!(
            "store schema v{actual} is newer than the v{supported} that this mem reads; \
             upgrade mem to the release that wrote the store"
        ),
        store_fix(
            format!(
                "upgrade mem, with the installer that manages it, to a release that reads \
                 schema v{actual}; if it is already upgraded, restart the agent so that PATH \
                 resolves the new binary"
            ),
            None,
        ),
    )
}

/// The error for a store that `mem migrate` must update before this binary
/// reads it. A store that syncs through Git reaches every machine that syncs
/// it, and an older release rejects the migrated schema.
fn migration_required(message: String) -> anyhow::Error {
    error::compatibility_with_details(
        message,
        store_fix(
            "back up the store, preview the migration with `mem migrate --dry-run`, and run \
             `mem migrate` once the user approves its plan. If the store syncs through Git, \
             upgrade mem on every machine that syncs it first, and migrate each one before it \
             next runs `mem sync`",
            Some(MIGRATION_PREVIEW),
        ),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreSource {
    CliOverride,
    Environment,
    UserConfig,
    Default,
}

impl StoreSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CliOverride => "cli",
            Self::Environment => "environment",
            Self::UserConfig => "user_config",
            Self::Default => "default",
        }
    }
}

/// How long a command waits for a lock another process holds before it gives
/// up with a `busy` error.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// Held together with other shared holders; excludes exclusive ones.
    Shared,
    /// Held alone.
    Exclusive,
}

#[derive(Debug)]
pub struct App {
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub index_path: PathBuf,
    pub config: Config,
    pub store_source: StoreSource,
    /// Longest wait for a lock another process holds.
    pub lock_timeout: Duration,
    /// The coding agent on whose behalf this process writes, recorded with
    /// each changelog entry and workflow run. A name that is not a valid
    /// actor fails the commands that write, and no others.
    pub actor: Option<String>,
}

impl App {
    pub fn discover() -> Result<Self> {
        Self::discover_with_home(None)
    }

    pub fn discover_with_home(home: Option<&str>) -> Result<Self> {
        Self::discover_runtime_with_home(home)
    }

    /// Discover the runtime store only: `--home`, `MNEMARK_HOME`, user config,
    /// then `~/.mnemark`. Skips current-directory and executable-adjacent
    /// schema detection so runtime-facing commands (prime, doctor, sync)
    /// never mistake a source checkout for the active store.
    pub fn discover_runtime_with_home(home: Option<&str>) -> Result<Self> {
        let user_config = Config::load_user()?;
        let (root, store_source) = runtime_root(home, &user_config);
        let config = Config::merged_for_root(&root, &user_config)?;
        Ok(Self {
            db_path: database_path(&root),
            index_path: derived_state_dir(&root).join("search"),
            root,
            config,
            store_source,
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            actor: None,
        })
    }

    /// Whether a store database exists at the root that
    /// `discover_runtime_with_home` resolves for `home`. Reads neither the
    /// store nor its configuration, and fails as discovery does when the
    /// user configuration cannot be read.
    pub fn runtime_store_exists(home: Option<&str>) -> Result<bool> {
        let (root, _) = runtime_root(home, &Config::load_user()?);
        Ok(database_path(&root).exists())
    }

    pub fn init(&self) -> Result<()> {
        let existing_store = validate_database_path(&self.db_path)?;
        if existing_store {
            self.require_schema()?;
        } else {
            fs::create_dir_all(&self.root).context("create app root")?;
            let conn = Connection::open(&self.db_path)
                .with_context(|| format!("create {}", self.db_path.display()))?;
            conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
            conn.execute_batch(MEMORY_SCHEMA)
                .context("apply database schema")?;
            conn.pragma_update(None, "user_version", supported_schema_version())?;
            ensure_store_id(&conn)?;
            install_revision_tracking(&conn)?;
        }
        harden_store_permissions(&self.root, &self.db_path)?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.read_conn()?;
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .context("read database schema version")
    }

    /// The error for a root that holds no store. An agent's environment can
    /// resolve a different root than the user's shell, where `mem init` would
    /// start a second, empty store, so the fix checks the root first.
    fn store_not_found(&self) -> anyhow::Error {
        error::not_found_with_details(
            format!(
                "no memory store at {}; run `mem config show` to check which root mem \
                 resolved and why, and run `mem init` only if that root is the intended one",
                self.root.display()
            ),
            store_fix(
                "run `mem config show` to see the store root that mem resolved and the \
                 setting that selected it. If it is not the root the user expects, as when \
                 the agent's environment differs from the user's shell, correct that setting \
                 instead of creating a store. Run `mem init` only when that root is the \
                 intended one and holds no store yet",
                None,
            ),
        )
    }

    /// Fails unless the store exists and this binary reads its schema as it
    /// is. Each failure names its cause and its fix, in the message and in
    /// the error's details, and changes nothing.
    pub fn require_schema(&self) -> Result<()> {
        if !self.db_path.exists() {
            return Err(self.store_not_found());
        }
        let actual = self.schema_version()?;
        let supported = supported_schema_version();
        if actual < supported {
            return Err(migration_required(format!(
                "store schema v{actual} is older than the v{supported} that this mem reads; \
                 back up the store, then run `mem migrate --dry-run` and `mem migrate`. If \
                 the store syncs through Git, upgrade mem on every machine that syncs it first"
            )));
        }
        if actual > supported {
            return Err(newer_schema_error(actual, supported));
        }
        let conn = self.read_conn()?;
        let has_store_id: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM metadata WHERE key = 'store_id' AND value <> '')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !has_store_id {
            return Err(migration_required(
                "store identity metadata is missing; back up the store, then run \
                 `mem migrate --dry-run` and `mem migrate` to repair it"
                    .to_string(),
            ));
        }
        if schema_compatibility_required(&conn)? {
            return Err(migration_required(format!(
                "store schema v{actual} needs a compatibility repair before this mem reads \
                 it; back up the store, then run `mem migrate --dry-run` and `mem migrate`"
            )));
        }
        validate_store_schema_objects(&conn)
            .context("store contains unexpected schema objects; restore a trusted backup")?;
        Ok(())
    }

    pub fn migrate(&self) -> Result<Option<PathBuf>> {
        if !self.db_path.exists() {
            return Err(self.store_not_found());
        }
        let current = self.schema_version()?;
        let supported = supported_schema_version();
        if current > supported {
            return Err(newer_schema_error(current, supported));
        }
        if current == supported {
            let conn = self.read_conn()?;
            if !schema_compatibility_required(&conn)? {
                validate_store_schema_objects(&conn).context(
                    "store contains unexpected schema objects; restore a trusted backup",
                )?;
                drop(conn);
                harden_store_permissions(&self.root, &self.db_path)?;
                return Ok(None);
            }
        }

        let stamp = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%SZ");
        let backup = self.root.join(format!(
            "memory.db.backup-{stamp}-{}",
            Uuid::new_v4().simple()
        ));
        let backup_result = (|| -> Result<String> {
            let source = self.read_conn()?;
            let mut destination = Connection::open(&backup)
                .with_context(|| format!("create migration backup {}", backup.display()))?;
            rusqlite::backup::Backup::new(&source, &mut destination)?
                .run_to_completion(128, Duration::from_millis(10), None)
                .context("create consistent SQLite migration backup")?;
            destination
                .query_row("PRAGMA quick_check", [], |row| row.get(0))
                .map_err(Into::into)
        })();
        let backup_check = match backup_result {
            Ok(check) => check,
            Err(error) => {
                fs::remove_file(&backup).ok();
                return Err(error);
            }
        };
        if backup_check != "ok" {
            fs::remove_file(&backup).ok();
            return Err(error::integrity(format!(
                "migration backup failed SQLite quick_check: {backup_check}"
            )));
        }
        harden_file_permissions(&backup)?;

        let conn = self.conn_unchecked()?;
        conn.execute_batch("BEGIN IMMEDIATE TRANSACTION;")?;
        if let Err(error) = migrate_schema(&conn) {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(error).context("migrate database; original backup preserved");
        }
        let validation = (|| -> Result<()> {
            if schema_compatibility_required(&conn)? {
                return Err(error::compatibility(
                    "compatibility invariants are still missing after migration",
                ));
            }
            validate_store_schema_objects(&conn)?;
            Ok(())
        })();
        if let Err(error) = validation {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(error).context("validate migrated schema; original backup preserved");
        }
        if let Err(error) = conn.execute_batch("COMMIT;") {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(error).context("commit database migration");
        }
        let quick_check: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if quick_check != "ok" {
            return Err(error::integrity(format!(
                "database migration completed but quick_check returned {quick_check:?}; \
                 stop using the store and restore {}",
                backup.display()
            )));
        }
        if schema_compatibility_required(&conn)? {
            return Err(error::compatibility(format!(
                "database migration completed but compatibility invariants are still missing; \
                 stop using the store and restore {}",
                backup.display()
            )));
        }
        validate_store_schema_objects(&conn).with_context(|| {
            format!(
                "database migration completed with unexpected schema objects; restore {}",
                backup.display()
            )
        })?;
        // Dropped tables leave free pages behind; give the space back so the
        // file that git and bundles carry shrinks with them.
        conn.execute_batch("VACUUM;")
            .context("compact the migrated database")?;
        drop(conn);
        remove_legacy_index_layout(&self.root)?;
        harden_store_permissions(&self.root, &self.db_path)?;
        Ok(Some(backup))
    }

    pub fn read_conn(&self) -> Result<Connection> {
        if !validate_database_path(&self.db_path)? {
            return Err(self.store_not_found());
        }
        let conn = open_read_only_database(&self.db_path)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Ok(conn)
    }

    pub fn conn(&self) -> Result<Connection> {
        self.require_schema()?;
        self.conn_unchecked()
    }

    pub fn harden_permissions(&self) -> Result<()> {
        harden_store_permissions(&self.root, &self.db_path)
    }

    fn conn_unchecked(&self) -> Result<Connection> {
        validate_database_path(&self.db_path)?;
        let conn = Connection::open(&self.db_path)
            .with_context(|| format!("open {}", self.db_path.display()))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        if let Some(actor) = self.actor.as_deref() {
            crate::db::set_session_actor(&conn, Some(actor))?;
        }
        Ok(conn)
    }
}

/// Runs `f` while holding the store lock in `mode`.
///
/// Every command that writes the store holds the lock exclusively, so two
/// writers never interleave. A lock that another process still holds after
/// `app.lock_timeout` fails with a `busy` error instead of waiting forever;
/// `f` has not run then.
pub fn with_store_lock<T>(app: &App, mode: LockMode, f: impl FnOnce() -> Result<T>) -> Result<T> {
    fs::create_dir_all(&app.root)?;
    harden_directory_permissions(&app.root)?;
    let lock_path = app.root.join(".mem.lock");
    with_file_lock(&lock_path, mode, app.lock_timeout, "the store", || {
        if mode == LockMode::Exclusive && app.db_path.exists() {
            harden_file_permissions(&app.db_path)?;
        }
        f()
    })
}

/// Runs `f` while holding an advisory lock on the file at `path`, created
/// when missing. `subject` names what the lock protects in the `busy` error
/// that is returned when the lock is still held elsewhere after `timeout`.
pub fn with_file_lock<T>(
    path: &Path,
    mode: LockMode,
    timeout: Duration,
    subject: &str,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && (metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err(error::safety_violation(format!(
            "refusing unsafe lock path: {}",
            path.display()
        )));
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("open lock file {}", path.display()))?;
    harden_file_permissions(path)?;
    let gave_up_after =
        acquire(&lock, mode, timeout).with_context(|| format!("lock {}", path.display()))?;
    if let Some(waited) = gave_up_after {
        return Err(error::busy(
            format!(
                "another mem process holds the lock on {subject} ({}); gave up after {:.1}s. \
                 Retry the command, or wait longer with --lock-timeout",
                path.display(),
                waited.as_secs_f64()
            ),
            serde_json::json!({
                "lock": path.display().to_string(),
                "waited_ms": u64::try_from(waited.as_millis()).unwrap_or(u64::MAX)
            }),
        ));
    }
    // Closing the file releases the lock, also when `f` panics.
    let result = f();
    drop(lock);
    result
}

/// Takes the lock, trying again until `timeout` has passed. Returns how long
/// it waited when the lock was still held elsewhere at that point, and `None`
/// once the lock is taken.
fn acquire(lock: &File, mode: LockMode, timeout: Duration) -> std::io::Result<Option<Duration>> {
    let started = Instant::now();
    let mut pause = Duration::from_millis(5);
    loop {
        let attempt = match mode {
            LockMode::Shared => FileExt::try_lock_shared(lock),
            LockMode::Exclusive => FileExt::try_lock_exclusive(lock),
        };
        match attempt {
            Ok(()) => return Ok(None),
            Err(error) if lock_is_held_elsewhere(&error) => {
                let waited = started.elapsed();
                if waited >= timeout {
                    return Ok(Some(waited));
                }
                thread::sleep(pause.min(timeout - waited));
                pause = (pause * 2).min(Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }
}

fn lock_is_held_elsewhere(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

fn validate_database_path(path: &std::path::Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err(
            error::safety_violation(format!("refusing unsafe database path: {}", path.display())),
        ),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The directory of derived state: the search index and the graph
/// projection. Everything in it is rebuilt from the store when missing, and
/// neither `git` nor bundles carry it.
pub fn derived_state_dir(root: &Path) -> PathBuf {
    root.join("index")
}

/// Remove a search index in the layout before schema v6, which kept Tantivy
/// files directly in `index/`. The index is rebuilt in `index/search/`.
fn remove_legacy_index_layout(root: &Path) -> Result<()> {
    let dir = derived_state_dir(root);
    let Ok(metadata) = fs::symlink_metadata(&dir) else {
        return Ok(());
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error::safety_violation(format!(
            "refusing unsafe derived state path: {}",
            dir.display()
        )));
    }
    let legacy = ["meta.json", ".managed.json", ".mnemark-index-version"]
        .iter()
        .any(|name| dir.join(name).exists());
    if legacy {
        fs::remove_dir_all(&dir)
            .with_context(|| format!("remove the legacy search index {}", dir.display()))?;
    }
    Ok(())
}

fn harden_store_permissions(root: &std::path::Path, db: &std::path::Path) -> Result<()> {
    harden_directory_permissions(root)?;
    harden_file_permissions(db)
}

#[cfg(unix)]
fn harden_directory_permissions(path: &std::path::Path) -> Result<()> {
    restrict_permissions(path, 0o700)
}

#[cfg(not(unix))]
fn harden_directory_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn harden_file_permissions(path: &std::path::Path) -> Result<()> {
    restrict_permissions(path, 0o600)
}

/// Remove every permission outside `allowed` without adding any. Group and
/// other access goes away, while a store its owner made read-only stays
/// read-only instead of becoming writable again before a write fails.
#[cfg(unix)]
fn restrict_permissions(path: &std::path::Path, allowed: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(path)
        .with_context(|| format!("read permissions of {}", path.display()))?
        .permissions()
        .mode()
        & 0o7777;
    let restricted = mode & allowed;
    if restricted != mode {
        fs::set_permissions(path, fs::Permissions::from_mode(restricted))
            .with_context(|| format!("set permissions on {}", path.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn harden_file_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

fn runtime_root(home: Option<&str>, user_config: &Config) -> (PathBuf, StoreSource) {
    match home {
        Some(home) => (expand_home(home), StoreSource::CliOverride),
        None => default_root(user_config),
    }
}

fn database_path(root: &Path) -> PathBuf {
    root.join("memory.db")
}

fn default_root(config: &Config) -> (PathBuf, StoreSource) {
    if let Ok(path) = env::var("MNEMARK_HOME") {
        return (expand_home(&path), StoreSource::Environment);
    }
    if let Some(path) = config.knowledge_home_path() {
        return (path, StoreSource::UserConfig);
    }
    (expand_home("~/.mnemark"), StoreSource::Default)
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::{harden_directory_permissions, harden_file_permissions};

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o7777
    }

    fn hardened(path: &Path, before: u32, harden: fn(&Path) -> anyhow::Result<()>) -> u32 {
        fs::set_permissions(path, Permissions::from_mode(before)).expect("set mode");
        harden(path).expect("harden");
        mode(path)
    }

    #[test]
    fn hardening_removes_shared_access_without_adding_any() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("store");
        fs::create_dir(&store).expect("store dir");
        let db = store.join("memory.db");
        fs::write(&db, b"").expect("db file");

        assert_eq!(hardened(&db, 0o644, harden_file_permissions), 0o600);
        assert_eq!(hardened(&db, 0o744, harden_file_permissions), 0o600);
        assert_eq!(hardened(&db, 0o444, harden_file_permissions), 0o400);

        let shared = hardened(&store, 0o2755, harden_directory_permissions);
        let read_only = hardened(&store, 0o555, harden_directory_permissions);
        fs::set_permissions(&store, Permissions::from_mode(0o700)).expect("restore");
        assert_eq!(shared, 0o700);
        assert_eq!(read_only, 0o500);
    }
}
