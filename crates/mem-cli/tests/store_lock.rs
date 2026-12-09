use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::support::TestRuntimeStore;

fn save_args<'a>(name: &'a str, content: &'a str) -> [&'a str; 8] {
    [
        "save",
        "--type",
        "feedback",
        "--name",
        name,
        "--content",
        content,
        "--force",
    ]
}

/// The store's lock file, opened the way another process would.
fn lock_file(store: &TestRuntimeStore) -> File {
    File::options()
        .read(true)
        .write(true)
        .open(store.home().join(".mem.lock"))
        .expect("open the store lock file")
}

fn json_error(output: &Output) -> Value {
    let stderr = String::from_utf8_lossy(&output.stderr);
    serde_json::from_str(stderr.trim())
        .unwrap_or_else(|error| panic!("stderr is not one JSON error ({error}): {stderr}"))
}

fn names(store: &TestRuntimeStore) -> Vec<String> {
    let rows: Value = serde_json::from_str(&store.run(&["query", "--no-touch", "--scope", "all"]))
        .expect("query json");
    let mut names = rows
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["name"].as_str().expect("name").to_string())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn a_held_store_lock_fails_writers_with_a_retryable_busy_error() {
    let store = TestRuntimeStore::new("lock-busy");
    store.run(&["init"]);
    store.run(&save_args("kept_rule", "prefer small reviewable changes"));

    let lock = lock_file(&store);
    lock.lock().expect("hold the store lock");

    let started = Instant::now();
    let mut blocked = vec!["--json-errors", "--lock-timeout", "0"];
    blocked.extend(save_args("blocked_rule", "this write never starts"));
    let output = store.command(&blocked).output().expect("run mem");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(output.status.code(), Some(75));
    assert!(output.stdout.is_empty());
    let error = json_error(&output);
    assert_eq!(error["status"], "error");
    assert_eq!(error["code"], "busy");
    assert_eq!(error["exit_code"], 75);
    assert_eq!(error["retryable"], true);
    assert!(
        error["details"]["lock"]
            .as_str()
            .expect("lock path")
            .ends_with(".mem.lock"),
        "{error}"
    );
    assert!(error["details"]["waited_ms"].is_u64(), "{error}");
    assert!(
        error["message"]
            .as_str()
            .expect("message")
            .contains("another mem process holds the lock on the store"),
        "{error}"
    );

    // Reads take no lock, so a busy writer never hides what is stored.
    assert!(
        store
            .run(&["--read-only", "query", "reviewable"])
            .contains("kept_rule")
    );
    assert!(
        store
            .run(&["--read-only", "prime", "--scope", "global"])
            .contains("kept_rule")
    );
    assert!(
        store
            .run(&["--read-only", "show", "kept_rule", "--scope", "global"])
            .contains("prefer small reviewable changes")
    );

    // A command that shares the lock is excluded by an exclusive holder too.
    let bundle = store.home().join("blocked.tgz");
    let output = store
        .command(&[
            "--lock-timeout",
            "0",
            "bundle",
            "export",
            bundle.to_str().expect("bundle path"),
        ])
        .output()
        .expect("run mem");
    assert_eq!(output.status.code(), Some(75));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("another mem process holds the lock on the store")
    );
    assert!(!bundle.exists());

    // The wait is as long as asked for, by flag or by environment.
    let started = Instant::now();
    let output = store
        .command(&save_args("blocked_rule", "this write never starts"))
        .env("MNEMARK_LOCK_TIMEOUT", "1")
        .output()
        .expect("run mem");
    let waited = started.elapsed();
    assert_eq!(output.status.code(), Some(75));
    assert!(waited >= Duration::from_secs(1), "waited {waited:?}");
    assert!(waited < Duration::from_secs(20), "waited {waited:?}");

    // Nothing the blocked commands asked for happened, and the same command
    // goes through once the lock is free.
    drop(lock);
    assert_eq!(names(&store), ["kept_rule"]);
    let saved: Value = serde_json::from_str(&store.run(&blocked[1..])).expect("save json");
    assert_eq!(saved["status"], "saved");
    assert_eq!(names(&store), ["blocked_rule", "kept_rule"]);
}

