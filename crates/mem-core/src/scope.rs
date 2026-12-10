use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;

use crate::error;

/// Longest scope, in bytes.
const MAX_SCOPE_LEN: usize = 256;
/// Longest single component of a project scope, in bytes.
const MAX_COMPONENT_LEN: usize = 100;

/// The host whose repositories keep the short `project:<owner>/<repo>` form.
const GITHUB_HOST: &str = "github.com";

/// Hosts that serve the repositories of another host, such as the endpoints
/// a forge offers for SSH over port 443.
const HOST_ALIASES: &[(&str, &str)] = &[
    ("ssh.github.com", GITHUB_HOST),
    ("altssh.gitlab.com", "gitlab.com"),
    ("altssh.bitbucket.org", "bitbucket.org"),
];

/// URL schemes that reach a repository on a host.
const HOSTED_SCHEMES: &[&str] = &[
    "ssh", "git", "http", "https", "git+ssh", "ssh+git", "ftp", "ftps",
];

pub fn detect_scope_set() -> Result<Vec<String>> {
    let detected = detect_scope()?;
    if detected == "global" {
        return Ok(vec![detected]);
    }
    Ok(vec!["global".to_string(), detected])
}

pub fn resolve_write_scope(value: &str) -> Result<String> {
    let scope = if value == "auto" {
        detect_scope()?
    } else {
        value.to_string()
    };
    validate_scope(&scope)?;
    Ok(scope)
}

/// Accepts `global`, or `project:` followed by two or more `/`-separated
/// components: `<owner>/<repo>` for github.com and `<host>/<path>` elsewhere.
pub fn validate_scope(scope: &str) -> Result<()> {
    if scope == "global" {
        return Ok(());
    }
    let Some(project) = scope.strip_prefix("project:") else {
        return Err(error::usage(format!(
            "invalid scope {scope:?}; expected global, project:<owner>/<repo>, or \
             project:<host>/<path>"
        )));
    };
    let components = project.split('/').collect::<Vec<_>>();
    if scope.len() > MAX_SCOPE_LEN
        || components.len() < 2
        || !components
            .iter()
            .all(|component| valid_component(component))
    {
        return Err(error::usage(format!(
            "invalid scope {scope:?}; expected project:<owner>/<repo> or project:<host>/<path>, \
             each part made of letters, digits, '.', '_' or '-'"
        )));
    }
    Ok(())
}

fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= MAX_COMPONENT_LEN
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// The scope `auto` resolves to in the current directory: the project scope
/// of the `origin` remote, or `global` when there is none to derive.
pub fn detect_scope() -> Result<String> {
    let mut command = Command::new("git");
    command.args(["remote", "get-url", "origin"]);
    Ok(origin_scope(&mut command))
}

/// The scope `auto` would resolve to in `dir`, a directory inside a checkout.
pub fn detect_scope_in(dir: &Path) -> String {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"]);
    origin_scope(&mut command)
}

/// The repository a project scope names, such as `owner/repo` for
/// `project:owner/repo`; `None` for `global`.
pub fn scope_repository(scope: &str) -> Option<&str> {
    scope.strip_prefix("project:")
}

/// The top directory of the checkout that contains `dir`, or `None` when
/// `dir` is not inside one.
pub fn repository_root(dir: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8(output.stdout).ok()?;
    let root = root.trim_end_matches(['\n', '\r']);
    (!root.is_empty()).then(|| PathBuf::from(root))
}

fn origin_scope(command: &mut Command) -> String {
    let Ok(output) = command.output() else {
        return "global".to_string();
    };
    if !output.status.success() {
        return "global".to_string();
    }
    let remote = String::from_utf8_lossy(&output.stdout);
    remote_to_scope(remote.trim())
}

