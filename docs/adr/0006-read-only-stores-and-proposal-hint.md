# ADR 0006: Read-only stores and the operator proposal hint

- Status: Accepted
- Date: 2026-12-08

## Context

A store may be maintained by someone else, such as a team, CI, or a platform,
and served to agents from a directory they cannot write: a read-only mount, a
container image path, or a tree after `chmod -R a-w`. Two reads failed there
even under `--read-only`. A SQLite reader of a WAL database must create
`memory.db-wal` and `memory.db-shm`, and Tantivy takes its meta lock by creating
`.tantivy-meta.lock`.

Agents on such a store also need to know that writes are blocked and how the
maintainer takes changes instead. The bundled skill and the session hook run
`mem --read-only prime` in every environment, so `--read-only` cannot tell a
store that is read-only for everyone from a session that only guards its reads.

Proposals considered marking the store itself, with a `[managed]` table in the
store `config.toml`, a `managed` field in `mem contract`, and a
`--as-manager` flag that lets the maintainer write.

## Decision

- Open the ordinary way first. Only after a probe read fails with
  `SQLITE_CANTOPEN` or `SQLITE_READONLY_DIRECTORY` does `mem` reopen SQLite as
  an immutable snapshot, on Unix, and it refuses a non-empty `memory.db-wal`
  first. Only when taking the Tantivy meta lock fails with `PermissionDenied` or
  `ReadOnlyFilesystem` does a search use a lock-free view that refuses writes.
- Signal an operator-managed environment with one environment variable,
  `MNEMARK_PROPOSAL_HINT`. A hint that is not blank enables the global read-only
  guard and is shown to agents in `mem config show`, in the `prime` protocol
  outside the prior-data block, in `prime --format json`, and in the details of
  a blocked command's `safety_violation`.
- The maintainer writes through an environment without the hint. There is no
  manager flag, and `mem contract` stays store-independent.

## Consequences

- A writable store keeps SQLite locking and the Tantivy meta lock; the
  fallbacks change nothing for single-user local stores.
- Read-only stores must not change while they are read. Publish a copy made
  while no `mem` process has the store open, so `memory.db-wal` is gone.
- Permission hardening removes group and other access but never adds a
  permission, so a write that is not guarded fails on a store its owner made
  read-only and leaves it unchanged. Re-adding owner write access had let such
  a write commit to a store without `.mem.lock`.
- The hint can enable the read-only guard but never disable it, so it cannot
  weaken the compatibility rule against bypassing read-only enforcement.
- A store's own data cannot claim to be managed or give agents instructions;
  only whoever controls the agent's environment can. mnemark does not know
  what receives the proposal: a platform tool, CI, or a person.
- Platforms other than Unix keep the ordinary SQLite open and do not yet read
  WAL stores from directories they cannot write.
