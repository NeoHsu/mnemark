use super::*;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command as ProcessCommand;

use mem_core::app::{LockMode, with_file_lock, with_store_lock};

const GITIGNORE_LINES: &[&str] = &[
    "index/",
    ".mem.lock",
    "memory.db-wal",
    "memory.db-shm",
    "memory.db.backup-*",
    ".bundle-replace-backup-*",
];

/// Git moves every store file byte for byte: a checksum covers each artifact
/// file, and Git for Windows turns LF into CRLF when it checks a file out
/// unless the repository says otherwise.
const GITATTRIBUTES_LINES: &[&str] = &["* -text"];

/// Files that sync merges by meaning when Git reports them conflicted.
const DATABASE_FILE: &str = "memory.db";
const MANIFEST_FILE: &str = "manifest.toml";

/// Sync model: git moves bytes, `mem merge` resolves meaning. A concurrent
/// remote change to memory.db always conflicts in git (binary file); the
/// conflict is resolved by keeping the local db and semantically merging the
/// remote copy through the same merge logic as `mem merge`. The merge base
/// commit holds the store as both machines last had it, so a memory that one
/// machine alone changed or removed since then takes that machine's state,
/// and only one that both changed ends up as an ambiguity record. A
/// conflicted manifest.toml, which two machines that each registered an
/// artifact produce, is merged entry by entry in the same way.
///
/// Locking: the store lock is held around each local step and released while
/// git talks to the remote, so a slow or unreachable remote never keeps other
/// sessions from writing. A lock of its own keeps two syncs from interleaving.
pub(crate) fn cmd_sync(app: &App, args: SyncArgs) -> Result<()> {
    validate_git_remote_name(&args.remote)?;
    if args
        .message
        .as_deref()
        .is_some_and(|message| message.len() > 10_000)
    {
        return Err(mem_core::error::usage(
            "sync commit message exceeds 10000 bytes",
        ));
    }
    app.require_schema()?;
    let root = &app.root;

    let toplevel = git_capture(root, &["rev-parse", "--show-toplevel"]).map_err(|_| {
        anyhow!(
            "store {} is not a git repository; run `git init` there, add a .gitignore for \
             index/ and lock/WAL files, then retry",
            root.display()
        )
    })?;
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
    let canonical_top =
        fs::canonicalize(toplevel.trim()).unwrap_or_else(|_| PathBuf::from(toplevel.trim()));
    if canonical_top != canonical_root {
        bail!(
            "store {} is inside the git repository {}, not its own repository; \
             `mem sync` refuses to commit unrelated files",
            root.display(),
            canonical_top.display()
        );
    }

    if args.dry_run {
        let branch = current_branch(root)?;
        let remote_configured = remote_is_configured(root, &args.remote);
        validate_sync_secrets(app)?;
        let dirty = git_capture(root, &["status", "--porcelain"])?;
        let dirty_files = dirty.lines().count();
        return print_json_pretty(&json!({
            "status": "dry_run",
            "root": root.display().to_string(),
            "branch": branch,
            "remote": args.remote,
            "remote_configured": remote_configured,
            "dirty_files": dirty_files
        }));
    }

    let sync_lock = git_capture(root, &["rev-parse", "--git-path", "mnemark-sync.lock"])?;
    let sync_lock = root.join(sync_lock.trim());
    with_file_lock(
        &sync_lock,
        LockMode::Exclusive,
        app.lock_timeout,
        "sync",
        || run_sync(app, &args),
    )
}

/// What the store held when the sync started, now committed.
struct LocalCheckpoint {
    branch: String,
    remote_configured: bool,
    committed: bool,
}

/// What integrating the fetched history did to the store.
struct Integration {
    remote_exists: bool,
    pulled: bool,
    committed: bool,
    merge_report: Value,
}

