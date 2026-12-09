# ADR 0001: SQLite source of truth and rebuildable indexes

- Status: Accepted; amended 2026-12-09 (store schema v6)
- Date: 2026-07-29

## Context

Agent memory needs transactional durable state, multilingual retrieval, and
relationship traversal. Treating every derived index as independently durable
would create multi-store commit and recovery ambiguity.

## Decision

SQLite owns memories, provenance, workflow runs, ambiguities, semantic edges,
and revisions. Tantivy and deterministic `graph_nodes`/`graph_edges` are
derived projections marked dirty and rebuilt explicitly or by documented
graph-dependent reads. A committed SQLite write followed by index failure is
reported as `index_stale_after_write`, never as an uncommitted mutation.

## Consequences

- Backup, migration, merge, and bundle integrity center on SQLite durable state.
- Search and graph indexes can be deleted and rebuilt without losing authored knowledge.
- Writes must preserve observable dirty state when projection updates fail.
- Durable semantic assertions remain distinct from disposable graph projection rows.

## Amendment (2026-12-09): revisions replace dirty flags

The decision above marked projections dirty with `index_dirty` and
`graph_dirty` flags in `memory.db`. Every write path had to set a flag, and a
flag cannot record a change its writer never reported: a process that stopped
between its SQLite commit and its index update left the index looking current,
and a `mem sync` that pulled artifacts left the graph projection looking fresh.

Store schema v6 replaces the flags with revision tokens:

- `memory.db` keeps `memories_revision` and `graph_revision` in `metadata`.
  Triggers on the source tables replace them in the transaction of every write
  that changes what a projection reads, so no write path can skip them.
- Each projection records what it was built from. The search index stores the
  `memories_revision` in its Tantivy commit; the graph projection stores the
  `graph_revision`, a digest of `manifest.toml`, and its schema version. A
  projection is current only while these still match.
- The graph projection leaves `memory.db` for `index/graph.db`, beside the
  search index in `index/search/`. Reads refresh it without writing
  `memory.db`, and Git sync and bundles never carry derived state.

Consequences of the amendment:

- Staleness is computed rather than recorded, so a crash, a raw SQL write, a
  pull, or an artifact edit is detected without the writer's cooperation.
- "Writes must preserve observable dirty state" now means: a projection that
  missed a write reads as stale, never as current.
- Writes of access telemetry alone (`access_count`, `last_accessed_at`) leave
  the revisions unchanged, so `query --touch` does not invalidate the index.
- A schema v5 store must run `mem migrate`, which drops the old projection
  tables and flags and compacts `memory.db`.
