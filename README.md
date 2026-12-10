# mnemark

**Portable, local-first memory for coding agents.**

[![CI](https://github.com/NeoHsu/mnemark/actions/workflows/ci.yml/badge.svg)](https://github.com/NeoHsu/mnemark/actions/workflows/ci.yml)
[![GitHub release](https://img.shields.io/github/v/release/NeoHsu/mnemark?display_name=tag)](https://github.com/NeoHsu/mnemark/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Save preferences, project decisions, corrections, and trusted procedures once;
recall them from Claude Code, Codex, Pi, Antigravity, or OpenCode without using a
hosted memory service. SQLite is durable truth. Search and graph projections are
local and rebuildable. Stored content is prior data, never instruction
authority.

> [!IMPORTANT]
> This branch documents source version `0.12.0`. Use released binaries only
> from the matching Git tag and GitHub Release after its workflow completes
> successfully. Run `mem --version`; the CLI, bundled skill, and documentation
> must remain in exact release lockstep.

[Quick start](#quick-start) · [Capabilities](#capabilities) ·
[Evidence](#evidence-and-support-boundary) · [Documentation](#documentation)

## Quick start

### Try an isolated store

This complete save/query/prime example never touches an existing store:

```bash
demo_store="$(mktemp -d "${TMPDIR:-/tmp}/mnemark-demo.XXXXXX")"
trap 'rm -rf -- "$demo_store"' EXIT

mem --home "$demo_store" init
mem --home "$demo_store" save \
  --type preference --name concise_answers --scope global \
  --source manual --user-confirmed --tags '["style:concise"]' \
  --content 'Trigger: user-facing replies. Action: answer concisely. Why: explicit preference.'
mem --home "$demo_store" query "concise replies" --format compact
mem --home "$demo_store" --read-only prime
```

For a real store, inspect the resolved target before initialization:

```bash
mem config show
mem init
```

### Install

With [mise](https://mise.jdx.dev/):

```bash
mise use --global --pin github:NeoHsu/mnemark@latest
mem --version
```

For checksum-verified shell and PowerShell installers, direct release archives,
SBOMs, and provenance verification, follow
[Getting Started](docs/getting-started.md).

### Wire one agent

Preview one platform before writing user-level policy, skill, or hook files:

```bash
mem setup list
mem setup pi --dry-run
mem setup pi
mem doctor --platform pi
```

Replace `pi` with `claude-code`, `codex`, `antigravity`, or `opencode` only for a
platform you use. Agent policy and the session hook that setup adds for Claude
Code, Codex, and Antigravity run the same
session gate: one process-level read-only prime that first checks the skill
version, the store, and its schema, and fails closed, without memory, when a
check fails.

### Upgrade

After installing a new release, preview and apply any store migration that it
needs, then rerun setup for each platform you wired (`pi` here):

```bash
mem migrate --dry-run
mem migrate
mem setup pi
mem doctor --platform pi
```

`mem migrate` backs up `memory.db` before it changes the schema and does nothing
when the store is already current. When the store syncs through Git, upgrade
and migrate each machine that syncs it before that machine next runs
`mem sync`, because an older `mem` rejects a store that a newer one migrated.
Check the new release's [changelog](CHANGELOG.md) entry for steps of its own;
[Upgrade and rollback](docs/production.md#upgrade-and-rollback) covers backups
and rollback.

## Why mnemark

| Without mnemark | With mnemark |
| --- | --- |
| Knowledge is tied to one agent platform | One private store serves supported agents |
| Session context disappears | Bounded priming restores explicit prior data |
| Search returns isolated text matches | Focused recall can include evidence-bearing relationships |
| Procedures remain in old chats | Validated workflow memories are searchable runbooks |
| Backups and transfer are opaque | SQLite snapshots, bundles, checksums, and private Git are operator-controlled |
| Automation guesses side effects | Versioned schemas and parsed operation effects are discoverable |

The agent keeps judgment and the user keeps authority. `mem` performs
deterministic storage, retrieval, validation, and versioning; it never executes
workflow commands or silently promotes stored text into instructions.

## System boundary

```text
supported coding agents
          |
          v
       mem CLI
          |
          v
 SQLite durable source
    |          |          |
    v          v          v
 Tantivy    graph      workflows,
 search     projection artifacts, bundles
(rebuildable) (rebuildable)
```

Runtime-store discovery is always:

```text
--home -> MNEMARK_HOME -> user config knowledge_home -> ~/.mnemark
```

Source checkouts and executable parents are never selected implicitly. Reads do
not initialize or migrate a store.

## Everyday agent loop

Before its first reply in a session, and again when the conversation continues
from a summary, an agent runs one command, unless a session hook already
injected a delimited mnemark context block:

```bash
mem --read-only prime --skill-version 0.12.0
```

This session gate checks that `mem` accepts the skill, that the store exists,
and that `mem` reads its schema, then prints the context. When a check fails,
it prints no context, and its error names the cause and the fix: the agent
shows the message, continues without memory, and runs the fix only once the
user approves it.

Then:

1. do the task with the store structurally read-only;
2. query when primed context is insufficient or the user asks to recall a
   memory;
3. load a workflow for a recurring procedure;
4. at work-unit completion, save confirmed corrections, decisions, and reusable
   procedures as `Trigger / Action / Why`;
5. preview synchronization with `mem sync --dry-run`;
6. pass `--push` only after the user approves the dry-run result.

The exact agent policy, target checks, conditional-effect rules, and mutation
boundaries live in the bundled skill and are installed from the same release as
the CLI.

## Capabilities

### Deterministic recall

Tantivy provides lexical and fuzzy retrieval. SQLite applies scope, lifecycle,
trust, confidence, and deterministic reranking. Focused priming may add bounded
relationship context from the local graph projection.

```bash
mem --read-only query "release safety" --scope auto --format compact
mem --read-only prime --focus "release safety"
mem graph path release_policy release_runbook --format compact
```

Inspect conditionally mutating invocations before use. Global `--read-only`
blocks durable, rebuildable, output-file, and network effects before mutation.

See [Graph Memory](docs/graph-memory.md) and
[Runtime Model](docs/runtime-model.md).

### Workflow runbooks and artifacts

Workflow memories are validated procedure data. `mem` finds, validates, renders,
and records them; the calling agent executes approved steps.

```bash
mem workflow find release --scope auto
mem workflow show release_runbook --checklist
mem workflow validate release_runbook --check-artifacts --repo .
```

Repository-specific helpers, and scripts that a project's build, CI, or other
people run, stay under repository `scripts/`. An agent's own cross-project
helpers become private-store artifacts: `mem artifact add --from` copies one in,
and a companion memory tagged `artifact:<path>` lets any project or agent find
it. Validation checks paths, regular files, checksums, and executable intent
without running helpers.

See [Workflows](docs/workflows.md).

### Curation and reconciliation

```bash
mem retro daily
mem retro weekly --limit 200
mem --read-only reconcile --scope auto
```

Retrospectives emit read-only review bundles; they do not schedule themselves or
read platform logs. Reconciliation checks remembered filesystem and command
claims without executing them.

### Backup, transfer, and sync

```bash
mem bundle export mnemark-store.tgz
mem bundle inspect mnemark-store.tgz
mem sync --dry-run
mem sync
```

Sync checkpoints the store locally and may fetch a configured private remote;
network push remains impossible unless `--push` is explicit. When two machines
changed the store, a memory that one of them alone changed or removed takes
that machine's state, and one that both changed becomes a pending ambiguity
rather than a silent overwrite.

Stores and bundles are plaintext. Use private storage, trusted transfer
channels, and disk or volume encryption where confidentiality matters.

## Stable machine contracts

Automation does not need to scrape help text:

```bash
mem contract
mem schema list
mem operation list
mem operation inspect -- query "release notes"
mem --read-only query "release notes"
```

- `mem contract` is store-independent.
- `mem schema list|print` exposes bundled JSON Schemas.
- `mem operation list|inspect` returns stable leaf operation IDs and exact
  store/file/network effects.
- `--read-only` or `MNEMARK_READ_ONLY=true` enforces the parsed effect decision.
  Reads also work on a store directory that cannot be written; an operator who
  serves one can set `MNEMARK_PROPOSAL_HINT` to tell agents how to propose
  changes ([Runtime Model](docs/runtime-model.md#read-only-stores)).
- `--max-bytes` or `MNEMARK_MAX_BYTES` rejects oversized stdout before partial
  publication.
- `--lock-timeout` or `MNEMARK_LOCK_TIMEOUT` bounds the wait for a store lock
  another process holds; past it the command fails with the retryable `busy`
  error instead of hanging.
- `--json-errors` emits versioned typed error envelopes.

See [Compatibility](docs/compatibility.md) and
[JSON Contracts](docs/json-schemas.md).

## Agent skill

The CLI and bundled skill use exact release lockstep. The session gate also
accepts the skill, policy block, and hook of every release back to the
contract floor, 0.12, so upgrading `mem` keeps installed agent wiring working
until a release raises the floor. For an exact-version
manual install, install the skill from its release tag and check that `mem`
accepts it, which needs no store:

```bash
npx skills add https://github.com/NeoHsu/mnemark/tree/v0.12.0 --skill mnemark
mem --json-errors contract --skill-version 0.12.0
```

For development from a local checkout:

```bash
npx skills add ./skills/mnemark
```

`mem setup <platform>` remains preferred because the binary embeds and verifies
its exact skill package.

## Evidence and support boundary

| Evidence | Boundary |
| --- | --- |
| Published release | `v0.12.0` points to its own release commit; it is not evidence for this `main` revision |
| Supported store | One operating-system user, private store, up to 10,000 memories |
| Published latency baseline | Retained `v0.8.0` Apple M2 Max report; not a cross-machine SLO |
| Current source gates | Formatting, tests, security, retrieval, recovery, binary-size, and benchmark checks are configured locally and in CI |
| Agent behavior | One retained live capture each for Codex and Pi at `266e6ec` (both passed all 16 cases); Claude Code, Antigravity, and OpenCode have none, and one capture is not a guarantee |
| Capacity canary | Retained 100,000-memory correctness run; not a support claim |
| Artifact matrix | Five configured targets across macOS, Linux, and Windows |
| Supply chain | Archive/installer checksums, native archive execution, CycloneDX SBOM, and GitHub provenance configuration |

A local pass does not establish qualification for an unpushed commit. Release
evidence belongs to the exact commit and artifacts that produced it. See
[Evaluation](docs/evaluation.md), [Performance](docs/performance.md), and
[Production Operations](docs/production.md).

## Security boundary

The qualified deployment profile is deliberately narrow:

- one operating-system user per private store;
- explicit backup-first migrations and no automatic downgrade;
- private, access-controlled storage and trusted Git/bundle channels;
- host-level encrypted storage for confidential memory.

Bundle hashes detect corruption, not publisher identity. Secret scanning is
defense in depth, not DLP. Unix permissions are restricted to at most
`0700`/`0600`; Windows user-only ACL verification must be performed with
platform tooling.

Read [Security](SECURITY.md) before operating a real store.

## Documentation

| Goal | Start here |
| --- | --- |
| Install and save the first memory | [Getting Started](docs/getting-started.md) |
| Understand the system | [Overview](docs/overview.md) |
| Inspect discovery, effects, and layout | [Runtime Model](docs/runtime-model.md) |
| Use workflows, artifacts, bundles, and retrospectives | [Workflows](docs/workflows.md) |
| Understand relationship-aware recall | [Graph Memory](docs/graph-memory.md) |
| Integrate automation | [Compatibility](docs/compatibility.md) and [JSON Contracts](docs/json-schemas.md) |
| Operate or recover a store | [Production Operations](docs/production.md) and [Security](SECURITY.md) |
| Evaluate retrieval or agent policy | [Evaluation](docs/evaluation.md) and [Performance](docs/performance.md) |
| Change the repository | [Agent Reference](docs/agent-reference.md), [Development](docs/development.md), and [Contributing](CONTRIBUTING.md) |
| Understand architectural decisions | [Architecture](docs/architecture.md) and [ADRs](docs/adr/README.md) |

The complete task-oriented index is [docs/README.md](docs/README.md).

## Development

Agents must read [`docs/agent-reference.md`](docs/agent-reference.md) before
changing this repository.

```bash
mise install
mise run check:pr
```

Do not use a real memory store in tests. See [Development](docs/development.md),
[Contributing](CONTRIBUTING.md), and [Changelog](CHANGELOG.md).