fn run_sync(app: &App, args: &SyncArgs) -> Result<()> {
    let root = &app.root;
    let local = with_store_lock(app, LockMode::Exclusive, || {
        let branch = current_branch(root)?;
        let remote_configured = remote_is_configured(root, &args.remote);
        let committed = commit_local_state(app, args)?;
        Ok(LocalCheckpoint {
            branch,
            remote_configured,
            committed,
        })
    })?;
    if !local.remote_configured {
        return print_json_pretty(&json!({
            "status": "local_only",
            "committed": local.committed,
            "detail": format!("no `{}` remote; add one to enable pull/push", args.remote)
        }));
    }

    // The store is unlocked while git waits on the remote.
    git_run(root, &["fetch", &args.remote])?;

    let integration = with_store_lock(app, LockMode::Exclusive, || {
        integrate_fetched(app, args, &local.branch)
    })?;

    let mut pushed = false;
    if args.push && !args.no_push {
        let push_args: Vec<&str> = if integration.remote_exists {
            vec!["push", &args.remote, &local.branch]
        } else {
            vec!["push", "-u", &args.remote, &local.branch]
        };
        git_run(root, &push_args)?;
        pushed = true;
    }

    print_json_pretty(&json!({
        "status": "synced",
        "branch": local.branch,
        "committed": local.committed || integration.committed,
        "pulled": integration.pulled,
        "merge": integration.merge_report,
        "pushed": pushed
    }))
}

/// Commits everything the store holds now, after checking that none of it
/// holds a secret. Returns whether there was anything to commit. Runs under
/// the store lock.
fn commit_local_state(app: &App, args: &SyncArgs) -> Result<bool> {
    let root = &app.root;
    validate_sync_secrets(app)?;
    // Fold any WAL content into memory.db before git sees it so the committed
    // file is whole.
    checkpoint_database(app, "before sync")?;
    ensure_lines(&root.join(".gitignore"), GITIGNORE_LINES)?;
    ensure_lines(&root.join(".gitattributes"), GITATTRIBUTES_LINES)?;

    git_run(root, &["add", "-A"])?;
    if git_ok(root, &["diff", "--cached", "--quiet"])? {
        return Ok(false);
    }
    let message = args
        .message
        .clone()
        .unwrap_or_else(|| format!("mem sync: {}", now()));
    git_run(root, &["commit", "-m", &message])?;
    Ok(true)
}

