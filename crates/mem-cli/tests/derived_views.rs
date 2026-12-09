//! Every durable write leaves the derived views honest. The search index is
//! current and holds the write, or reads as stale; the graph projection is
//! rebuilt from the write, or reads as stale. Neither may claim to be current
//! while it misses a write.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::support::{TestRepo, TestRuntimeStore, mem_bin, temp_path};

fn json(output: &str) -> Value {
    serde_json::from_str(output).unwrap_or_else(|error| panic!("json {output:?}: {error}"))
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_identity(dir: &Path) {
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

fn memories_revision(home: &Path) -> String {
    let conn =
        Connection::open_with_flags(home.join("memory.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open store read-only");
    conn.query_row(
        "SELECT value FROM metadata WHERE key = 'memories_revision'",
        [],
        |row| row.get(0),
    )
    .expect("memories revision")
}

fn indexed_revision(home: &Path) -> Option<String> {
    let meta = fs::read_to_string(home.join("index/search/meta.json")).ok()?;
    json(&meta)["payload"].as_str().map(str::to_string)
}

fn names(output: &str) -> BTreeSet<String> {
    json(output)
        .as_array()
        .expect("memory list")
        .iter()
        .filter_map(|memory| memory["name"].as_str().map(str::to_string))
        .collect()
}

/// What a scenario's write must look like through the index afterwards.
struct Probe {
    query: &'static str,
    name: &'static str,
    found: bool,
}

const fn finds(query: &'static str, name: &'static str) -> Option<Probe> {
    Some(Probe {
        query,
        name,
        found: true,
    })
}

const fn misses(query: &'static str, name: &'static str) -> Option<Probe> {
    Some(Probe {
        query,
        name,
        found: false,
    })
}

fn assert_views_honest(repo: &TestRepo, label: &str, probe: Option<&Probe>) {
    assert_eq!(
        indexed_revision(repo.path()).as_deref(),
        Some(memories_revision(repo.path()).as_str()),
        "{label}: a durable write must leave the search index current"
    );
    if let Some(probe) = probe {
        let found = names(&repo.run(&["query", probe.query, "--scope", "all", "--no-touch"]));
        assert_eq!(
            found.contains(probe.name),
            probe.found,
            "{label}: query {:?} returned {found:?}",
            probe.query
        );
    }

    let stats = json(&repo.run(&["graph", "stats"]));
    if stats["dirty"] == false {
        let served = json(&repo.run(&["graph", "export"]));
        repo.run(&["graph", "rebuild"]);
        let rebuilt = json(&repo.run(&["graph", "export"]));
        assert_eq!(
            served, rebuilt,
            "{label}: the projection read as fresh but differs from a rebuild"
        );
    }
}

const WORKFLOW: &str = "schema_version: 1\ngoal: Keep derived views honest.\ntriggers:\n  - derived view check\nsteps:\n  - id: check\n    manual: compare the views\nstop_conditions:\n  - a view drifts\n";

#[test]
fn every_durable_write_leaves_the_derived_views_honest() {
    // A second store supplies a bundle and a database to merge.
    let source = TestRepo::new("derived-views-source");
    source.run(&["init"]);
    source.run(&[
        "save",
        "--name",
        "bundled_note",
        "--content",
        "Trigger: obsidian work. Action: check obsidian first. Why: obsidian breaks.",
        "--force",
    ]);
    let bundle = source.join("source.tgz");
    source.run(&["bundle", "export", bundle.to_str().expect("bundle path")]);
    source.run(&[
        "save",
        "--name",
        "merged_note",
        "--content",
        "Trigger: marble work. Action: check marble first. Why: marble breaks.",
        "--force",
    ]);
    let source_db = source.join("memory.db");

    let repo = TestRepo::new("derived-views");
    repo.run(&["init"]);
    repo.run(&[
        "save",
        "--name",
        "derived_base",
        "--content",
        "Trigger: basalt work. Action: check basalt first. Why: basalt breaks.",
        "--force",
    ]);
    repo.run(&[
        "save",
        "--type",
        "workflow",
        "--name",
        "derived_runbook",
        "--tags",
        r#"["workflow:derived"]"#,
        "--content",
        WORKFLOW,
    ]);
    repo.run(&[
        "save",
        "--name",
        "derived_expired",
        "--expires-at",
        "2020-01-01T00:00:00Z",
        "--content",
        "Trigger: slate work. Action: check slate first. Why: slate broke.",
        "--force",
    ]);
    fs::create_dir_all(repo.join("artifacts/scripts")).expect("artifact dir");
    fs::write(
        repo.join("artifacts/scripts/helper.sh"),
        "#!/bin/sh\necho helper\n",
    )
    .expect("artifact file");
    let import_file = repo.join("import.json");
    fs::write(
        &import_file,
        r#"[{"name":"derived_imported","content":"Trigger: cobalt work. Action: check cobalt first. Why: cobalt breaks."}]"#,
    )
    .expect("import file");
    let graph_payload = repo.join("edges.json");
    fs::write(
        &graph_payload,
        r#"{"schema_version":1,"edges":[
            {"source":"derived_base","target":"derived_runbook","relation":"procedure_for","confidence":"INFERRED","evidence":"The runbook checks what the base note asks for."},
            {"source":"derived_base","target":"derived_imported","relation":"same_theme","confidence":"INFERRED","evidence":"Both notes describe a material check."}
        ]}"#,
    )
    .expect("graph payload");

    let path = |path: &Path| path.to_str().expect("utf-8 path").to_string();
    let mut covered = BTreeSet::new();
    let mut edge_ids: Vec<String> = Vec::new();
    let mut ambiguity_id = String::new();

    // (operation, invocation, what the index must show afterwards). The order
    // matters: later steps use what earlier ones wrote.
    let scenarios: Vec<(&str, Vec<String>, Option<Probe>)> = vec![
        ("init", vec!["init".into()], finds("basalt", "derived_base")),
        (
            "migrate",
            vec!["migrate".into()],
            finds("basalt", "derived_base"),
        ),
        (
            "save",
            [
                "save",
                "--name",
                "derived_saved",
                "--content",
                "Trigger: zirconium work. Action: check zirconium. Why: it breaks.",
                "--force",
            ]
            .map(String::from)
            .to_vec(),
            finds("zirconium", "derived_saved"),
        ),
        (
            "update",
            [
                "update",
                "derived_saved",
                "--content",
                "Trigger: tungsten work. Action: check tungsten. Why: it breaks.",
            ]
            .map(String::from)
            .to_vec(),
            finds("tungsten", "derived_saved"),
        ),
        (
            "supersede",
            [
                "supersede",
                "derived_saved",
                "derived_successor",
                "--content",
                "Trigger: vanadium work. Action: check vanadium. Why: it breaks.",
            ]
            .map(String::from)
            .to_vec(),
            finds("vanadium", "derived_successor"),
        ),
        (
            "delete",
            ["delete", "derived_successor"].map(String::from).to_vec(),
            misses("vanadium", "derived_successor"),
        ),
        (
            "query",
            ["query", "basalt", "--touch"].map(String::from).to_vec(),
            finds("basalt", "derived_base"),
        ),
        (
            "import",
            vec!["import".into(), path(&import_file)],
            finds("cobalt", "derived_imported"),
        ),
        (
            "bundle.import",
            vec![
                "bundle".into(),
                "import".into(),
                path(&bundle),
                "--merge".into(),
            ],
            finds("obsidian", "bundled_note"),
        ),
        (
            "merge",
            vec!["merge".into(), path(&source_db)],
            finds("marble", "merged_note"),
        ),
        (
            "workflow.record",
            [
                "workflow",
                "record",
                "derived_runbook",
                "--result",
                "success",
            ]
            .map(String::from)
            .to_vec(),
            None,
        ),
        (
            "artifact.add",
            [
                "artifact",
                "add",
                "artifacts/scripts/helper.sh",
                "--kind",
                "script",
                "--name",
                "helper_script",
            ]
            .map(String::from)
            .to_vec(),
            None,
        ),
        (
            "artifact.update",
            ["artifact", "update", "helper_script", "--checksum"]
                .map(String::from)
                .to_vec(),
            None,
        ),
        (
            "artifact.remove",
            ["artifact", "remove", "helper_script"]
                .map(String::from)
                .to_vec(),
            None,
        ),
        (
            "graph.ingest",
            vec![
                "graph".into(),
                "ingest".into(),
                path(&graph_payload),
                "--pending-inferred".into(),
            ],
            None,
        ),
        ("graph.accept", Vec::new(), None),
        ("graph.reject", Vec::new(), None),
        (
            "ambiguity.add",
            [
                "ambiguity",
                "add",
                "--query",
                "which material note",
                "--memory-ids",
                r#"["derived_base","derived_imported"]"#,
            ]
            .map(String::from)
            .to_vec(),
            None,
        ),
        (
            "ambiguity.resolve",
            Vec::new(),
            misses("cobalt", "derived_imported"),
        ),
        (
            "audit",
            ["audit", "--fix"].map(String::from).to_vec(),
            misses("slate", "derived_expired"),
        ),
        (
            "gc",
            ["gc", "--days", "0"].map(String::from).to_vec(),
            misses("cobalt", "derived_imported"),
        ),
        ("sync", vec!["sync".into()], finds("basalt", "derived_base")),
    ];

    for (operation, mut args, probe) in scenarios {
        match operation {
            "graph.accept" => args = vec!["graph".into(), "accept".into(), edge_ids[0].clone()],
            "graph.reject" => args = vec!["graph".into(), "reject".into(), edge_ids[1].clone()],
            "ambiguity.resolve" => {
                args = [
                    "ambiguity",
                    "resolve",
                    ambiguity_id.as_str(),
                    "--keep",
                    "derived_base",
                    "--soft-delete-others",
                ]
                .map(String::from)
                .to_vec();
            }
            "sync" => {
                git(repo.path(), &["init", "-q", "-b", "main"]);
                git_identity(repo.path());
            }
            _ => {}
        }
        let arguments = args.iter().map(String::as_str).collect::<Vec<_>>();
        let mut inspect = vec!["operation", "inspect", "--store-exists", "--"];
        inspect.extend(&arguments);
        let effect = json(&repo.run(&inspect));
        assert_eq!(
            effect["effect"]["durable_write"], true,
            "{operation}: the scenario must exercise a durable write"
        );

        // Start from views that are current, so a write that leaves them
        // behind cannot hide behind an earlier staleness.
        repo.run(&["graph", "rebuild"]);
        let output = repo.run(&arguments);
        match operation {
            "graph.ingest" => {
                edge_ids = json(&output)["results"]
                    .as_array()
                    .expect("ingest results")
                    .iter()
                    .map(|result| result["id"].as_str().expect("edge id").to_string())
                    .collect();
                assert_eq!(edge_ids.len(), 2, "ingest: {output}");
            }
            "ambiguity.add" => {
                let id = &json(&output)["id"];
                ambiguity_id = id.as_str().map_or_else(|| id.to_string(), str::to_string);
            }
            _ => {}
        }
        assert_views_honest(&repo, operation, probe.as_ref());
        covered.insert(operation);
    }

    // Every operation that can write the store durably has a scenario above.
    let operations = json(&repo.run(&["operation", "list"]));
    for operation in operations["operations"].as_array().expect("operations") {
        let id = operation["id"].as_str().expect("operation id");
        if covered.contains(id) || id.starts_with("operation.") {
            continue;
        }
        let mut inspect = vec!["operation", "inspect", "--store-exists", "--"];
        inspect.extend(id.split('.'));
        inspect.extend(inspect_arguments(id));
        let effect = json(&repo.run(&inspect));
        assert_eq!(
            effect["effect"]["durable_write"], false,
            "{id} writes the store durably; add a scenario for it to this test"
        );
    }
}

/// Arguments that make an invocation of a read-only operation parse.
fn inspect_arguments(operation: &str) -> &'static [&'static str] {
    match operation {
        "query" | "show" | "history" | "workflow.show" | "workflow.find" | "workflow.new"
        | "artifact.show" | "graph.explain" | "graph.query" => &["x"],
        "graph.path" => &["a", "b"],
        "workflow.validate" => &["workflow.yaml"],
        "bundle.export" | "bundle.inspect" => &["store.tgz"],
        "schema.print" => &["prime-v1"],
        _ => &[],
    }
}

