# Compatibility Policy

This policy describes source and release version `0.12.0`. Version alignment
alone does not qualify a release; published-release evidence applies only to
the exact `v0.12.0` commit after its artifact workflow succeeds.

| Surface | Version 0.12 contract |
| --- | --- |
| Deployment model | One operating-system user per active local/private store |
| Rust MSRV | 1.100.1 |
| Source-build C toolchain | Platform-native Clang/GCC/MSVC; Zig is not required |
| Release targets | macOS arm64/x86_64, Linux arm64/x86_64, Windows x86_64 |
| Store | SQLite schema v7; explicit backup-first migration |
| JSON errors | `contract_version: 1`; required fields stable within a minor release |
| Bundle | Format v2 with per-file SHA-256 integrity manifest |
| Workflow | `schema_version: 1` |
| Graph export/ingest | `schema_version: 1` |
| Agent skill | Released in lockstep with the `mem` CLI; accepted back to the contract floor, 0.12 |
| Capacity | Up to 10,000 memories; 100,000 remains a development canary |

## Stability rules

Before 1.0, a breaking machine-interface change requires a documented minor
release with migration guidance. Patch and minor releases may add commands,
optional fields, schema documents, error details, or enum values. They must not:

- remove required fields silently;
- make a read initialize or migrate a store;
- bypass global read-only enforcement;
- make sync push by default;
- reinterpret persisted data without an explicit version transition.

Consumers must ignore additive object fields and use machine control fields
instead of parsing human messages. `mem contract` is store-independent and
reports the versions supported by the running binary.

## CLI and documentation

`docs/cli-surface.txt` is generated from Clap and records every public command,
positional, flag, default, and conflict. Repository tests parse runnable `mem`
examples against the same Clap surface. A CLI change therefore updates the
snapshot, topic docs, and bundled skill together.

Regenerate the surface with:

```bash
mise run contract:update
```

Verify all documentation contracts with:

```bash
mise run contract:check
```

## Agent skill lockstep

The CLI, Cargo packages, lockfile, bundled skill, compatibility manifest,
schema fixture, behavior traces, tagged install docs, and release tag share
exact SemVer.

Unless a session hook already injected context after running the same gate,
the installed policy and skill start a session, and resume one from a summary,
with:

```bash
mem --read-only prime --skill-version 0.12.0
```

The gate accepts the skill of this release and of every release back to the
contract floor (ADR 0009). The floor is a minor release that rises only when a
release breaks something that older skill text, policy blocks, or hooks use: a
command, flag, default, JSON field, error code, or the behavior of the session
gate. It is 0.12, because 0.12 changed how a session starts: until a release
raises it, each release accepts the wiring that any release from 0.12 up to
itself installed. `mem contract --skill-version` reports that range as
`skill_compatibility.accepted_skill_versions`. Upgrading `mem` therefore needs
`mem setup` only when the changelog says the floor rose, and `mem doctor`
reports wiring in the range as `ok`; setup still installs the current
release's skill, which teaches what later releases add, and replaces an older
policy block, such as the version 7 block of 0.12 with the shorter version 8
of 0.13. A skill newer than `mem`, one from before the floor, or any
pre-release must match exactly.

A copy of the floor release's skill, references, policy block, and hook
command is kept in `crates/mem-cli/tests/fixtures/contract-floor/`, with its
version as `{{version}}`. Tests parse every `mem` invocation in it with the
current CLI and run its gate and hook, so a change that breaks that text fails
until the floor rises. Raising the floor means setting `CONTRACT_FLOOR` in
`crates/mem-cli/src/commands/setup/contract_floor.rs` to the minor release being
prepared and running:

```bash
mise run contract:floor-update
```

Review has to catch a semantic break, such as a JSON field that keeps its name
but changes its meaning.

A mismatch exits 2 with `code: version_mismatch` before configuration or store
data is read, and its `recommended_action` addresses the older side. When the
skill, policy, or hook pins an older release, `update_command` is
`mem setup <platform>`, which is preferred because the binary embeds the
matching skill and setup replaces the policy block and session hook that an
earlier release installed, including the policy version 6 blocks of 0.10 and
0.11 and the version 7 blocks of 0.12. When `mem` is older than the skill,
`update_command` is null: upgrade `mem`, or restart the agent if `PATH` still
resolves the older binary, rather than installing an older skill.

After the version, the gate checks the store: it fails with `not_found` (exit
4) when the resolved root holds no store and with `compatibility` (exit 2)
when `mem` cannot read the schema as it is. Each failure prints no context and
names its fix, listed in [JSON Contracts](json-schemas.md#errors-and-exit-codes),
and every one sets `details.requires_approval: true`.
`mem contract --skill-version <VERSION>` runs the version check alone, without
reading configuration or a store, so an install can be checked before a store
exists and the policy blocks and hooks of earlier releases still report a
mismatch.

## Persisted-data compatibility

Reads never migrate. Older stores require `mem migrate --dry-run` followed by an
explicitly approved `mem migrate`; newer stores are rejected. Bundle import
validates format, SQLite schema, integrity, hashes, secrets, and durable side
state before destination mutation.

There is no automatic downgrade. Restore a verified pre-upgrade bundle or
migration backup created by the older compatible release.

Schema v6 moves derived state out of `memory.db`. `mem migrate` drops the graph
projection tables and the `index_dirty` and `graph_dirty` flags, installs the
revision triggers, compacts the database, and rebuilds the search index in
`index/search/`. Until a store is migrated, this release rejects it. `mem merge`
accepts a schema v5 database as its source. A bundle exported from a schema v5
store is rejected: import it into a temporary store with the release that
exported it, run `mem migrate` there with this release, and export a new
bundle. Stores that sync with each other through Git must all run a release
with schema v6, because an older release rejects the migrated `memory.db` that
a pull brings.

Schema v7 adds an `actor` column to the changelog and to the workflow runs:
the coding agent that wrote each event (see
[Which agent wrote](runtime-model.md#which-agent-wrote)). `mem migrate` adds
the column and leaves every earlier event without an actor. The rules of
schema v6 hold here as well: this release rejects a store until it is
migrated, `mem merge` accepts a schema v6 database as its source, a bundle
exported from a schema v6 store is rejected, and every machine that syncs a
store through Git moves to a release with schema v7 before any of them
migrates it.