/// Brings the history the fetch found into the store. Runs under the store
/// lock.
fn integrate_fetched(app: &App, args: &SyncArgs, branch: &str) -> Result<Integration> {
    let root = &app.root;
    // Other sessions were free to write while the fetch ran. What they wrote
    // is committed first: git will not merge over an uncommitted memory.db.
    checkpoint_database(app, "before merging fetched changes")?;
    let mut committed = false;
    if !git_capture(root, &["status", "--porcelain"])?
        .trim()
        .is_empty()
    {
        committed = commit_local_state(app, args)?;
    }

    let pre_pull_head = git_capture(root, &["rev-parse", "--verify", "HEAD"])
        .ok()
        .map(|head| head.trim().to_string());
    let remote_ref = format!("{}/{}", args.remote, branch);
    let remote_exists = git_ok(root, &["rev-parse", "--verify", "--quiet", &remote_ref])?;

    let mut merge_report = Value::Null;
    let mut pulled = false;
    let head_exists = git_ok(root, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
    if remote_exists && !head_exists {
        // Empty local history: adopt the fetched branch as-is.
        git_run(root, &["merge", "--ff-only", &remote_ref])?;
        pulled = true;
    } else if remote_exists {
        let behind: usize = git_capture(
            root,
            &["rev-list", "--count", &format!("HEAD..{remote_ref}")],
        )?
        .trim()
        .parse()
        .unwrap_or(0);
        if behind > 0 {
            pulled = true;
            if !git_ok(root, &["merge", "--no-edit", &remote_ref])? {
                merge_report =
                    resolve_merge_conflicts(app, root, &remote_ref, args.redact_secrets)?;
            }
        }
    }

    if pulled {
        if let Err(error) = validate_pulled_store(app) {
            if let Some(head) = pre_pull_head.as_deref() {
                let _ = git_run(root, &["reset", "--hard", head]);
                fs::remove_file(root.join("memory.db-wal")).ok();
                fs::remove_file(root.join("memory.db-shm")).ok();
                fs::remove_dir_all(&app.index_path).ok();
                let _ = app
                    .conn()
                    .and_then(|conn| memory_index::rebuild(&conn, &app.index_path));
            }
            return Err(error).context("reject pulled store state; restored the pre-pull checkout");
        }
        checkpoint_database(app, "after rebuilding the pulled search index")?;
        git_run(root, &["add", "memory.db"])?;
        if !git_ok(root, &["diff", "--cached", "--quiet"])? {
            git_run(
                root,
                &["commit", "-m", "mem sync: refresh pulled index state"],
            )?;
            committed = true;
        }
    }

    Ok(Integration {
        remote_exists,
        pulled,
        committed,
        merge_report,
    })
}

/// The checked-out branch; `symbolic-ref` also answers on a freshly
/// initialized repository with no commits.
fn current_branch(root: &Path) -> Result<String> {
    Ok(git_capture(root, &["symbolic-ref", "--short", "HEAD"])?
        .trim()
        .to_string())
}

fn remote_is_configured(root: &Path, remote: &str) -> bool {
    git_capture(root, &["remote", "get-url", remote]).is_ok()
}

/// Finish a merge that Git stopped on. Sync resolves a conflict in
/// `memory.db` and in `manifest.toml`; a conflict in any other file, such as
/// an artifact that both machines changed, aborts the merge.
fn resolve_merge_conflicts(
    app: &App,
    root: &Path,
    remote_ref: &str,
    allow_secret_redaction: bool,
) -> Result<Value> {
    let conflicted = git_capture(root, &["diff", "--name-only", "--diff-filter=U"])?;
    let files: Vec<&str> = conflicted.lines().filter(|line| !line.is_empty()).collect();
    let unresolvable: Vec<&str> = files
        .iter()
        .copied()
        .filter(|file| !matches!(*file, DATABASE_FILE | MANIFEST_FILE))
        .collect();
    if !unresolvable.is_empty() {
        git_run(root, &["merge", "--abort"])?;
        bail!(
            "merge conflicts that sync does not resolve ({}); both stores changed them. \
             Resolve them manually in {} and rerun",
            unresolvable.join(", "),
            root.display()
        );
    }
    if files.is_empty() {
        git_run(root, &["merge", "--abort"])?;
        bail!(
            "merge failed without conflicted files; resolve manually in {}",
            root.display()
        );
    }

    let base_commit = merge_base_commit(root, remote_ref);
    let merged = (|| -> std::result::Result<Value, (&'static str, anyhow::Error)> {
        // The manifest comes first: the database merge reads it to resolve
        // semantic edges that end at an artifact.
        let manifest = if files.contains(&MANIFEST_FILE) {
            Some(
                merge_conflicted_manifest(root, remote_ref, base_commit.as_deref().ok())
                    .map_err(|error| ("artifact manifest merge", error))?,
            )
        } else {
            None
        };
        let mut report = if files.contains(&DATABASE_FILE) {
            merge_conflicted_database(
                app,
                root,
                remote_ref,
                base_commit.as_deref(),
                allow_secret_redaction,
            )
            .map_err(|error| ("semantic database merge", error))?
        } else {
            json!({"status": "merged"})
        };
        if let Some(manifest) = manifest {
            report["artifact_manifest"] = manifest;
        }
        Ok(report)
    })();
    let report = match merged {
        Ok(report) => report,
        Err((step, error)) => {
            if let Err(abort_error) = git_run(root, &["merge", "--abort"]) {
                return Err(error).context(format!(
                    "{step} failed and git merge abort also failed: {abort_error:#}"
                ));
            }
            return Err(error).context(format!("{step} failed; git merge was aborted"));
        }
    };
    checkpoint_database(app, "after semantic conflict merge")?;

    git_run(root, &["add", "-A"])?;
    git_run(root, &["commit", "--no-edit"])?;
    Ok(report)
}

/// The one commit that `HEAD` and `remote_ref` both descend from, or why
/// there is none to compare with.
fn merge_base_commit(root: &Path, remote_ref: &str) -> std::result::Result<String, String> {
    let output = git_capture(root, &["merge-base", "--all", "HEAD", remote_ref])
        .map_err(|_| "the two histories share no commit".to_string())?;
    let commits: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    match commits.as_slice() {
        [commit] => Ok(commit.to_string()),
        [] => Err("the two histories share no commit".to_string()),
        _ => Err("the two histories share more than one merge base".to_string()),
    }
}

/// The bytes of `file` as `revision` holds it, or `None` when it holds none.
fn file_at_revision(root: &Path, revision: &str, file: &str) -> Result<Option<Vec<u8>>> {
    let object = format!("{revision}:{file}");
    if !git_ok(root, &["cat-file", "-e", &object])? {
        return Ok(None);
    }
    git_capture_bytes(root, &["show", &object]).map(Some)
}

/// Keep the local `memory.db` and merge the fetched one into it, with the
/// merge base's `memory.db` to tell which side changed what. Without a
/// usable base the merge treats every difference as a conflict, and the
/// report says why under `merge_base_unavailable`.
fn merge_conflicted_database(
    app: &App,
    root: &Path,
    remote_ref: &str,
    base_commit: std::result::Result<&str, &String>,
    allow_secret_redaction: bool,
) -> Result<Value> {
    let base = base_commit
        .map_err(Clone::clone)
        .and_then(|commit| merge_base_store(root, commit));

    let theirs_path = root.join(".mem-sync-theirs.db");
    let theirs_bytes =
        git_capture_bytes(root, &["show", &format!("{remote_ref}:{DATABASE_FILE}")])?;
    atomic_write(&theirs_path, &theirs_bytes).context("write remote memory.db snapshot")?;
    git_run(root, &["checkout", "--ours", DATABASE_FILE])?;
    git_run(root, &["add", DATABASE_FILE])?;

    let report = merge_database(
        app,
        &theirs_path,
        base.as_ref().ok(),
        false,
        allow_secret_redaction,
    );
    remove_temporary_database(&theirs_path);
    let mut report = report?;
    if let Err(reason) = base {
        report["merge_base_unavailable"] = json!(reason);
    }
    Ok(report)
}

/// The store as the merge base commit holds it, or why it cannot be read.
fn merge_base_store(
    root: &Path,
    commit: &str,
) -> std::result::Result<mem_core::merge::MergeBase, String> {
    let describe = |error: anyhow::Error| format!("{error:#}");
    let Some(bytes) = file_at_revision(root, commit, DATABASE_FILE).map_err(describe)? else {
        return Err("the merge base commit holds no memory.db".to_string());
    };
    let path = root.join(".mem-sync-base.db");
    atomic_write(&path, &bytes)
        .context("write merge base memory.db snapshot")
        .map_err(describe)?;
    let base = mem_core::merge::open_merge_base(&path).map_err(describe);
    remove_temporary_database(&path);
    base
}

/// Merge the manifests of both sides entry by entry and stage the result.
/// The files the entries name are Git's to merge: two machines that each
/// registered an artifact added different files.
fn merge_conflicted_manifest(
    root: &Path,
    remote_ref: &str,
    base_commit: Option<&str>,
) -> Result<Value> {
    use mem_core::artifact::ArtifactManifest;

    let manifest_at = |revision: &str| -> Result<Option<ArtifactManifest>> {
        let Some(bytes) = file_at_revision(root, revision, MANIFEST_FILE)? else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes)
            .with_context(|| format!("{MANIFEST_FILE} at {revision} is not UTF-8"))?;
        ArtifactManifest::parse(&text, &format!("{MANIFEST_FILE} at {revision}")).map(Some)
    };
    let ours = manifest_at("HEAD")?.unwrap_or_else(ArtifactManifest::empty);
    let theirs = manifest_at(remote_ref)?.unwrap_or_else(ArtifactManifest::empty);
    // A base manifest that does not parse decides nothing: the merge then
    // keeps what either side registered.
    let base = base_commit.and_then(|commit| manifest_at(commit).ok().flatten());

    let (merged, changes) =
        ArtifactManifest::merge(base.as_ref(), &ours, &theirs).map_err(|conflicts| {
            mem_core::error::conflict(format!(
                "both stores registered or changed these artifacts differently: {}. \
                 Make them agree on one machine with `mem artifact`, sync it, and rerun",
                conflicts.join(", ")
            ))
        })?;
    merged.save(root)?;
    git_run(root, &["add", MANIFEST_FILE])?;
    Ok(serde_json::to_value(changes)?)
}

