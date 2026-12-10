# mem CLI Guide

This guide documents source version `0.12.0`. `mem setup <platform>` installs the
skill embedded in that binary, so skill and CLI remain exactly matched. Run the
session gate in `SKILL.md` before using this guide; the `latest` installer may
lag behind source `main`.

This reference keeps only dynamic discovery, high-risk state semantics, and
recovery behavior. Use the exact binary for ordinary syntax instead of relying
on a copied flag catalog:

```bash
mem --help
mem contract
mem schema list
mem operation list
```

## Command discovery index

The following leaf commands are the complete discoverable surface for this
source version. Select only the relevant command and run its `--help`; do not
load unrelated command families into the task context.

```bash
mem init --help
mem migrate --help
mem save --help
mem query --help
mem show --help
mem prime --help
mem doctor --help
mem sync --help
mem update --help
mem supersede --help
mem delete --help
mem reindex --help
mem context --help
mem config show --help
mem contract --help
mem schema list --help
mem schema print --help
mem operation list --help
mem operation inspect --help
mem setup list --help
mem setup claude-code --help
mem setup codex --help
mem setup pi --help
mem setup antigravity --help
mem setup opencode --help
mem history --help
mem stats --help
mem audit --help
mem reconcile --help
mem gc --help
mem export --help
mem import --help
mem merge --help
mem bundle export --help
mem bundle inspect --help
mem bundle import --help
mem retro daily --help
mem retro weekly --help
mem workflow list --help
mem workflow show --help
mem workflow find --help
mem workflow validate --help
mem workflow new --help
mem workflow record --help
mem artifact list --help
mem artifact check --help
mem artifact show --help
mem artifact add --help
mem artifact update --help
mem artifact remove --help
mem ambiguity add --help
mem ambiguity list --help
mem ambiguity resolve --help
mem graph rebuild --help
mem graph stats --help
mem graph explain --help
mem graph path --help
mem graph query --help
mem graph export --help
mem graph candidates --help
mem graph ingest --help
mem graph review --help
mem graph accept --help
mem graph reject --help
```

## Machine-readable safety discovery

`mem contract`, schema discovery, and operation discovery do not initialize a
store. They expose the contract implemented by the exact binary on `PATH`:

```bash
mem contract
mem schema print error-v1
mem operation inspect -- query "release safety"
mem operation inspect -- sync --push
```

`operation inspect` reparses the planned invocation through the same
command-effect classifier used for lock routing and global `--read-only`.
Inspect `allowed_in_read_only`, `store_access`, and durable, rebuildable,
output-file, and network effects. The output is evidence about effects, not
permission to mutate.

All commands accept global `--json-errors`, `--read-only`, `--lock-timeout`,
and `--max-bytes <N>` before the subcommand. Use `--read-only` when mutation
would violate the requested outcome; never remove it merely because the CLI
blocks an unexpected effect. `--max-bytes` spools before stdout and rejects an
oversized response without partial machine output. `--json-errors` emits stable
typed stderr envelopes while successful output stays unchanged. A writer waits
up to `--lock-timeout` seconds (default 30) for a lock another `mem` process
holds, then fails with `busy` (`retryable: true`, exit 75) before starting:
repeat that command. No other error code invites a blind retry.

`MNEMARK_PROPOSAL_HINT`, set by an operator who serves the store read-only,
enables the same guard for every store-facing command and says how to propose
changes instead. It appears as `effective.proposal_hint` in `mem config show`,
as the last line of the text `prime` protocol, as `proposal_hint` in
`prime --format json`, and as `details.proposal_hint` on a blocked command's
`safety_violation`. Guarded reads also work when the store directory cannot be
written. A non-empty `memory.db-wal` there is refused with `safety_violation`,
because reading around it would miss committed changes; report it to the
operator.

## Store lifecycle and setup

Active store discovery order is explicit `--home`, `MNEMARK_HOME`, user config
`knowledge_home`, then `~/.mnemark`. Source checkouts are never selected
implicitly. `config show` reports `root`, `store_source`, database/index paths,
config paths, environment overrides, and effective defaults:

```bash
mem config show
mem init
mem migrate --dry-run
mem migrate
mem doctor
```

Run `init` only to create the displayed target. Reads reject a missing or old
schema rather than initializing or migrating it. Migration is an explicit,
backup-first preview/apply flow. Runtime schemas are embedded in the binary.

Agent wiring is independent from project memory scope. Preview the exact
platform target before applying it:

```bash
mem setup list
mem setup claude-code --dry-run
mem setup claude-code
mem setup codex --dry-run
mem setup pi --dry-run
mem setup antigravity --dry-run
mem setup opencode --dry-run
```

Setup manages user-level policy, the exact bundled skill, platform links, and
supported session hooks. It never selects the current repository as a store.
Use `--base-dir` only for an intentional sandbox or alternate user root. After
a `mem` upgrade, setup replaces the policy block and hook that an earlier
release installed, so that they pin the new version.

## Memory writes, reads, and recovery

Read `memory-quality.md` and `tag-rules.md` before authoring a record. Follow
the pre-write search sequence in `SKILL.md`, show the target, and include
durable manual confirmation when the user is the source:

```bash
mem config show
mem save \
  --type preference \
  --name no_emoji \
  --scope global \
  --source manual \
  --user-confirmed \
  --tags '["style:no-emoji"]' \
  --content "Trigger: replies. Action: omit emoji. Why: explicit user request."
```

A scope is `global`, `project:<owner>/<repo>` on github.com, or
`project:<host>/<path>` elsewhere, such as `project:gitlab.com/group/repo`.
`--scope auto` derives it from `origin`, alike for SSH and HTTPS clones, or
falls back to `global`; `mem context --detect` shows it.

Supported memory types are `user`, `feedback`, `project`, `reference`,
`preference`, and `workflow`. `manual` is protected trust and requires
`--user-confirmed`; imported or merged unattested manual claims are downgraded.
Secret-like durable fields reject by default with `safety_violation`;
`details.rules` names the matching rule, such as `keyword_assignment` or
`github_token`, never the value. References (`${DB_PASSWORD}`,
`settings.API_KEY`), placeholders (`<token>`), and prose such as
`token: approximately 8k` pass; reword other false matches so no value follows
the keyword. Use `--redact-secrets` only when replacing the detected value with
`[REDACTED]` is explicitly intended.

A save may return `duplicate_found`, `similar_found`, or non-blocking quality
warnings. `similar_found` lists same-scope memories sharing most of the
wording, each with a `score` at or above the reported `threshold`. Decide
between skip, update, or supersede; do not force an overwrite without trust and
intent. Semantic lifecycle mutations increment `version`, so use
`--expected-version` when racing updates matter:

```bash
mem update no_emoji --expected-version 2 --add-tags '["style:output"]'
mem supersede old_policy new_policy --expected-version 3 --content "replacement"
mem delete old_policy --expected-version 4
```

Ordinary query, prime with or without `--focus`, and graph reads are
read-only; a stale graph projection is built in memory for that call.
`query --touch` and `query --repair-index` can mutate telemetry or rebuildable
state; inspect and preflight them first. A stale search index is not silently
repaired: a focused prime leaves out the memories it would match and says so,
and a search fails until `mem reindex`. If a JSON error reports
`index_stale_after_write` with `durable_write_committed: true`, do not blindly
retry the write: inspect SQLite-backed state, run `mem reindex`, then decide
whether another mutation is needed.

Query text is literal and case-insensitive: `mem query "do NOT use CLI"`
searches for those four words. Chinese written without spaces is split into
words, and a memory that holds two of them in any order matches, so write the
query as you would say it. Traditional and simplified characters find each
other. Use `--raw-query` only for Tantivy syntax such as `name:no_emoji`; a
malformed expression returns `usage`. In
`--explain-score`, `lexical` is relative to the best row, so `1.0` can mean one
matched word; `term_coverage` is the share of query terms the memory contains
and `lexical_raw` the raw BM25 score. A top row with low coverage is a weak
match.

```bash
mem --read-only query "release" --scope auto --format compact
mem --read-only prime
mem --read-only show no_emoji release_policy
mem config show
mem reindex
mem history no_emoji
mem stats
mem audit
```

Prime shortens entries to fit its budget: one ending in `…` keeps the start
of its Action, and names under `[not shown]` have no content. Load either in
full with read-only `mem show <name>...` (also `id:<memory-id>`, JSON or
`--format text`) before relying on it.

`reconcile` checks remembered paths and commands without executing or editing
them. Judge its report before any lifecycle change:

```bash
mem --read-only reconcile --scope auto --repo .
```

## Workflows, graph, and retrospectives

For workflow execution policy, helper ownership, confirmation gates, and run
recording, load `workflow-rules.md`. For memory-graph traversal, semantic-edge
extraction, trust, and review, load `graph-rules.md`. For review procedures,
load the matching daily or weekly retrospective reference. The command index
above remains the syntax source; these references own the judgment rules so the
same policy is not duplicated here.

