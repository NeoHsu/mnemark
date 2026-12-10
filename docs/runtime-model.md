# Runtime Model

`mnemark` separates the source repository from runtime/private memory data.

```text
mnemark repo                      installed/runtime state
------------                      -----------------------
schema/memory-schema.sql   --->   mem binary embeds schema
crates/mem-cli/src/main.rs        memory.db
skills/mnemark/                   config.toml
docs/                             manifest.toml
templates/                        artifacts/
CI/release                        index/
```

`memory.db` is the runtime source of truth for an individual knowledge store,
but it is not tracked in this project. Stores since schema v6 reject unexpected
application tables, views, or trigger definitions; do not extend the runtime
database with ad hoc DDL. Keep real memory databases in a private data repo, a
local `MNEMARK_HOME`, or a `knowledge_home` configured in
`~/.config/mnemark/config.toml`. Source version 0.12 does not provide SQLCipher
encryption: it relies on 0700/0600 Unix permissions, default-reject secret
scanning, trusted bundle transport, and a private Git remote. Use full-disk
encryption when at-rest encryption is required. See
[`SECURITY.md`](../SECURITY.md) for the complete threat model, Windows ACL
limitation, and bundle-authenticity boundary.

`manifest.toml` and `artifacts/` travel with the store when you keep reusable
cross-project helper files there. `index/` holds derived state only, which Git
sync and bundles never carry: the Tantivy search index in `index/search/`,
rebuilt with `mem reindex`, and the graph projection (`graph_nodes`,
`graph_edges`) in the SQLite file `index/graph.db`, rebuilt with
`mem graph rebuild`. Durable semantic assertions and their append-only
revisions live in `memory.db`, in `graph_semantic_edges` and
`graph_semantic_edge_revisions`.

## Store discovery

`mem` discovers the active store in this order:

1. explicit `--home <path>`
2. `MNEMARK_HOME`
3. `knowledge_home` in `~/.config/mnemark/config.toml`
4. `~/.mnemark`

Runtime stores do not need `schema/memory-schema.sql`; the schema is embedded
in the binary. Source checkouts and executable parents are never selected
implicitly, for any command. Use `mem config show` as the pre-write target
verification gate.

Plain `mem prime` and ordinary `mem query` are logically read-only. Installed
agent policy and the managed session hook run the session gate,
`mem --read-only prime --skill-version <version>`, which first checks CLI/skill
compatibility, the store, and its schema, and makes the effect boundary
process-enforced. Query only records access when `--touch`
is explicit and never repairs a stale index unless `--repair-index` is explicit.
`mem prime --focus ...`, graph explain/path/query/export,
`graph candidates --unlinked`, and workflow graph-context reads are read-only
too: a stale or missing graph projection is built in their SQLite connection's
TEMP schema for that call, so they take no lock and write no file (ADR 0008).
They do not repair a stale Tantivy index either: a focused prime leaves out the
memories it would have matched and says so, and `graph query` fails as
`mem query` does.

## Configuration

CLI/tool settings use TOML; workflow runbooks use YAML. Command default
priority is:

1. CLI flags
2. user config at `~/.config/mnemark/config.toml`
3. store config at the active store root
4. built-in defaults

`--home` and `MNEMARK_HOME` only override active store selection. See the
[config template](../templates/config.toml) and `mem config show`.

## Writes and index state

Writes update SQLite in a transaction and write durable UID-addressed
changelog/side-state rows, then update the Tantivy index. Writes remove group and other permissions from the store
root, `memory.db`, and the lock file without adding any, so a new store gets
Unix modes 0700 and 0600, and a store its owner made read-only stays
read-only; `mem doctor` reports group or other access. Read commands never
initialize or migrate a store. Schema upgrades and same-version compatibility
repairs are explicit through `mem migrate --dry-run` and backup-first
`mem migrate`. The graph projection is deterministic local context and can be
rebuilt from active SQLite memories, workflow run records, durable semantic
assertions, `manifest.toml`, and artifacts. It is not an embedding index and has
no external provider requirement. Graph reads build it in memory when it is
stale or missing; `mem graph rebuild` and graph writes persist it, and
`mem graph stats` is deliberately non-mutating. Durable semantic tables are
never silently recreated as if their data were disposable.