fn remove_temporary_database(path: &Path) {
    fs::remove_file(path).ok();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        fs::remove_file(PathBuf::from(sidecar)).ok();
    }
}

fn validate_git_remote_name(remote: &str) -> Result<()> {
    if remote.is_empty()
        || remote.len() > 128
        || remote.starts_with('-')
        || !remote
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(mem_core::error::usage(format!(
            "invalid git remote name: {remote:?}"
        )));
    }
    Ok(())
}

fn validate_pulled_store(app: &App) -> Result<()> {
    app.require_schema()?;
    let conn = app.read_conn()?;
    let quick_check: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if quick_check != "ok" {
        bail!("pulled memory.db failed SQLite quick_check: {quick_check}");
    }
    mem_core::db::validate_store_schema_objects(&conn)?;
    drop(conn);
    // A text merge of two manifests can leave one that no command can read.
    mem_core::artifact::ArtifactManifest::load(&app.root)
        .context("pulled manifest.toml is not a valid artifact manifest")?;
    validate_sync_secrets(app)?;
    memory_index::refresh(&app.conn()?, &app.index_path)
        .context("rebuild the search index after the pull")?;
    Ok(())
}

fn validate_sync_secrets(app: &App) -> Result<()> {
    let conn = app.read_conn()?;
    mem_core::db::validate_store_secrets(&conn)?;
    drop(conn);
    validate_sync_worktree(&app.root, &app.root)
}