Key entry points are:

```bash
mem --read-only workflow find "release" --scope auto
mem --read-only workflow show release_runbook --checklist
mem workflow validate release_runbook --check-artifacts --repo .
mem workflow record release_runbook --result success --note "verified run"
mem graph candidates --scope auto --unlinked
mem graph ingest semantic_edges.json
mem graph review --pending
mem retro daily
mem retro weekly --limit 200
```

## Artifacts, bundles, import, and merge

Run `mem config show` and use its `root` before touching store-owned artifact
files. `artifact add` registers a regular file beneath that root; with `--from`
it copies one in, refuses to replace an existing file or entry without
`--force`, records its origin, and returns the companion memory to save (see
`workflow-rules.md`). Artifact inspection validates paths, checksums, secret
policy, and executable bits but never executes a helper.

```bash
mem config show
mem artifact list
mem artifact check
mem artifact show ci-triage
mem artifact add --from tools/xml_extract.py --kind script
mem artifact add artifacts/scripts/ci-triage.sh --kind script --executable
mem artifact update ci-triage --checksum
mem artifact remove ci-triage
```

Stores and bundles are plaintext. Bundle SHA-256 values detect corruption but
do not authenticate the bundle publisher. Transfer archives only through a
trusted channel and use disk or volume encryption when confidentiality matters.
Inspect before import; replacement requires explicit force and maintains a
rollback snapshot:

```bash
mem config show
mem bundle export mnemark-store.tgz
mem bundle inspect mnemark-store.tgz
mem bundle import mnemark-store.tgz
mem bundle import mnemark-store.tgz --merge
mem bundle import mnemark-store.tgz --replace --force
```

Bundles exclude rebuildable indexes, locks, WAL, and SHM files. Legacy archives
without a complete hash manifest require explicit `--allow-unverified`.
`--redact-secrets` changes only the staged or imported copy.

Use ordinary import/export for bounded memory records and bundles for complete
store snapshots. Import validates the complete input before writing and keeps
manual attestation explicit. Merge validates SQLite integrity, secrets, source
trust, workflow content, semantic edges, and event identities; unresolved
same-name or equal-trust differences become ambiguity records instead of silent
overwrites.

```bash
mem export --format json
mem import memories.json --summary-only
mem merge /path/to/theirs.db --prefer-trusted
mem ambiguity list --pending
```

## Sync

`mem sync` operates on the active store's own private Git repository, never an
enclosing source repository. Always preview first:

```bash
mem config show
mem sync --dry-run
mem sync
```

Normal sync may create a local checkpoint and perform remote fetch/merge when a
remote exists. The checkpoint is committed before the network step, which runs
without the store lock; a concurrent second sync returns `busy`. It does not
push by default. Pass `--push` only after the user sees the dry-run result
and approves the push, even if they asked for it:

```bash
mem sync --dry-run
mem sync --push
```

Before commit or merge, sync rejects unsafe secrets, symlinks, special files,
unscannable files, and residual replacement backups. Git transports bytes;
`mem merge` resolves divergent databases semantically. Unsafe pulls roll back
to the pre-pull checkout. With no remote, sync records a local checkpoint and
reports `local_only`.

When both machines wrote, a change or removal that one alone made applies to
both; a memory both changed keeps its local content and counts in
`merge.conflicts`, so tell the user and run `mem ambiguity list --pending`.
If sync fails on an artifact both machines changed or registered differently,
report the names it lists; do not resolve the Git conflict yourself.

This is memory-store synchronization, not generic Git sync.

## Maintenance

Show the store target before any fixing or cleanup command. `audit --fix`, GC,
and reindex mutate durable or rebuildable state; history, stats, and ordinary
audit are reads.

```bash
mem config show
mem audit --fix
mem gc --days 90
mem reindex
```

Use `retro` for an orchestration bundle, not chat-log retrieval. The platform
must supply conversation history independently.

## Install the matching release

Install binaries from the checksummed assets on the matching GitHub release;
do not pipe unverified network content into a shell. Install the skill from the
same exact tag and check that `mem` accepts it, which needs no store:

```bash
npx skills add https://github.com/NeoHsu/mnemark/tree/v0.12.0 --skill mnemark
mem --json-errors contract --skill-version 0.12.0
mem --version
```

For source development, follow `docs/development.md` from the matching checkout.
Release binaries and manually installed skill docs must use the same version.