#[test]
fn a_shared_holder_admits_shared_commands_and_excludes_writers() {
    let store = TestRuntimeStore::new("lock-shared");
    store.run(&["init"]);
    store.run(&save_args("kept_rule", "prefer small reviewable changes"));

    let lock = lock_file(&store);
    lock.lock_shared().expect("share the store lock");

    let bundle = store.run_dir().join("shared.tgz");
    store.run(&[
        "--lock-timeout",
        "0",
        "bundle",
        "export",
        bundle.to_str().expect("bundle path"),
    ]);
    assert!(bundle.exists());

    let mut blocked = vec!["--json-errors", "--lock-timeout", "0"];
    blocked.extend(save_args("blocked_rule", "this write never starts"));
    let output = store.command(&blocked).output().expect("run mem");
    assert_eq!(output.status.code(), Some(75));
    assert_eq!(json_error(&output)["code"], "busy");
    drop(lock);
}

#[test]
fn a_writer_waits_for_a_held_lock_and_then_proceeds() {
    let store = TestRuntimeStore::new("lock-wait");
    store.run(&["init"]);

    let lock = lock_file(&store);
    lock.lock().expect("hold the store lock");
    let holder = thread::spawn(move || {
        thread::sleep(Duration::from_millis(700));
        drop(lock);
    });

    let started = Instant::now();
    let mut waiting = vec!["--lock-timeout", "60"];
    waiting.extend(save_args("patient_rule", "written once the lock was free"));
    let saved: Value = serde_json::from_str(&store.run(&waiting)).expect("save json");
    assert!(started.elapsed() >= Duration::from_millis(500));
    assert_eq!(saved["status"], "saved");
    holder.join().expect("lock holder");
    assert_eq!(names(&store), ["patient_rule"]);
}

#[test]
fn lock_timeout_rejects_values_that_are_not_whole_seconds() {
    let store = TestRuntimeStore::new("lock-timeout-values");
    for value in ["-1", "1.5", "soon", "86401"] {
        let output = store
            .command(&["--json-errors", "--lock-timeout", value, "config", "show"])
            .output()
            .expect("run mem");
        assert_eq!(output.status.code(), Some(2), "{value}");
        assert_eq!(json_error(&output)["code"], "cli_parse_error", "{value}");
    }
}

#[cfg(unix)]
mod slow_remote {
    use std::process::{Command, Stdio};

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn identify(dir: &Path) {
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
    }

    /// A bare repository that a store reaches through a stand-in for ssh.
    /// Each connection reports itself and then waits to be let through, so a
    /// test decides how long the remote takes to answer.
    struct SlowRemote {
        _directory: tempfile::TempDir,
        bare: PathBuf,
        connected: PathBuf,
        gate: PathBuf,
    }

    impl SlowRemote {
        fn attach(store: &TestRuntimeStore) -> Self {
            let directory = tempfile::Builder::new()
                .prefix("mnemark-slow-remote-")
                .tempdir()
                .expect("remote directory");
            let root = directory
                .path()
                .canonicalize()
                .expect("canonical remote directory");
            let bare = root.join("remote.git");
            fs::create_dir_all(&bare).expect("bare directory");
            git(&bare, &["init", "--bare", "-b", "main"]);
            let connected = root.join("connected");
            let gate = root.join("gate-open");
            let script = root.join("ssh-stand-in.sh");
            // Gives up after a minute so that a failed test leaves nothing
            // running. `$2` is the git command the remote side should run.
            fs::write(
                &script,
                format!(
                    "#!/bin/sh\n\
                     : > '{connected}'\n\
                     tries=0\n\
                     while [ ! -e '{gate}' ] && [ \"$tries\" -lt 1200 ]; do\n\
                     \x20 sleep 0.05\n\
                     \x20 tries=$((tries + 1))\n\
                     done\n\
                     [ -e '{gate}' ] || exit 1\n\
                     command=\"$2\"\n\
                     exec sh -c \"git ${{command#git-}}\"\n",
                    connected = connected.display(),
                    gate = gate.display(),
                ),
            )
            .expect("write ssh stand-in");

            let home = store.home();
            identify(home);
            git(
                home,
                &[
                    "config",
                    "core.sshCommand",
                    &format!("sh '{}'", script.display()),
                ],
            );
            git(home, &["config", "ssh.variant", "simple"]);
            git(
                home,
                &[
                    "remote",
                    "add",
                    "origin",
                    &format!("ssh://git@remote.example.test{}", bare.display()),
                ],
            );
            Self {
                _directory: directory,
                bare,
                connected,
                gate,
            }
        }