fn validate_sync_worktree(root: &Path, current: &Path) -> Result<()> {
    for entry in fs::read_dir(current)? {
        let path = entry?.path();
        let relative = path.strip_prefix(root)?;
        let first = relative.components().next();
        if current == root {
            if first.is_some_and(|component| {
                component
                    .as_os_str()
                    .to_string_lossy()
                    .starts_with(".bundle-replace-backup-")
            }) {
                bail!(
                    "stale bundle replacement backup found at {}; inspect and remove it only after confirming the active store is healthy",
                    path.display()
                );
            }
            if first.is_some_and(|component| {
                let name = component.as_os_str().to_string_lossy();
                name == ".git"
                    || name == "index"
                    || name == ".mem.lock"
                    || name == "memory.db"
                    || name.starts_with("memory.db-")
                    || name.starts_with("memory.db.backup-")
            }) {
                continue;
            }
        }
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            bail!("refusing to sync worktree symlink: {}", path.display());
        }
        if metadata.is_dir() {
            validate_sync_worktree(root, &path)?;
        } else if metadata.is_file() {
            validate_sync_file(&path)?;
        } else {
            bail!(
                "refusing to sync non-regular worktree entry: {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn validate_sync_file(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("refusing to sync non-regular file: {}", path.display());
    }
    sanitize_secret_file(path, &format!("sync file {}", path.display()), false)?;
    let bytes = fs::read(path)?;
    std::str::from_utf8(&bytes).with_context(|| {
        format!(
            "refusing to sync non-UTF-8 file {}; binary files cannot be secret-scanned safely",
            path.display()
        )
    })?;
    Ok(())
}

fn checkpoint_database(app: &App, context: &str) -> Result<()> {
    let checkpoint = app.conn()?;
    let (busy, wal_frames, checkpointed_frames): (i64, i64, i64) =
        checkpoint.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    if busy != 0 || wal_frames != checkpointed_frames {
        return Err(mem_core::error::busy(
            format!(
                "cannot checkpoint memory.db safely {context}: busy={busy}, \
                 wal_frames={wal_frames}, checkpointed_frames={checkpointed_frames}; another \
                 process is still reading or writing the store. Retry after it exits"
            ),
            json!({
                "wal_frames": wal_frames,
                "checkpointed_frames": checkpointed_frames
            }),
        ));
    }
    Ok(())
}

/// Appends to the Git settings file at `path` each of `lines` that it lacks,
/// and keeps what the file already holds.
fn ensure_lines(path: &Path, lines: &[&str]) -> Result<()> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut updated = existing.clone();
    for line in lines {
        if !existing.lines().any(|current| current.trim() == *line) {
            if !updated.is_empty() && !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push_str(line);
            updated.push('\n');
        }
    }
    if updated != existing {
        atomic_write(path, updated.as_bytes())
            .with_context(|| format!("update store {}", path.display()))?;
    }
    Ok(())
}

fn git_command(root: &Path, args: &[&str]) -> ProcessCommand {
    let mut hooks_path = OsString::from("core.hooksPath=");
    hooks_path.push(root.join(".git/mnemark-disabled-hooks"));
    let mut command = ProcessCommand::new("git");
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .arg("-c")
        .arg(hooks_path)
        .arg("-c")
        .arg("commit.gpgSign=false")
        .arg("-c")
        .arg("tag.gpgSign=false")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-C")
        .arg(root)
        .args(args);
    command
}

fn git_run(root: &Path, args: &[&str]) -> Result<()> {
    let output = git_command(root, args).output().context("run git")?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn git_ok(root: &Path, args: &[&str]) -> Result<bool> {
    let output = git_command(root, args).output().context("run git")?;
    Ok(output.status.success())
}

fn git_capture(root: &Path, args: &[&str]) -> Result<String> {
    let output = git_command(root, args).output().context("run git")?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn git_capture_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_command(root, args).output().context("run git")?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}