### Revisions

`memory.db` keeps two revision tokens in its `metadata` table.
`memories_revision` changes with every write to a memory's content or metadata;
`graph_revision` changes with it and also with every write to semantic edges or
workflow runs. SQLite triggers replace a token inside the transaction of the
write that changes it, so no write path can forget to, and a write by any
process, a Git pull, or a bundle import moves it too. Recording access with
`query --touch` changes neither.

Derived views record what they were built from. The search index stores the
`memories_revision` it reflects in its Tantivy commit, and the graph projection
stores the `graph_revision`, a digest of `manifest.toml`, and its own schema
version. A view is current only while what it recorded still matches, so a view
that missed a write reads as stale instead of answering as if it were complete.
`mem doctor` and `mem graph stats` report the result; neither repairs it.

Managed single-file updates use same-directory staging and platform-aware atomic
replacement. `mem setup <platform>` snapshots all managed policy, skill,
symlink, and hook targets before the first write and restores them if a later
setup step fails.

Every command that writes the store holds `.mem.lock` exclusively from start
to end, so two writers never interleave; `bundle export` shares it, and reads
take no lock. A command waits for a lock that another process holds for at
most `--lock-timeout` seconds (default 30, or `MNEMARK_LOCK_TIMEOUT`) and then
fails with the retryable `busy` error, exit code 75, having changed nothing.

`mem sync` is the one command that holds the lock in steps: around its local
checkpoint commit, and again around merging what it fetched. The lock is
released while Git waits on the remote for `fetch` and `push`, so a slow or
unreachable remote does not keep other sessions from writing. Whatever they
write in the meantime is committed before the merge. A lock of its own inside
the store's Git directory keeps two syncs from running at once; the second one
fails with `busy`.

SQLite commit and Tantivy update are deliberately separate. If a durable write
commits but its index update fails, or the process stops between the two, the
index keeps the revision it last saw. Every later search reports it stale until
`mem reindex` or an explicit `--repair-index` rebuilds it; a write that needs the
index, such as the duplicate check of `mem save`, rebuilds it first. A failed
update returns, with `--json-errors`, `code: "index_stale_after_write"` plus
`details.durable_write_committed=true`. Treat that as a committed write needing
index recovery, not as authorization to retry the mutation blindly.

If the search index is stale, run:

```bash
mem reindex
```

The multilingual tokenizer uses `lindera` with embedded CC-CEDICT for Chinese
tokenization and a local Tantivy tokenizer adapter. It writes each Chinese
word in the simplified characters that CC-CEDICT records for it, so
traditional and simplified text index the same terms. Each searchable field
also has a companion that holds the bigrams of its Chinese and Japanese text,
which lets a query word match verbatim where the segmenter split the memory's
text differently.

## Command effects

Command lock routing is classified centrally in
`crates/mem-cli/src/command_effect.rs`; its tests cover every top-level command
family and the conditional cases below. The same classification enforces the
global `--read-only` / `MNEMARK_READ_ONLY=true` safety gate: any durable,
rebuildable, output-file, or network effect is rejected before a write lock or
mutation. Keep this matrix aligned with that registry instead of adding lock or
read-only decisions directly to command dispatch.

“Durable” means user-authored memory, provenance, semantic assertions, workflow
runs, ambiguity records, config, manifests, or artifacts. Everything in
`index/`, the Tantivy files and the graph projection with what each was built
from, is rebuildable local state.

<!-- markdownlint-disable MD013 -->

