use std::fs;
use std::path::{Component, Path};
use std::process::Command;

use super::manifest::ArtifactOrigin;
use crate::scope;

/// Where `source`, a regular file, came from when it lies inside a Git
/// checkout: the project scope of the checkout's `origin` remote, when it
/// names a hosted repository; the file's path inside the checkout; and the
/// `HEAD` commit, when the file is tracked and unchanged from it. `None` for
/// a file outside any checkout.
///
/// It only reads the checkout: Git runs without optional locks, so a status
/// query never rewrites the checkout's index, and with literal pathspecs, so a
/// file name is never read as a pattern.
pub fn detect_origin(source: &Path) -> Option<ArtifactOrigin> {
    let source = fs::canonicalize(source).ok()?;
    let root = fs::canonicalize(scope::repository_root(source.parent()?)?).ok()?;
    let path = source
        .strip_prefix(&root)
        .ok()?
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?
        .join("/");
    if path.is_empty() {
        return None;
    }
    let scope = Some(scope::detect_scope_in(&root)).filter(|scope| scope != "global");
    let commit = unchanged_head_commit(&root, &path);
    Some(ArtifactOrigin {
        scope,
        path,
        commit,
    })
}

/// The `HEAD` commit of the checkout at `root` when `path` is tracked there
/// and neither its index entry nor its file differs from that commit.
fn unchanged_head_commit(root: &Path, path: &str) -> Option<String> {
    git(root, &["ls-files", "--error-unmatch", "--", path])?;
    let status = git(
        root,
        &["status", "--porcelain", "--untracked-files=no", "--", path],
    )?;
    if !status.trim().is_empty() {
        return None;
    }
    let commit = git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    let commit = commit.trim();
    (!commit.is_empty()).then(|| commit.to_string())
}

/// The output of a successful `git -C <root> <args>`, or `None` when Git is
/// missing or the command fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}
