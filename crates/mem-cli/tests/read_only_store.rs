use std::fs;

use crate::support::TestRepo;

const SPRINT_WORKFLOW: &str = r#"schema_version: 1
draft: false
goal: Summarize sprint status for a project.
triggers:
  - sprint status report requested
preconditions:
  - the issue tracker CLI is available
steps:
  - id: collect
    check: list the active sprint issues
    verify: every issue has a status
  - id: report
    manual: summarize the sprint as a table
    verify: the table cites each issue key
stop_conditions:
  - the issue tracker is unreachable
outputs:
  - sprint status table
post_run_memory:
  - save durable lessons from repeated failures
"#;

fn seed_store(repo: &TestRepo) {
    repo.run(&["init"]);
    let saved = repo.run(&[
        "save",
        "--type",
        "project",
        "--name",
        "release_checklist_first",
        "--tags",
        r#"["topic:release"]"#,
        "--content",
        "Trigger: preparing a release. Action: run the release checklist first. \
         Why: a skipped step once broke a release.",
    ]);
    assert!(saved.contains(r#""status":"saved""#), "{saved}");
    let workflow_file = repo.join("sprint_status.yaml");
    fs::write(&workflow_file, SPRINT_WORKFLOW).expect("write workflow");
    let saved = repo.run(&[
        "save",
        "--type",
        "workflow",
        "--name",
        "sprint_status",
        "--tags",
        r#"["workflow:sprint","intent:report"]"#,
        "--content-file",
        workflow_file.to_str().expect("workflow path"),
        "--force",
    ]);
    assert!(saved.contains(r#""status":"saved""#), "{saved}");
    fs::remove_file(workflow_file).expect("remove workflow source");
}

#[cfg(unix)]
mod read_only_tree {
    use std::collections::BTreeMap;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// Removes write permission from a whole tree and restores the original
    /// modes on drop, so a failed assertion still lets the tree be deleted.
    pub(super) struct ReadOnlyTree {
        modes: Vec<(PathBuf, u32)>,
    }

    impl ReadOnlyTree {
        /// Returns `None` when permissions are not enforced, as for root.
        pub(super) fn new(root: &Path) -> Option<Self> {
            let modes = entries(root)
                .into_iter()
                .map(|path| {
                    let mode = fs::symlink_metadata(&path)
                        .expect("metadata")
                        .permissions()
                        .mode();
                    (path, mode)
                })
                .collect::<Vec<_>>();
            for (path, mode) in &modes {
                fs::set_permissions(path, Permissions::from_mode(mode & !0o222))
                    .expect("remove write permission");
            }
            let tree = Self { modes };
            let probe = root.join(".write-probe");
            if fs::write(&probe, b"").is_ok() {
                let _ = fs::remove_file(probe);
                return None;
            }
            Some(tree)
        }
    }

    impl Drop for ReadOnlyTree {
        fn drop(&mut self) {
            for (path, mode) in &self.modes {
                let _ = fs::set_permissions(path, Permissions::from_mode(*mode));
            }
        }
    }

    /// Every entry under `root` with its mode and, for files, its bytes.
    pub(super) fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u32, Option<Vec<u8>>)> {
        entries(root)
            .into_iter()
            .map(|path| {
                let metadata = fs::symlink_metadata(&path).expect("metadata");
                let bytes = metadata
                    .is_file()
                    .then(|| fs::read(&path).expect("read file"));
                let relative = path.strip_prefix(root).expect("relative").to_path_buf();
                (relative, (metadata.permissions().mode(), bytes))
            })
            .collect()
    }

    fn entries(root: &Path) -> Vec<PathBuf> {
        let mut entries = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            if fs::symlink_metadata(&path).expect("metadata").is_dir() {
                for entry in fs::read_dir(&path).expect("read dir") {
                    pending.push(entry.expect("entry").path());
                }
            }
            entries.push(path);
        }
        entries
    }
}

#[cfg(unix)]
#[test]
fn read_only_store_directory_serves_reads_without_changing_files() {
    let repo = TestRepo::new("read-only-store");
    seed_store(&repo);
    assert!(!repo.join("memory.db-wal").exists());
    let Some(_read_only) = read_only_tree::ReadOnlyTree::new(repo.path()) else {
        return;
    };
    let before = read_only_tree::snapshot(repo.path());

    let prime = repo.run(&["--read-only", "prime"]);
    assert!(prime.contains("release_checklist_first"), "{prime}");
    let searched = repo.run(&["--read-only", "query", "release checklist"]);
    assert!(searched.contains("release_checklist_first"), "{searched}");
    let listed = repo.run(&["--read-only", "query", "--limit", "5"]);
    assert!(listed.contains("sprint_status"), "{listed}");
    let found = repo.run(&["--read-only", "workflow", "find", "sprint"]);
    assert!(found.contains("sprint_status"), "{found}");
    let checklist = repo.run(&[
        "--read-only",
        "workflow",
        "show",
        "sprint_status",
        "--checklist",
    ]);
    assert!(checklist.contains("Summarize sprint status"), "{checklist}");

    assert_eq!(read_only_tree::snapshot(repo.path()), before);
}
