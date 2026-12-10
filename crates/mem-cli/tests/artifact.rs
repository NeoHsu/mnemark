use std::fs;
use std::path::Path;
use std::process::Command;

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

use serde_json::{Value, json};

use crate::support::{TestRepo, synthetic_generic_secret, synthetic_github_token, temp_path};

const HELLO_SHA256: &str =
    "sha256:5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
const ABC_SHA256: &str = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn artifact_list_missing_manifest_is_empty() {
    let repo = TestRepo::new("artifact-missing-manifest");

    let output = repo.run(&["artifact", "list"]);
    let rows: serde_json::Value = serde_json::from_str(&output).expect("artifact list json");

    assert_eq!(rows.as_array().expect("rows").len(), 0);
}

#[test]
fn artifact_check_list_and_show_manifest_entries() {
    let repo = TestRepo::new("artifact-check-success");
    write_file(repo.join("artifacts/scripts/ci-triage.sh"), "hello\n", true);
    fs::write(
        repo.join("manifest.toml"),
        format!(
            r#"
version = 1

[artifacts.scripts.ci-triage]
path = "artifacts/scripts/ci-triage.sh"
kind = "script"
scope = "global"
checksum = "{HELLO_SHA256}"
description = "Collect CI failure context."
executable = true
"#
        ),
    )
    .expect("write manifest");

    let checked: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "check"])).expect("check json");
    assert_eq!(checked["status"], "ok");
    assert_eq!(checked["checked"], 1);

    let listed: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "list"])).expect("list json");
    assert_eq!(listed[0]["name"], "scripts.ci-triage");
    assert_eq!(listed[0]["short_name"], "ci-triage");

    let shown: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "show", "ci-triage"])).expect("show json");
    assert_eq!(shown["name"], "scripts.ci-triage");
    assert_eq!(shown["kind"], "script");
}

#[test]
fn artifact_check_reports_problems_without_executing_scripts() {
    let repo = TestRepo::new("artifact-check-problems");
    let marker = repo.join("executed-marker");
    let script = format!("#!/bin/sh\ntouch {}\n", marker.display());
    write_file(repo.join("artifacts/scripts/mismatch.sh"), &script, false);
    fs::write(
        repo.join("manifest.toml"),
        format!(
            r#"
version = 1

[artifacts.scripts.missing]
path = "artifacts/scripts/missing.sh"
kind = "script"
scope = "global"
checksum = "{ABC_SHA256}"
executable = true

[artifacts.scripts.mismatch]
path = "artifacts/scripts/mismatch.sh"
kind = "script"
scope = "global"
checksum = "{ABC_SHA256}"
executable = true

[artifacts.scripts.escape]
path = "../escape.sh"
kind = "script"
scope = "global"
checksum = "{ABC_SHA256}"
executable = true
"#
        ),
    )
    .expect("write manifest");

    let checked: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "check"])).expect("check json");

    assert_eq!(checked["status"], "error");
    assert!(array_contains(&checked["missing"], "scripts.missing"));
    assert_eq!(checked["checksum_mismatch"][0]["name"], "scripts.mismatch");
    #[cfg(unix)]
    assert!(array_contains(
        &checked["not_executable"],
        "scripts.mismatch"
    ));
    assert_eq!(checked["unsafe_paths"][0]["name"], "scripts.escape");
    assert!(!marker.exists(), "artifact check must not execute scripts");
}