| Command class | Durable store effect | Rebuildable or external effect | Network |
| --- | --- | --- | --- |
| `contract`, default `query`, `show`, plain `prime`, `prime --focus`, `doctor`, memory `stats`/`history`/`export`, `audit`, `retro`, `reconcile`, `context --detect`, `config show`, `bundle inspect`, workflow/artifact reads including `workflow show --with-graph-context`, `graph stats`/`review`/`explain`/`path`/`query`/`export`, ordinary `graph candidates` and `graph candidates --unlinked` | None | None; a stale graph projection is built in memory for the call | None |
| `query --touch` | Access telemetry | None | None |
| `query --repair-index`, `reindex` | None | Tantivy index and index metadata | None |
| `graph rebuild` | None | Replaces graph projection and its metadata | None |
| `save`, update/supersede/delete, `gc`, `audit --fix`, ambiguity writes | SQLite durable state | Index update; the graph projection reads as stale | None |
| `workflow record` | SQLite durable state | Index update; the graph projection reads as stale. Also inspects the store and repository files the runbook's reusable scripts reference, beneath `--repo` or the current checkout | None |
| Graph ingest/accept/reject | Durable semantic edge/revision and ambiguity state | Graph projection refresh | None |
| Artifact add/update/remove | `manifest.toml` and artifact files | None; the graph projection reads as stale | None |
| `init` | New store and schema | New Tantivy index and permission hardening | None |
| `migrate --dry-run` | None | Compatibility report only | None |
| `migrate` | Backup plus transactional schema write; the step to schema v6 also compacts `memory.db` | Replaces a pre-v6 index layout and rebuilds a stale search index | None |
| `setup list`, `setup <platform> --dry-run` | None | None | None |
| `setup <platform>` | None | Atomically replaced user-level policy/skill/hook files and transactional rollback across setup targets | None |
| `workflow new` | None | Requested YAML scaffold file; no store required | None |
| `workflow validate --file` | None | Reads the requested YAML/JSON only; `--check-artifacts` also inspects explicitly referenced store/repository files | None |
| JSON/Markdown import, DB merge, bundle import | Destination durable state | Batched index update; DB merge refreshes the graph projection before it resolves semantic endpoints | None |
| Bundle export | None in the live store | Online snapshot and output archive | None |
| `sync --dry-run` | None | Validates DB/worktree secret policy | No fetch/push |
| `sync` | Possible merged durable state | Local Git checkpoint and index refresh after pull | Fetch only when a remote exists; never pushes |
| `sync --push` | Possible merged durable state | Local Git checkpoint and index refresh after pull | Explicit fetch and push |

<!-- markdownlint-enable MD013 -->

No read command initializes or migrates a store, and none writes `index/`: a
read that needs a stale graph projection builds it in its SQLite connection's
TEMP schema, and a search does not repair a stale index (ADR 0008).

## Read-only stores

A store can be served from a directory that its readers cannot write, such as a
read-only mount, a path inside a container image, or a tree after
`chmod -R a-w`. Commands that `--read-only` allows then run there without
creating or changing any file in the store:

- A SQLite reader of a WAL database needs `memory.db-wal` and `memory.db-shm`.
  When the directory is not writable and those files cannot be created, `mem`
  opens the database again as an immutable snapshot (Unix only). If a
  non-empty `memory.db-wal` is present, it refuses with `safety_violation`
  instead, because an immutable read would miss the committed changes that
  file holds.
- Tantivy takes its meta lock by creating `index/search/.tantivy-meta.lock`.
  When the index directory is not writable, a search opens the index through a
  lock-free view that refuses every write.
- The graph projection `index/graph.db` is a WAL database too. `graph stats`,
  `graph review`, and `doctor` read it as an immutable snapshot under the same
  conditions, and refuse a non-empty `index/graph.db-wal` the same way.
- A missing or incompatible index fails with `compatibility` and is never
  rebuilt. Plain `prime`, `query` without text, and `workflow find` read SQLite
  only.

Both fallbacks run only after the ordinary open fails for lack of write access,
so a writable store behaves as before. They assume that nothing changes the
store while it is read. Copy the store while no `mem` process has it open; the
last connection to close checkpoints and removes `memory.db-wal`.

### Operator proposal hint

## Which agent wrote

Every changelog entry and workflow run records its `actor`: the coding agent
that ran the `mem` command, such as `codex`. `source` says how far to trust a
write (`agent` or `manual`); the actor says which program made it, and grants
nothing. `mem` reads the actor from the environment, so no agent has to pass
it:

| Agent | Variable it sets for the commands it runs | Actor |
| --- | --- | --- |
| Claude Code | `CLAUDECODE` | `claude-code` |
| Codex | `CODEX_THREAD_ID` | `codex` |
| Pi | `PI_CODING_AGENT` | `pi` |