        fn answer_at_once(&self) {
            fs::write(&self.gate, "").expect("open gate");
        }

        fn hold_connections(&self) {
            fs::remove_file(&self.gate).ok();
            fs::remove_file(&self.connected).ok();
        }

        /// Blocks until git has connected and is waiting for an answer.
        fn wait_for_connection(&self) {
            let started = Instant::now();
            while !self.connected.exists() {
                assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "git never connected to the remote"
                );
                thread::sleep(Duration::from_millis(20));
            }
        }

        fn head(&self) -> String {
            git(&self.bare, &["rev-parse", "main"])
        }
    }

    fn sync_report(output: Output) -> Value {
        assert!(
            output.status.success(),
            "sync failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("sync json")
    }

    #[test]
    fn sync_does_not_hold_the_store_lock_while_the_remote_is_slow() {
        let store = TestRuntimeStore::new("lock-sync-slow");
        store.run(&["init"]);
        git(store.home(), &["init", "-b", "main"]);
        let remote = SlowRemote::attach(&store);
        store.run(&save_args("first_rule", "prefer small reviewable changes"));

        let sync = store
            .command(&["sync", "--push"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start sync");
        remote.wait_for_connection();

        // The sync waits on the remote; a writer does not wait on the sync.
        let mut during = vec!["--lock-timeout", "0"];
        during.extend(save_args(
            "written_during_fetch",
            "run the integration suite before a deploy",
        ));
        let saved: Value = serde_json::from_str(&store.run(&during)).expect("save json");
        assert_eq!(saved["status"], "saved");

        // A second sync would interleave with the first, so it is told to
        // come back later.
        let second = store
            .command(&["--json-errors", "--lock-timeout", "0", "sync"])
            .output()
            .expect("run second sync");
        assert_eq!(second.status.code(), Some(75));
        let error = json_error(&second);
        assert_eq!(error["code"], "busy");
        assert_eq!(error["retryable"], true);
        assert!(
            error["details"]["lock"]
                .as_str()
                .expect("lock path")
                .ends_with("mnemark-sync.lock"),
            "{error}"
        );

        // The local checkpoint exists before the remote has answered.
        assert_eq!(git(store.home(), &["rev-list", "--count", "HEAD"]), "1");

        remote.answer_at_once();
        let report = sync_report(sync.wait_with_output().expect("sync output"));
        assert_eq!(report["status"], "synced", "{report}");
        assert_eq!(report["committed"], true, "{report}");
        assert_eq!(report["pushed"], true, "{report}");

        // What was written during the fetch went out with the rest.
        assert_eq!(git(store.home(), &["status", "--porcelain"]), "");
        assert_eq!(git(store.home(), &["rev-parse", "HEAD"]), remote.head());
        let clone = TestRuntimeStore::new("lock-sync-slow-clone");
        fs::remove_dir_all(clone.home()).expect("clear clone target");
        git(
            clone.home().parent().expect("parent"),
            &[
                "clone",
                remote.bare.to_str().expect("bare path"),
                clone.home().to_str().expect("home path"),
            ],
        );
        clone.run(&["reindex"]);
        assert_eq!(names(&clone), ["first_rule", "written_during_fetch"]);
    }

    #[test]
    fn sync_merges_remote_changes_with_what_was_written_during_the_fetch() {
        let store = TestRuntimeStore::new("lock-sync-merge");
        store.run(&["init"]);
        git(store.home(), &["init", "-b", "main"]);
        let remote = SlowRemote::attach(&store);
        remote.answer_at_once();
        store.run(&save_args("first_rule", "prefer small reviewable changes"));
        store.run(&["sync", "--push"]);

        // Another machine adds a memory and pushes it.
        let other = TestRuntimeStore::new("lock-sync-merge-other");
        fs::remove_dir_all(other.home()).expect("clear clone target");
        git(
            other.home().parent().expect("parent"),
            &[
                "clone",
                remote.bare.to_str().expect("bare path"),
                other.home().to_str().expect("home path"),
            ],
        );
        identify(other.home());
        other.run(&save_args(
            "rule_from_other_machine",
            "rotate the release owner every Monday",
        ));
        other.run(&["sync", "--push"]);

        // This machine writes while its sync is fetching that change.
        remote.hold_connections();
        let sync = store
            .command(&["sync", "--push"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start sync");
        remote.wait_for_connection();
        let mut during = vec!["--lock-timeout", "0"];
        during.extend(save_args(
            "written_during_fetch",
            "run the integration suite before a deploy",
        ));
        store.run(&during);
        remote.answer_at_once();

        let report = sync_report(sync.wait_with_output().expect("sync output"));
        assert_eq!(report["status"], "synced", "{report}");
        assert_eq!(report["pulled"], true, "{report}");
        assert_eq!(report["merge"]["status"], "merged", "{report}");
        assert_eq!(report["merge"]["imported"], 1, "{report}");
        assert_eq!(report["pushed"], true, "{report}");

        // Neither side's write was lost, here or on the remote.
        let expected = [
            "first_rule",
            "rule_from_other_machine",
            "written_during_fetch",
        ];
        assert_eq!(names(&store), expected);
        assert_eq!(git(store.home(), &["status", "--porcelain"]), "");
        assert_eq!(git(store.home(), &["rev-parse", "HEAD"]), remote.head());
        let integrity = store.run(&["doctor"]);
        assert!(!integrity.contains("\"status\": \"error\""), "{integrity}");

        let report: Value =
            serde_json::from_str(&other.run(&["sync"])).expect("other machine sync json");
        assert_eq!(report["pulled"], true, "{report}");
        assert_eq!(names(&other), expected);
    }

    #[test]
    fn sync_keeps_its_local_checkpoint_when_the_remote_cannot_be_reached() {
        let store = TestRuntimeStore::new("lock-sync-offline");
        store.run(&["init"]);
        git(store.home(), &["init", "-b", "main"]);
        identify(store.home());
        git(
            store.home(),
            &["config", "core.sshCommand", "sh -c 'exit 255'"],
        );
        git(store.home(), &["config", "ssh.variant", "simple"]);
        git(
            store.home(),
            &[
                "remote",
                "add",
                "origin",
                "ssh://git@unreachable.example.test/store.git",
            ],
        );
        store.run(&save_args("first_rule", "prefer small reviewable changes"));

        let output = store.run_fail(&["--json-errors", "sync"]);
        let error: Value = serde_json::from_str(output.trim()).expect("json error");
        assert_eq!(error["code"], "command_failed", "{error}");
        assert_eq!(error["retryable"], false, "{error}");
        assert!(
            error["message"]
                .as_str()
                .expect("message")
                .contains("git fetch origin failed"),
            "{error}"
        );
        assert_eq!(git(store.home(), &["rev-list", "--count", "HEAD"]), "1");
        assert_eq!(git(store.home(), &["status", "--porcelain"]), "");

        // The lock is free again: nothing is left held by the failed sync.
        let mut next = vec!["--lock-timeout", "0"];
        next.extend(save_args("second_rule", "written after the failed sync"));
        store.run(&next);
        let dry_run: Value =
            serde_json::from_str(&store.run(&["--lock-timeout", "0", "sync", "--dry-run"]))
                .expect("dry run json");
        assert_eq!(dry_run["status"], "dry_run");
    }
}