#[test]
fn artifact_add_update_and_remove_manage_manifest() {
    let repo = TestRepo::new("artifact-registration");
    let artifact_path = repo.join("artifacts/scripts/ci-triage.sh");
    write_file(&artifact_path, "hello\n", true);

    let added: serde_json::Value = serde_json::from_str(&repo.run(&[
        "artifact",
        "add",
        "artifacts/scripts/ci-triage.sh",
        "--name",
        "ci-helper",
        "--kind",
        "script",
        "--scope",
        "global",
        "--description",
        "Collect CI failure context.",
        "--tags",
        r#"["tool:gh","workflow:ci-triage"]"#,
        "--executable",
    ]))
    .expect("add json");
    assert_eq!(added["name"], "scripts.ci-helper");
    assert_eq!(added["checksum"], HELLO_SHA256);
    assert!(repo.join("manifest.toml").exists());

    fs::write(&artifact_path, "changed\n").expect("change artifact");
    #[cfg(unix)]
    {
        let mut permissions = fs::metadata(&artifact_path)
            .expect("metadata")
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&artifact_path, permissions).expect("chmod artifact");
    }

    let updated: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "update", "ci-helper", "--checksum"]))
            .expect("update json");
    assert_eq!(updated["name"], "scripts.ci-helper");
    assert_ne!(updated["checksum"], HELLO_SHA256);

    let checked: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "check"])).expect("check json");
    assert_eq!(checked["status"], "ok");

    let removed: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "remove", "ci-helper"])).expect("remove json");
    assert_eq!(removed["name"], "scripts.ci-helper");
    assert!(artifact_path.exists(), "remove should keep file by default");
    let listed: serde_json::Value =
        serde_json::from_str(&repo.run(&["artifact", "list"])).expect("list json");
    assert_eq!(listed.as_array().expect("list").len(), 0);

    repo.run(&[
        "artifact",
        "add",
        "artifacts/scripts/ci-triage.sh",
        "--kind",
        "script",
        "--scope",
        "global",
        "--executable",
    ]);
    repo.run(&["artifact", "remove", "scripts.ci-triage", "--delete-file"]);
    assert!(
        !artifact_path.exists(),
        "remove --delete-file should delete file"
    );
}

fn write_file(path: impl AsRef<std::path::Path>, content: &str, executable: bool) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("artifact dir");
    }
    fs::write(path, content).expect("write artifact");
    #[cfg(unix)]
    if executable {
        let mut permissions = fs::metadata(path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).expect("chmod artifact");
    }
    #[cfg(not(unix))]
    let _ = executable;
}

#[cfg(unix)]
#[test]
fn artifact_redaction_rejects_symlinks_before_touching_external_files() {
    let repo = TestRepo::new("artifact-symlink-redaction");
    repo.run(&["init"]);
    let outside = temp_path("artifact-symlink-outside");
    fs::create_dir_all(&outside).expect("outside directory");
    let secret = synthetic_generic_secret();

    let external_file = outside.join("external.txt");
    fs::write(&external_file, &secret).expect("external file");
    fs::create_dir_all(repo.join("artifacts/snippets")).expect("artifact directory");
    symlink(&external_file, repo.join("artifacts/snippets/direct.txt"))
        .expect("direct artifact symlink");

    let direct_error = repo.run_fail(&[
        "artifact",
        "add",
        "artifacts/snippets/direct.txt",
        "--kind",
        "snippet",
        "--redact-secrets",
    ]);
    assert!(direct_error.contains("refusing artifact symlink"));
    assert_eq!(
        fs::read_to_string(&external_file).expect("external content"),
        secret
    );

    fs::remove_dir_all(repo.join("artifacts/snippets")).expect("remove artifact directory");
    symlink(&outside, repo.join("artifacts/snippets")).expect("intermediate artifact symlink");
    let intermediate_error = repo.run_fail(&[
        "artifact",
        "add",
        "artifacts/snippets/external.txt",
        "--kind",
        "snippet",
        "--redact-secrets",
    ]);
    assert!(intermediate_error.contains("refusing artifact symlink"));
    assert_eq!(
        fs::read_to_string(&external_file).expect("external content"),
        secret
    );
    assert!(!repo.join("manifest.toml").exists());

    fs::remove_dir_all(outside).ok();
}