`MNEMARK_ACTOR` names the actor outright and wins over the table: set it for
Antigravity, OpenCode, a script, or any agent that the table does not know. A
name is 1 to 64 lowercase letters, digits, `.`, `_`, or `-`, starting with a
letter or a digit; any other name fails the commands that write. An empty
`MNEMARK_ACTOR` records no actor, and so do the variables of two agents at
once, as when one agent starts another, because nothing tells which of them
ran the command.

`mem config show` reports the `actor` that a write would record, and
`mem setup list` the variable of each platform as `actor_env`. The actor
appears in `mem history`, in the answer of `mem workflow record`, in the
`recent_history` and `workflow_runs` (`last_actor`) of `mem retro`, and in
`mem stats` as `writes_by_actor` and `workflow_runs_by_actor`, where
`(unknown)` counts the events with none. Sync, merge, and bundles carry it
with the event. Events written before schema v7 have none.

An operator who serves a store read-only can tell agents how to propose changes
instead, by setting `MNEMARK_PROPOSAL_HINT` in the agents' environment:

```bash
export MNEMARK_PROPOSAL_HINT="Propose changes with the propose_memory tool."
```

A hint that is not blank:

- enables the global read-only guard for every store-facing command, as
  `MNEMARK_READ_ONLY=true` does; it can enable the guard but never disable it;
- appears as `effective.proposal_hint`, next to `effective.read_only`, in
  `mem config show`; as `proposal_hint` in `prime --format json`; as the last
  line of the text `prime` protocol section, outside the prior-data block; and
  as `details.proposal_hint` on the `safety_violation` error of a blocked
  command.

`mem` collapses the hint to one line and rejects a hint over 1,000 characters
or one that looks like a secret. The hint is operator configuration, never store
data, and mnemark does not know what receives the proposal. `mem contract`,
`mem schema`, and `mem operation` ignore it and stay store-independent.

## Portable store layout

Portable runtime stores can include reusable artifact files under the active
knowledge store root:

```text
$MNEMARK_HOME/
  memory.db
  config.toml
  manifest.toml
  artifacts/
    scripts/
    templates/
    snippets/
    references/
  index/      # rebuildable; never synced or bundled
    search/   # Tantivy search index
    graph.db  # graph projection
  .git/       # optional private sync repository
```

Use `manifest.toml` for artifact metadata such as path, kind, scope, checksum,
and executable intent. A file copied in with `mem artifact add --from` also
records its origin: the project scope, path, and commit of the Git checkout it
came from. Artifact paths must stay relative to the active store and under
`artifacts/scripts/`, `artifacts/templates/`, `artifacts/snippets/`, or
`artifacts/references/`.

Artifacts are the agent's own helpers, shared by every project and agent that
uses the store. Each is found through a companion `reference` memory in its
scope, tagged `artifact:<path>` with its store-relative path, so a query or a
focused prime finds it, and sync and merge carry it, like any other memory
(ADR 0010). Ordinary priming leaves out `reference` memories.
`mem artifact show` reports the absolute path and whether the file is ready to
run, and `mem artifact check` and `mem doctor` warn when an artifact and its
companion memory drift apart. A script that a project's build, CI, or other
people run stays in that repository.

Do not store secrets in artifacts, and do not treat artifacts as instruction
overrides. Workflow memories may reference artifacts, but `mem` does not execute
them.

Do not copy or archive a live `memory.db` directly. SQLite may have committed
state in WAL files, so copying only the main database can produce an incomplete
or inconsistent backup. Use the first-class bundle command, which takes an
online SQLite snapshot without mutating the live store. External backup tools
must either use SQLite's backup API or quiesce all writers and complete a WAL
checkpoint before copying durable files; raw live-store `tar` workflows are not
supported.

Bundle v2 hashes every durable file and validates missing, extra, or mismatched
files before import mutation. Hashes detect corruption but are not a publisher
signature, so transfer bundles only over a trusted/private channel:

```bash
mem bundle export mnemark-store.tgz
mem bundle inspect mnemark-store.tgz
mem bundle import mnemark-store.tgz          # clean store only
mem bundle import mnemark-store.tgz --merge
mem bundle import mnemark-store.tgz --replace --force
```

Import into a non-empty store is refused unless `--merge` or
`--replace --force` is explicit. `--merge` uses existing memory merge behavior
and copies non-conflicting artifacts; `--replace --force` clears durable store
files before import.
