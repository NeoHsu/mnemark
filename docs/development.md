# Development

Read [`agent-reference.md`](agent-reference.md) before changing this repository.
It owns safety and task-routing instructions; this guide owns tools, CI topology,
and implementation notes.

## Setup and source runs

`mise.toml` pins Rust, Python, linters, security tools, and Cargo utilities.
Native SQLite, compression, and TLS dependencies use Xcode Command Line Tools on
macOS, Clang or GCC on Linux, and MSVC Build Tools on Windows. Zig is not a
repository prerequisite.

```bash
mise install
cargo run -p mnemark --bin mem -- --help
```

Do not use a real private store. A mutating source run must pass an isolated
`--home` path.

A clean build downloads the CC-CEDICT dictionary source from `lindera.dev`; to
build without access to that host, see
[Release build and qualification](#release-build-and-qualification).

## Validation tasks

Run the canonical pull-request gate:

```bash
mise run check:pr
```

Use `mise tasks` to inspect its exact current commands. Focused entry points are:

| Task | Purpose |
| --- | --- |
| `mise run check:fast` | Formatting, Clippy, and focused contract tests |
| `mise run contract:check` | CLI surface, schemas, effects, docs, and skill lockstep |
| `mise run test:nextest` | Workspace tests plus doctests |
| `mise run coverage` | LCOV generation and the 86% line floor |
| `mise run eval:retrieval` | Release build plus deterministic retrieval fixture |
| `mise run eval:agent-reference` | Synthetic agent-trace checker self-test |
| `mise run size:check` | 50 MiB release binary budget |
| `mise run production-check` | Complete clean-tree release gate |

Workflow or shell changes additionally run:

```bash
scripts/check-workflows.sh
shellcheck scripts/*.sh
```

The source-hygiene gate rejects runtime databases, indexes, lock/WAL/SHM files,
and bundle-replacement state without reading database content. Dirty-tree
release overrides do not bypass it.

## CI topology

The source-controlled workflows are configured to run:

- stable Linux checks with sccache and nextest;
- Rust 1.100.1 MSRV verification;
- Rust 1.100.1 Linux/macOS/Windows native release verification;
- an 86% line-coverage floor with retained LCOV;
- release build, binary-size, smoke, recovery, retrieval, and bounded benchmark
  checks;
- Git history/current-source secret scans, Python lint, dependency policy,
  unused-dependency checks, and workflow security audit;
- cargo-dist PR upload jobs that build real archives/installers and execute the
  host-compatible archived binary without publishing.

Workflow configuration is not proof that an unpushed commit passed. Evidence
must identify the exact commit and artifact run.

## Release build and qualification

```bash
scripts/build-release.sh
python3 scripts/check-binary-size.py
scripts/smoke-release.sh
```

`build-release.sh` ignores only inherited `CC="zig cc"`, `CXX="zig c++"`, or
`AR="zig ar"` on native macOS. It verifies the pinned CC-CEDICT input after
Cargo completes: `.cargo/config.toml` sets
`LINDERA_BUILD_DICTIONARY_FROM_SOURCE` so Lindera builds the dictionary from its
source archive instead of fetching a prebuilt one, and
`scripts/check-cjk-dictionary.py` checks that archive's SHA-256. When a Lindera
upgrade changes the archive, match the name and hash in that script, and the
name below, to `lindera-cc-cedict`'s `build.rs`.

A build of the dictionary crate downloads that archive from `lindera.dev`.
Where that host is out of reach, serve the archive from a mirror: fetch
`https://lindera.dev/CC-CEDICT-MeCab-0.1.0-20261021.tar.gz` on a machine that
can, check it, and serve its directory over HTTP, here from the build machine:

```bash
mirror=/path/to/directory/with/the/archive
python3 scripts/check-cjk-dictionary.py \
  --archive "$mirror/CC-CEDICT-MeCab-0.1.0-20261021.tar.gz"
python3 -m http.server 8765 --bind 127.0.0.1 --directory "$mirror" &
server=$!
LINDERA_BUILD_DICTIONARY_SOURCE_BASE_URL=http://127.0.0.1:8765 \
  scripts/build-release.sh
kill "$server"
```

Lindera then downloads `<base URL>/<archive name>` instead of the `lindera.dev`
URL, never falling back to it, and checks the same pinned SHA-256; the variable
works the same way for `cargo build` and `cargo test`. The URL must be `http` or
`https`, without credentials, a query, or a fragment. The archive still lands in
the Cargo target directory, where the release check finds it.
`LINDERA_BUILD_DICTIONARY_PUBLISHED_BASE_URL` does not help: it mirrors only the
prebuilt dictionaries that this build skips. `LINDERA_BUILD_DICTIONARY_CACHE_DIR`,
an absolute path, keeps the archive and the built dictionary across
`cargo clean` for development builds, but it moves the archive out of the
target directory, so leave it unset for `scripts/build-release.sh`.

The recovery smoke validates bundle restore, durable
memory/workflow/artifact/graph state, corruption rejection, migration preview,
and a network-free local sync checkpoint.

A release candidate also requires a unique version, a dated changelog heading,
a clean tree, and the complete gate. Write the release notes under
`## [Unreleased — <version>]`, then advance every versioned surface in
lockstep; `--release-date` dates that changelog entry:

```bash
scripts/bump-version.py <version> --release-date <YYYY-MM-DD>
python3 scripts/check-skill-version.py
RELEASE_TAG=v<version> scripts/check-release-readiness.sh
```

`bump-version.py` writes nothing unless every edit applies, and it refuses
while another tracked file still names the previous version: add that file to
its `PINNED_FILES` or reword the mention. Without `--release-date` it opens the
`Unreleased` entry for a development bump.

`ALLOW_DIRTY=1`, `REQUIRE_AUX_TOOLS=0`, and `RUN_BENCHMARK=0` are bounded
development options and cannot qualify a release. Tagging, pushing, and
publishing require explicit approval. See
[Production Operations](production.md) for deployment and rollback evidence.

## Benchmarks and evaluation

The scale benchmark uses isolated stores and records binary, protocol, commit,
platform, sample schedule, correctness, latency, RSS, and artifact sizes:

```bash
scripts/benchmark-scale.sh
```

Use `SCALES="100 1000"` only for bounded development. Published performance
claims require the full protocol and retained JSON described in
[Performance](performance.md).

Retrieval-affecting changes run:

```bash
mise run eval:retrieval
```

Agent-policy changes update the versioned action-trace cases and run:

```bash
mise run eval:agent-reference
```

Synthetic traces validate the evaluator only. Live evidence must identify the
platform, model, adapter, CLI, skill, fixture hash, and actual tool calls, then
pass `scripts/evaluate-agent-behavior.py --require-live`. See
[Evaluation](evaluation.md).

## Implementation notes

### Read-only query default

Ordinary query is no-touch and lock-free. `--touch` writes access telemetry;
`--repair-index` explicitly permits rebuildable index repair. The hidden
`--no-touch` flag is only a compatibility no-op.

### Read-only store fallbacks

`mem_core::db::open_read_only_database` serves every read-only SQLite open. It
retries as an immutable snapshot only after a probe read fails with
`SQLITE_CANTOPEN` or `SQLITE_READONLY_DIRECTORY`, and it refuses a non-empty
`-wal` file first. The Tantivy search reader switches to its lock-free
`ReadOnlyDirectory` only when taking the meta lock fails with `PermissionDenied`
or `ReadOnlyFilesystem`. Keep both fallbacks behind those specific errors so
that writable stores keep SQLite locking and the Tantivy meta lock. The
integration test `read_only_store` removes write permission from a whole store
and compares its files before and after the read commands.

### YAML dependency

The workspace aliases the maintained `serde_yaml_ng` fork as `serde_yaml` in
`Cargo.toml`. It still depends on `unsafe-libyaml`, which RustSec lists as
unmaintained (RUSTSEC-2024-0449, informational, no known vulnerability).
`deny.toml` and `.cargo/audit.toml` ignore that advisory with the reason; change
both together. Replacing the parser, for example with `serde-saphyr`, needs its
own compatibility pass over workflow YAML. Even then `Cargo.lock` keeps
`serde_yaml_ng` through Lindera's optional `lindera-analysis`, which mnemark
does not build, so `cargo audit` reports the advisory until Lindera drops it.

### Index state and schema version

Derived views are checked against revisions, never against flags. Triggers that
`crates/mem-core/src/db/revision.rs` installs replace `memories_revision` and
`graph_revision` in `metadata` inside every write that changes what a view
reads. `TRACKED_MEMORY_COLUMNS` there lists the memory columns that count; a
test fails when a new column is neither tracked nor named as untracked, so
decide for each new column whether a change to it must reach the views. The
search index stores the `memories_revision` it reflects in its Tantivy commit
payload (`crates/mem-core/src/index.rs`); the graph projection in
`index/graph.db` stores the `graph_revision`, the manifest digest, and its
schema version (`crates/mem-core/src/graph/projection_db.rs`).

A durable write goes through `memory_index::durable_write`, which captures the
memory ids the transaction changed with TEMP triggers and returns an
`IndexUpdate`; apply it after the commit with `finish_committed_index_write`.
An update that cannot run incrementally rebuilds the index. A new source table
for a view needs revision triggers too: add it to `GRAPH_SOURCE_TABLES` or
extend the trigger list, and the store schema validation that accepts them.

Tantivy artifacts carry `index/search/.mnemark-index-version`, owned by
`INDEX_SCHEMA_VERSION` in `crates/mem-core/src/search_index.rs`.

Bump it when indexed fields, field options, tokenizer behavior, normalization,
indexed content, or required ranking/filtering fields change. Do not bump it for
query-time boosts, fuzzy construction, SQLite-only filtering, or CLI output.

### Write-domain boundary

CLI/import adapters construct versioned wire requests in
`crates/mem-core/src/memory_domain.rs`. Validation and normalization produce a
`SaveRequest`; only that type reaches trust-aware persistence and returns a
`SaveOutcome`. The other memory writes persist through
`memory_domain/lifecycle.rs`: update, supersede, soft and hard delete, access
records, garbage collection, audit repairs, and ambiguity resolution. A
database merge validates the other store and persists through
`crates/mem-core/src/merge.rs`. No `mem-cli` handler writes a durable table
itself; file input, similarity orchestration, index completion, and output
rendering remain there, and so, for now, do the version and trust checks of
update, supersede, and delete.

`mem_core::db` and `mem_core::util` export only what `mem-cli` uses; the rest is
`pub(crate)`. Export an item when the CLI needs it, not in advance.

Memory types, sources, and confidence levels are enums in
`crates/mem-core/src/vocabulary.rs`. Rows and JSON keep them as text; the CLI
value parsers, save validation, and trust weights read the enums, and a test
fails when a `memories` table CHECK list in the schema or a migration differs.

### Test topology

`mem-cli` disables automatic per-file integration targets.
`tests/integration.rs` links acceptance modules through one shared `TempDir`
harness; `doc_drift` remains an explicit separate target. Parsers of outside
input have mutation tests: JSON import records, workflow YAML, semantic edge
payloads, and merge sources in `crates/mem-core/src/input_mutation_tests.rs`
(proptest), and bundle unpacking in `crates/mem-cli/src/commands/bundle/archive.rs`.
They require an error instead of a panic or an escape; they are not
coverage-guided fuzzing. Filter focused runs, for example:

```bash
cargo test -p mnemark --test integration setup::
```

### Bulk operations

JSON import and DB merge feed changed records to one Tantivy writer in bounded
batches instead of committing once per row.

### Workflow modules

`crates/mem-core/src/workflow.rs` is the façade for schema validation and intent
ranking. Keep artifact-reference checks in `workflow/artifacts.rs` and
fail-closed rendering in `workflow/checklist.rs`. Core never executes workflow
commands.

### Graph modules

`crates/mem-core/src/graph.rs` is the façade:

- `model.rs` — public graph types;
- `ids.rs` — stable node identifiers;
- `store.rs` — shared projection rows and stats;
- `projection_db.rs` — the projection database in `index/graph.db`, its
  attachment to a `memory.db` connection, and the build record that decides
  whether it is fresh;
- `query/` — resolution, traversal, path, export, and candidates;
- `materialize/` — deterministic rebuild and extraction;
- `health.rs` — audit and health reports;
- `semantic.rs` and `semantic/` — durable persistence, the validation rules
  that ingest and merge share (`semantic/validation.rs`), ingest, merge,
  projection, and review.

Shared primitives belong in `ids` or `store`; semantic code must not depend back
on deterministic materialization. Add behavior to the narrowest module instead
of growing a façade.