#[test]
fn artifact_secret_policy_requires_explicit_redaction() {
    let repo = TestRepo::new("artifact-secret-policy");
    let artifact_path = repo.join("artifacts/snippets/credentials.txt");
    let secret = synthetic_github_token();
    write_file(&artifact_path, &format!("token={secret}\n"), false);

    let rejected = repo.run_fail(&[
        "artifact",
        "add",
        "artifacts/snippets/credentials.txt",
        "--kind",
        "snippet",
        "--scope",
        "global",
    ]);
    assert!(rejected.contains("secret-like value detected in artifact file"));
    assert!(!repo.join("manifest.toml").exists());

    let added: serde_json::Value = serde_json::from_str(&repo.run(&[
        "artifact",
        "add",
        "artifacts/snippets/credentials.txt",
        "--kind",
        "snippet",
        "--scope",
        "global",
        "--description",
        &format!("redact {secret}"),
        "--redact-secrets",
    ]))
    .expect("redacted artifact json");
    assert_eq!(added["name"], "snippets.credentials");
    let content = fs::read_to_string(&artifact_path).expect("redacted artifact");
    assert!(content.contains("[REDACTED]"));
    assert!(!content.contains(&secret));
    let manifest = fs::read_to_string(repo.join("manifest.toml")).expect("manifest");
    assert!(manifest.contains("[REDACTED]"));
    assert!(!manifest.contains(&secret));
}

fn array_contains(value: &serde_json::Value, wanted: &str) -> bool {
    value
        .as_array()
        .expect("array")
        .iter()
        .any(|value| value.as_str() == Some(wanted))
}