/// The scope of the repository a git remote points at.
///
/// A repository gets the same scope however it was cloned: the transport,
/// user, password, port and `.git` suffix are not part of it. github.com
/// keeps its established `project:<owner>/<repo>` form; a repository on any
/// other host is `project:<host>/<path>`, so that equal paths on different
/// hosts stay apart.
///
/// The result is always a valid scope. A remote that names no hosted
/// repository (a local path, a `file://` URL), or one whose host or path
/// cannot be written as scope components, has no project scope and resolves
/// to `global`, like a checkout without an `origin`.
pub fn remote_to_scope(remote: &str) -> String {
    hosted_repository(remote)
        .and_then(|(host, path)| project_scope(&host, &path))
        .unwrap_or_else(|| "global".to_string())
}

/// The canonical host and the path segments of a remote on a host.
fn hosted_repository(remote: &str) -> Option<(String, Vec<&str>)> {
    let remote = remote.trim();
    let (authority, path) = match remote.split_once("://") {
        Some((scheme, rest)) => {
            if !HOSTED_SCHEMES
                .iter()
                .any(|known| scheme.eq_ignore_ascii_case(known))
            {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            // The port is part of how to connect, not of which repository.
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            (host.split_once(':').map_or(host, |(host, _)| host), path)
        }
        None => {
            // scp-like `[user@]host:path`. A slash before the colon makes it
            // a local path, and a lone letter is a Windows drive.
            let (authority, path) = remote.split_once(':')?;
            if authority.contains('/') || authority.len() == 1 {
                return None;
            }
            (
                authority
                    .rsplit_once('@')
                    .map_or(authority, |(_, host)| host),
                path,
            )
        }
    };
    let host = authority.to_ascii_lowercase();
    let host = HOST_ALIASES
        .iter()
        .find(|(alias, _)| *alias == host)
        .map_or(host.as_str(), |(_, canonical)| canonical)
        .to_string();

    let mut segments = Vec::new();
    for segment in path.split('/') {
        // `~` and `~user` name a home directory on the host; the scp-like
        // form reaches the same repository without writing the tilde.
        let segment = segment.strip_prefix('~').unwrap_or(segment);
        match segment {
            "" | "." => {}
            ".." => return None,
            segment => segments.push(segment),
        }
    }
    let last = segments.pop()?;
    match last.strip_suffix(".git").unwrap_or(last) {
        // `host:project/.git` is the repository `host:project`.
        "" => {}
        name => segments.push(name),
    }
    Some((host, segments))
}

/// The project scope for a repository path on a host, when both can be
/// written as scope components.
fn project_scope(host: &str, path: &[&str]) -> Option<String> {
    let scope = if host == GITHUB_HOST && path.len() == 2 {
        format!("project:{}", path.join("/"))
    } else if path.is_empty() {
        return None;
    } else {
        format!("project:{host}/{}", path.join("/"))
    };
    validate_scope(&scope).is_ok().then_some(scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Remotes that reach one repository, and the scope they share.
    const SAME_REPOSITORY: &[(&str, &[&str])] = &[
        (
            "project:NeoHsu/mnemark",
            &[
                "git@github.com:NeoHsu/mnemark.git",
                "git@github.com:NeoHsu/mnemark",
                "https://github.com/NeoHsu/mnemark.git",
                "https://github.com/NeoHsu/mnemark",
                "https://github.com/NeoHsu/mnemark/",
                "https://github.com/NeoHsu/mnemark.git/",
                "http://github.com/NeoHsu/mnemark.git",
                "ssh://git@github.com/NeoHsu/mnemark.git",
                "ssh://git@github.com:22/NeoHsu/mnemark.git",
                "ssh://git@ssh.github.com:443/NeoHsu/mnemark.git",
                "git://github.com/NeoHsu/mnemark.git",
                "git+ssh://git@github.com/NeoHsu/mnemark.git",
                "https://someone@github.com/NeoHsu/mnemark.git",
                "HTTPS://GitHub.com/NeoHsu/mnemark.git",
                "  https://github.com/NeoHsu/mnemark.git\n",
            ],
        ),
        (
            "project:gitlab.com/group/repo",
            &[
                "git@gitlab.com:group/repo.git",
                "https://gitlab.com/group/repo.git",
                "https://gitlab.com/group/repo",
                "ssh://git@gitlab.com/group/repo.git",
                "ssh://git@altssh.gitlab.com:443/group/repo.git",
                "https://oauth2@gitlab.com/group/repo.git",
            ],
        ),
        (
            "project:gitlab.com/group/sub/deeper/repo",
            &[
                "https://gitlab.com/group/sub/deeper/repo.git",
                "git@gitlab.com:group/sub/deeper/repo.git",
            ],
        ),
        (
            "project:git.example.com/team/repo",
            &[
                "https://git.example.com/team/repo",
                "https://git.example.com:8443/team/repo.git",
                "git@git.example.com:team/repo.git",
                "ssh://git@git.example.com:2222/team/repo.git",
                "ci-bot@git.example.com:team/repo.git",
                "git.example.com:team/repo.git",
            ],
        ),
        (
            "project:bitbucket.org/workspace/repo",
            &[
                "git@bitbucket.org:workspace/repo.git",
                "https://someone@bitbucket.org/workspace/repo.git",
                "ssh://git@altssh.bitbucket.org:443/workspace/repo.git",
            ],
        ),
        (
            "project:git.sr.ht/someone/repo",
            &[
                "git@git.sr.ht:~someone/repo",
                "https://git.sr.ht/~someone/repo",
            ],
        ),
        (
            "project:nas/notes",
            &[
                "git@nas:notes.git",
                "ssh://git@nas/~/notes.git",
                "git@nas:notes/.git",
            ],
        ),
        (
            "project:nas/srv/git/notes",
            &[
                "git@nas:/srv/git/notes.git",
                "ssh://git@nas/srv/git/notes.git",
                "ssh://git@nas:2222//srv/git/./notes.git",
            ],
        ),
        (
            "project:192.168.1.10/team/repo",
            &[
                "git@192.168.1.10:team/repo.git",
                "http://192.168.1.10:3000/team/repo.git",
            ],
        ),
        // Only github.com has the short form; its other hosts are named.
        (
            "project:github.example.com/Org/Repo",
            &[
                "git@github.example.com:Org/Repo.git",
                "https://github.example.com/Org/Repo",
            ],
        ),
        (
            "project:gist.github.com/0123abcd",
            &[
                "https://gist.github.com/0123abcd.git",
                "git@gist.github.com:0123abcd.git",
            ],
        ),
    ];

    /// Remotes with no hosted repository to name.
    const NO_PROJECT: &[&str] = &[
        "",
        "origin",
        "/srv/git/repo.git",
        "./relative/repo",
        "../sibling/repo.git",
        "file:///srv/git/repo.git",
        "C:/Users/someone/repo",
        "C:\\Users\\someone\\repo",
        "/srv/git/odd:name.git",
        "https://git.example.com",
        "https://git.example.com/",
        "git@nas:",
        "git@nas:.git",
        "ssh://git@[2001:db8::1]:2222/team/repo.git",
        "git@[2001:db8::1]:team/repo.git",
        "https://git.example.com/team/../other/repo.git",
        "https://git.example.com/team/my%20repo.git",
        "git@nas:專案/筆記.git",
        "ext::ssh git@host repo",
        "codecommit::us-east-1://repo",
        "https://git.example.com/team/repo with space.git",
    ];

    #[test]
    fn every_way_to_clone_a_repository_gives_one_scope() {
        for (scope, remotes) in SAME_REPOSITORY {
            validate_scope(scope).unwrap_or_else(|error| panic!("{scope}: {error}"));
            for remote in *remotes {
                assert_eq!(remote_to_scope(remote), *scope, "{remote}");
            }
        }
    }

    #[test]
    fn a_remote_without_a_hosted_repository_has_no_project_scope() {
        for remote in NO_PROJECT {
            assert_eq!(remote_to_scope(remote), "global", "{remote:?}");
        }
    }

    #[test]
    fn a_remote_never_puts_credentials_in_the_scope() {
        let token = ["glpat", "0123456789abcdefghij"].join("-");
        for remote in [
            format!("https://oauth2:{token}@gitlab.com/group/repo.git"),
            format!("https://{token}@gitlab.com/group/repo.git"),
            format!("https://user:p@ss:{token}@gitlab.com/group/repo.git"),
        ] {
            assert_eq!(remote_to_scope(&remote), "project:gitlab.com/group/repo");
        }
        assert_eq!(
            remote_to_scope(&format!(
                "https://x-access-token:{token}@github.com/Org/Repo"
            )),
            "project:Org/Repo"
        );
    }

    #[test]
    fn a_repository_too_long_to_name_has_no_project_scope() {
        let long_segment = "a".repeat(MAX_COMPONENT_LEN + 1);
        assert_eq!(
            remote_to_scope(&format!("https://git.example.com/{long_segment}/repo.git")),
            "global"
        );
        let deep = vec!["group"; 60].join("/");
        assert_eq!(
            remote_to_scope(&format!("https://git.example.com/{deep}/repo.git")),
            "global"
        );
        let fits = "a".repeat(MAX_COMPONENT_LEN);
        assert_eq!(
            remote_to_scope(&format!("https://git.example.com/{fits}/repo.git")),
            format!("project:git.example.com/{fits}/repo")
        );
    }

    #[test]
    fn detected_scopes_are_always_valid() {
        let remotes = SAME_REPOSITORY
            .iter()
            .flat_map(|(_, remotes)| remotes.iter())
            .chain(NO_PROJECT);
        for remote in remotes {
            let scope = remote_to_scope(remote);
            validate_scope(&scope).unwrap_or_else(|error| panic!("{remote:?}: {error}"));
        }
    }

    #[test]
    fn scopes_name_a_repository_with_two_or_more_parts() {
        for scope in [
            "global",
            "project:NeoHsu/mnemark",
            "project:gitlab.com/group/repo",
            "project:gitlab.com/group/sub/deeper/repo",
            "project:a/b",
            "project:my-org_1/repo.name",
        ] {
            validate_scope(scope).unwrap_or_else(|error| panic!("{scope}: {error}"));
        }
        for scope in [
            "",
            "Global",
            "project",
            "project:",
            "project:repo",
            "project:/repo",
            "project:owner/",
            "project:owner//repo",
            "project:owner/repo/",
            "project:owner/../repo",
            "project:owner/./repo",
            "project:owner/re po",
            "project:git@gitlab.com:group/repo",
            "project:https://gitlab.com/group/repo",
            "project:owner/répo",
            "team:owner/repo",
        ] {
            let error = validate_scope(scope).expect_err(scope);
            assert_eq!(
                error
                    .downcast_ref::<crate::error::MnemarkError>()
                    .map(crate::error::MnemarkError::code),
                Some(crate::error::ErrorCode::Usage),
                "{scope}"
            );
        }
        let long = format!("project:{}/repo", vec!["a".repeat(50); 6].join("/"));
        assert!(long.len() > MAX_SCOPE_LEN);
        assert!(validate_scope(&long).is_err());
    }

    #[test]
    fn a_directory_reports_the_scope_and_root_of_its_checkout() {
        let checkout = tempfile::tempdir().expect("checkout");
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:example/tools.git",
            ],
        ] {
            let output = Command::new("git")
                .arg("-C")
                .arg(checkout.path())
                .args(args)
                .output()
                .expect("run git");
            assert!(output.status.success(), "git {args:?}: {output:?}");
        }
        let nested = checkout.path().join("scripts");
        std::fs::create_dir_all(&nested).expect("nested dir");

        assert_eq!(detect_scope_in(&nested), "project:example/tools");
        let root = repository_root(&nested).expect("checkout root");
        assert_eq!(
            root.canonicalize().expect("canonical root"),
            checkout.path().canonicalize().expect("canonical checkout")
        );

        let outside = tempfile::tempdir().expect("outside");
        assert_eq!(detect_scope_in(outside.path()), "global");
        assert!(repository_root(outside.path()).is_none());
    }

    #[test]
    fn a_project_scope_names_its_repository() {
        assert_eq!(
            scope_repository("project:example/tools"),
            Some("example/tools")
        );
        assert_eq!(
            scope_repository("project:git.example.com/group/tools"),
            Some("git.example.com/group/tools")
        );
        assert_eq!(scope_repository("global"), None);
    }
}