fn node_ids(home_export: &Value) -> BTreeSet<String> {
    home_export["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter_map(|node| node["id"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn a_pull_makes_the_projection_stale_even_when_only_artifacts_changed() {
    let bare = temp_path("derived-views-remote");
    fs::create_dir_all(&bare).expect("bare dir");
    git(&bare, &["init", "--bare", "-q", "-b", "main"]);
    let remote = bare.to_str().expect("remote path").to_string();

    let a = TestRuntimeStore::new("derived-views-a");
    a.run(&["init"]);
    git(a.home(), &["init", "-q", "-b", "main"]);
    git_identity(a.home());
    git(a.home(), &["remote", "add", "origin", &remote]);
    a.run(&[
        "save",
        "--name",
        "shared_note",
        "--content",
        "Trigger: quartz work. Action: check quartz. Why: quartz breaks.",
        "--force",
    ]);
    a.run(&["sync", "--push"]);

    let b = TestRuntimeStore::new("derived-views-b");
    fs::remove_dir_all(b.home()).expect("clear clone target");
    git(
        b.home().parent().expect("parent"),
        &["clone", "-q", &remote, b.home().to_str().expect("home")],
    );
    git_identity(b.home());
    b.run(&["graph", "rebuild"]);
    assert_eq!(json(&b.run(&["graph", "stats"]))["dirty"], false);

    // Only the artifact manifest changes: memory.db, and with it the graph
    // revision, stays as it was.
    fs::create_dir_all(a.home().join("artifacts/scripts")).expect("artifact dir");
    fs::write(
        a.home().join("artifacts/scripts/helper.sh"),
        "#!/bin/sh\necho helper\n",
    )
    .expect("artifact file");
    a.run(&[
        "artifact",
        "add",
        "artifacts/scripts/helper.sh",
        "--kind",
        "script",
        "--name",
        "helper_script",
    ]);
    a.run(&["sync", "--push"]);

    let report = json(&b.run(&["sync"]));
    assert_eq!(report["pulled"], true, "sync: {report}");
    assert_eq!(
        json(&b.run(&["graph", "stats"]))["dirty"],
        true,
        "a pull that changed only artifacts must still leave the projection stale"
    );
    let explained = json(&b.run(&["graph", "explain", "artifacts/scripts/helper.sh"]));
    assert_eq!(explained["status"], "ok", "explain: {explained}");

    // Both sides change memories: the pull takes the semantic merge path.
    a.run(&[
        "save",
        "--name",
        "a_note",
        "--content",
        "Trigger: garnet work. Action: check garnet. Why: garnet breaks.",
        "--force",
    ]);
    a.run(&["sync", "--push"]);
    b.run(&[
        "save",
        "--name",
        "b_note",
        "--content",
        "Trigger: jasper work. Action: check jasper. Why: jasper breaks.",
        "--force",
    ]);
    b.run(&["graph", "rebuild"]);
    assert_eq!(json(&b.run(&["graph", "stats"]))["dirty"], false);

    let report = json(&b.run(&["sync"]));
    assert_eq!(report["merge"]["status"], "merged", "sync: {report}");
    assert_eq!(json(&b.run(&["graph", "stats"]))["dirty"], true);
    let nodes = node_ids(&json(&b.run(&["graph", "export"])));
    assert!(nodes.contains("memory:a_note"), "nodes: {nodes:?}");
    let found = names(&b.run(&["query", "garnet", "--scope", "all", "--no-touch"]));
    assert!(found.contains("a_note"), "query: {found:?}");
}

/// Kill `mem save` after its SQLite commit and before its index update, the
/// way a crash or a power loss would.
#[cfg(unix)]
#[test]
fn a_crash_between_the_commit_and_the_index_update_leaves_the_index_stale() {
    use std::time::{Duration, Instant};

    let repo = TestRepo::new("derived-views-crash");
    repo.run(&["init"]);
    let marker = repo.join("index/search/.mnemark-index-version");
    let saved_marker = repo.join("index-version-marker");
    fs::rename(&marker, &saved_marker).expect("move the index marker away");
    let mkfifo = Command::new("mkfifo")
        .arg(&marker)
        .status()
        .expect("mkfifo");
    assert!(mkfifo.success());

    // Reading the marker blocks on the FIFO, which holds the save between
    // its commit and its index update.
    let content = "Trigger: zirconium crash. Action: handle zirconium. Why: zirconium matters.";
    let mut child = Command::new(mem_bin())
        .arg("--home")
        .arg(repo.path())
        .args([
            "save",
            "--name",
            "crash_note",
            "--content",
            content,
            "--force",
        ])
        .env_remove("MNEMARK_HOME")
        .spawn()
        .expect("spawn save");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let conn =
            Connection::open_with_flags(repo.join("memory.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .expect("open store read-only");
        let committed: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE name = 'crash_note')",
                [],
                |row| row.get(0),
            )
            .expect("look for the committed row");
        if committed {
            break;
        }
        assert!(
            child.try_wait().expect("poll save").is_none(),
            "save exited before it reached the index"
        );
        assert!(Instant::now() < deadline, "save never committed");
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().expect("kill save");
    child.wait().expect("reap save");
    fs::remove_file(&marker).expect("remove the FIFO");
    fs::rename(&saved_marker, &marker).expect("restore the index marker");

    let stale = repo.run_fail(&["query", "zirconium", "--no-touch"]);
    assert!(
        stale.contains("search index is stale"),
        "a query must not answer from an index that missed a committed write: {stale}"
    );
    let duplicate = json(&repo.run(&["save", "--name", "crash_note_again", "--content", content]));
    assert_eq!(duplicate["status"], "similar_found", "save: {duplicate}");
    let found = names(&repo.run(&["query", "zirconium", "--no-touch"]));
    assert!(found.contains("crash_note"), "query: {found:?}");
}