#[test]
fn artifact_add_from_copies_a_file_and_records_its_checkout() {
    let repo = TestRepo::new("artifact-add-from");
    repo.run(&["init"]);
    let checkout = temp_path("artifact-add-from-checkout");
    git_checkout(&checkout, "https://github.com/example/service.git");
    let source = checkout.join("tools/xml-extract.py");
    write_file(&source, "print('xml')\n", true);
    git(&checkout, &["add", "tools/xml-extract.py"]);
    git(
        &checkout,
        &["commit", "-q", "--no-verify", "-m", "add helper"],
    );
    let head = git(&checkout, &["rev-parse", "HEAD"]).trim().to_string();
    let source_arg = source.to_str().expect("source path");

    let added = parse(&repo.run(&[
        "artifact",
        "add",
        "--from",
        source_arg,
        "--kind",
        "script",
        "--description",
        "Extract records from an XML export.",
    ]));
    assert_eq!(added["name"], "scripts.xml-extract");
    assert_eq!(added["path"], "artifacts/scripts/xml-extract.py");
    assert_eq!(added["scope"], "global");
    assert_eq!(added["origin"]["scope"], "project:example/service");
    assert_eq!(added["origin"]["path"], "tools/xml-extract.py");
    assert_eq!(added["origin"]["commit"], head.as_str());
    let copy = repo.join("artifacts/scripts/xml-extract.py");
    assert_eq!(fs::read_to_string(&copy).expect("copy"), "print('xml')\n");
    #[cfg(unix)]
    {
        assert_eq!(added["executable"], true);
        let mode = fs::metadata(&copy)
            .expect("copy metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    let manifest = fs::read_to_string(repo.join("manifest.toml")).expect("manifest");
    assert!(
        manifest.contains("[artifacts.scripts.xml-extract.origin]"),
        "{manifest}"
    );

    let companion = &added["companion"];
    let tag = "artifact:artifacts/scripts/xml-extract.py";
    assert_eq!(companion["tag"], tag);
    assert_eq!(companion["existing"], json!([]));
    assert_eq!(companion["suggested"]["type"], "reference");
    assert_eq!(companion["suggested"]["name"], "xml_extract_usage");
    assert_eq!(companion["suggested"]["scope"], "global");
    assert_eq!(companion["suggested"]["tags"], json!([tag]));
    let content = companion["suggested"]["content"].as_str().expect("content");
    assert!(content.starts_with("Trigger: "), "{content}");
    assert!(
        content.contains("`mem artifact show scripts.xml-extract`"),
        "{content}"
    );
    assert!(
        content.contains(&format!(
            "copied from project:example/service at {}",
            &head[..12]
        )),
        "{content}"
    );
    assert!(!content.contains("tools/xml-extract.py"), "{content}");
    let saved = parse(&repo.run(&[
        "save",
        "--name",
        "xml_extract_usage",
        "--tags",
        &json!([tag]).to_string(),
        "--content",
        content,
    ]));
    assert_eq!(saved["status"], "saved", "{saved}");
    assert!(
        saved.get("warnings").is_none(),
        "the suggested companion must pass the save lint: {saved}"
    );

    fs::write(&source, "print('xml v2')\n").expect("change source");
    let refused = repo.run_fail(&["artifact", "add", "--from", source_arg, "--kind", "script"]);
    assert!(refused.contains("already exists"), "{refused}");
    assert_eq!(fs::read_to_string(&copy).expect("copy"), "print('xml')\n");

    let replaced = parse(&repo.run(&[
        "artifact", "add", "--from", source_arg, "--kind", "script", "--force",
    ]));
    assert_eq!(
        fs::read_to_string(&copy).expect("copy"),
        "print('xml v2')\n"
    );
    assert_eq!(replaced["origin"]["path"], "tools/xml-extract.py");
    assert!(
        replaced["origin"].get("commit").is_none(),
        "a changed file matches no commit: {replaced}"
    );
    assert_eq!(parse(&repo.run(&["artifact", "check"]))["status"], "ok");

    fs::remove_dir_all(checkout).ok();
}

#[test]
fn artifact_add_from_refuses_to_overwrite_or_copy_secrets() {
    let repo = TestRepo::new("artifact-add-from-refusals");
    let outside = temp_path("artifact-add-from-outside");
    fs::create_dir_all(&outside).expect("outside directory");

    let source = outside.join("tool.sh");
    fs::write(&source, "outside copy\n").expect("source");
    let source_arg = source.to_str().expect("source path");
    write_file(
        repo.join("artifacts/scripts/tool.sh"),
        "store copy\n",
        false,
    );
    let refused = repo.run_fail(&["artifact", "add", "--from", source_arg, "--kind", "script"]);
    assert!(
        refused.contains("artifact file already exists"),
        "{refused}"
    );
    assert_eq!(
        fs::read_to_string(repo.join("artifacts/scripts/tool.sh")).expect("store file"),
        "store copy\n"
    );
    assert!(!repo.join("manifest.toml").exists());

    let mismatch = repo.run_fail(&[
        "artifact",
        "add",
        "--from",
        source_arg,
        "--kind",
        "template",
        "artifacts/scripts/other.sh",
    ]);
    assert!(mismatch.contains("does not match path group"), "{mismatch}");
    assert!(!repo.join("artifacts/scripts/other.sh").exists());

    let unnamed = repo.run_fail(&["artifact", "add", "--kind", "script"]);
    assert!(unnamed.contains("<PATH>"), "{unnamed}");

    let in_store = repo.join("artifacts/scripts/tool.sh");
    let inside = repo.run_fail(&[
        "artifact",
        "add",
        "--from",
        in_store.to_str().expect("store path"),
        "--kind",
        "script",
        "--force",
    ]);
    assert!(
        inside.contains("already in the store's artifacts tree"),
        "{inside}"
    );

    let secret = synthetic_github_token();
    let credentials = outside.join("credentials.txt");
    fs::write(&credentials, format!("token={secret}\n")).expect("credentials");
    let credentials_arg = credentials.to_str().expect("credentials path");
    let rejected = repo.run_fail(&[
        "artifact",
        "add",
        "--from",
        credentials_arg,
        "--kind",
        "snippet",
    ]);
    assert!(
        rejected.contains("secret-like value detected in artifact file"),
        "{rejected}"
    );
    assert!(!repo.join("artifacts/snippets/credentials.txt").exists());
    assert!(!repo.join("manifest.toml").exists());

    let redacted = parse(&repo.run(&[
        "artifact",
        "add",
        "--from",
        credentials_arg,
        "--kind",
        "snippet",
        "--redact-secrets",
    ]));
    assert_eq!(redacted["name"], "snippets.credentials");
    let copy = fs::read_to_string(repo.join("artifacts/snippets/credentials.txt")).expect("copy");
    assert!(
        copy.contains("[REDACTED]") && !copy.contains(&secret),
        "{copy}"
    );
    assert!(
        fs::read_to_string(&credentials)
            .expect("source")
            .contains(&secret),
        "redaction must leave the source as it was"
    );

    #[cfg(unix)]
    {
        let link = outside.join("link.sh");
        symlink(&source, &link).expect("source symlink");
        let symlinked = repo.run_fail(&[
            "artifact",
            "add",
            "--from",
            link.to_str().expect("link path"),
            "--kind",
            "script",
        ]);
        assert!(
            symlinked.contains("refusing to copy a non-regular file"),
            "{symlinked}"
        );
        assert!(!repo.join("artifacts/scripts/link.sh").exists());
    }

    fs::remove_dir_all(outside).ok();
}

#[test]
fn artifact_show_reports_readiness_and_companion_memories() {
    let repo = TestRepo::new("artifact-show-readiness");
    repo.run(&["init"]);
    let outside = temp_path("artifact-show-outside");
    let source = outside.join("count-lines.sh");
    write_file(&source, "#!/bin/sh\nwc -l \"$1\"\n", true);
    let source_arg = source.to_str().expect("source path");

    let added = parse(&repo.run(&["artifact", "add", "--from", source_arg, "--kind", "script"]));
    assert!(added.get("origin").is_none(), "{added}");
    let content = added["companion"]["suggested"]["content"]
        .as_str()
        .expect("content");
    assert!(content.ends_with("writing it again>."), "{content}");

    let copy = repo.join("artifacts/scripts/count-lines.sh");
    let shown = parse(&repo.run(&["artifact", "show", "count-lines"]));
    let shown_path = Path::new(shown["absolute_path"].as_str().expect("absolute path"));
    assert!(shown_path.is_absolute());
    assert_eq!(
        fs::canonicalize(shown_path).expect("shown path"),
        fs::canonicalize(&copy).expect("copy path")
    );
    assert_eq!(shown["readiness"]["ready"], true, "{shown}");
    assert_eq!(shown["companions"], json!([]));

    repo.run(&[
        "save",
        "--name",
        "count_lines_usage",
        "--tags",
        r#"["artifact:artifacts/scripts/count-lines.sh"]"#,
        "--content",
        "Trigger: counting the lines of a file. Action: run the count-lines artifact with the file path. Why: saves writing it again.",
    ]);
    let shown = parse(&repo.run(&["artifact", "show", "scripts.count-lines"]));
    assert_eq!(shown["companions"][0]["name"], "count_lines_usage");
    assert_eq!(shown["companions"][0]["scope"], "global");

    let readded = parse(&repo.run(&[
        "artifact", "add", "--from", source_arg, "--kind", "script", "--force",
    ]));
    assert_eq!(
        readded["companion"]["existing"][0]["name"],
        "count_lines_usage"
    );
    assert!(readded["companion"].get("suggested").is_none(), "{readded}");

    fs::write(&copy, "changed\n").expect("change copy");
    let changed = parse(&repo.run(&["artifact", "show", "count-lines"]));
    assert_eq!(changed["readiness"]["ready"], false);
    assert_eq!(changed["readiness"]["exists"], true);
    assert_eq!(changed["readiness"]["checksum_matches"], false);
    let problem = changed["readiness"]["problem"].as_str().expect("problem");
    assert!(
        problem.contains("mem artifact update scripts.count-lines --checksum"),
        "{problem}"
    );

    fs::remove_file(&copy).expect("remove copy");
    let missing = parse(&repo.run(&["artifact", "show", "count-lines"]));
    assert_eq!(missing["readiness"]["ready"], false);
    assert_eq!(missing["readiness"]["exists"], false);

    fs::remove_dir_all(outside).ok();
}

#[test]
fn artifact_check_and_doctor_warn_about_companion_drift() {
    let repo = TestRepo::new("artifact-companion-drift");
    for name in ["documented", "elsewhere", "undocumented"] {
        let path = format!("artifacts/scripts/{name}.sh");
        write_file(repo.join(&path), "hello\n", false);
        repo.run(&["artifact", "add", &path, "--kind", "script"]);
    }
    let unchecked = parse(&repo.run(&["artifact", "check"]));
    assert_eq!(unchecked["status"], "ok");
    assert_eq!(unchecked["companions_checked"], false);
    assert_eq!(unchecked["warnings"], json!([]));

    repo.run(&["init"]);
    for (name, memory_type, scope, tag, content) in [
        (
            "documented_usage",
            "reference",
            "global",
            "artifacts/scripts/documented.sh",
            "Trigger: rotating nginx logs. Action: run documented.sh weekly. Why: disks fill.",
        ),
        (
            "elsewhere_usage",
            "reference",
            "project:example/service",
            "artifacts/scripts/elsewhere.sh",
            "Trigger: seeding a staging database. Action: pipe fixtures to elsewhere.sh. Why: repeatable data.",
        ),
        (
            "gone_usage",
            "reference",
            "global",
            "artifacts/scripts/gone.sh",
            "Trigger: converting HEIC photos. Action: call gone.sh per album. Why: viewers lack HEIC.",
        ),
        (
            "gist_note",
            "reference",
            "global",
            "gist",
            "Trigger: sharing a snippet publicly. Action: paste it into a secret gist first. Why: review.",
        ),
        (
            "undocumented_plan",
            "project",
            "global",
            "artifacts/scripts/undocumented.sh",
            "Trigger: planning the Q3 cleanup. Action: retire undocumented.sh after audit. Why: unused.",
        ),
    ] {
        let saved = parse(&repo.run(&[
            "save",
            "--type",
            memory_type,
            "--name",
            name,
            "--scope",
            scope,
            "--tags",
            &json!([format!("artifact:{tag}")]).to_string(),
            "--content",
            content,
        ]));
        assert_eq!(saved["status"], "saved", "{saved}");
    }

    let checked = parse(&repo.run(&["artifact", "check"]));
    assert_eq!(checked["status"], "ok", "warnings never change the status");
    assert_eq!(checked["companions_checked"], true);
    let warnings = checked["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .map(|warning| {
            (
                warning["code"].as_str().expect("code").to_string(),
                warning["path"].as_str().expect("path").to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        warnings,
        [
            ("companion_scope_mismatch", "artifacts/scripts/elsewhere.sh"),
            (
                "artifact_without_companion",
                "artifacts/scripts/undocumented.sh"
            ),
            ("companion_without_artifact", "artifacts/scripts/gone.sh"),
        ]
        .map(|(code, path)| (code.to_string(), path.to_string()))
    );
    assert_eq!(checked["warnings"][0]["memory"], "elsewhere_usage");
    assert_eq!(
        checked["warnings"][0]["memory_scope"],
        "project:example/service"
    );

    let base = repo.join("agent-home");
    let doctor = parse(&repo.run(&["doctor", "--base-dir", base.to_str().expect("base")]));
    let companions = doctor["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["id"] == "artifact_companions")
        .expect("artifact_companions check");
    assert_eq!(companions["status"], "warn");
    assert_eq!(
        companions["detail"],
        "artifacts 3, without a companion memory 1, companions in another scope 1, \
         companions of a missing artifact 1"
    );
}

fn parse(output: &str) -> Value {
    serde_json::from_str(output).unwrap_or_else(|error| panic!("{error}: {output}"))
}

/// Makes `dir` a checkout whose `origin` remote is `origin`.
fn git_checkout(dir: &Path, origin: &str) {
    fs::create_dir_all(dir).expect("checkout dir");
    git(dir, &["init", "-q"]);
    git(dir, &["remote", "add", "origin", origin]);
}

/// Runs Git in `dir` without the user's signing, identity, or hooks.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=mnemark test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
