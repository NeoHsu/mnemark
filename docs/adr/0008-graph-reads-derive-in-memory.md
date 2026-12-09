# ADR 0008: Graph reads derive a stale projection in memory

- Status: Accepted
- Date: 2026-12-10

## Context

The graph projection in `index/graph.db` is derived state. It records the
graph revision and the artifact manifest it was built from, and it is fresh
only while both still match. Writes update the search index right after they
commit, but they leave the projection to be rebuilt later, so every
`mem save` makes it stale.

Focused priming, `mem workflow show --with-graph-context`, and the graph
commands that read the projection (`graph query`, `graph explain`,
`graph path`, `graph export`, and `graph candidates --unlinked`) rebuild a
stale projection into `index/graph.db` before they read it. Focused priming
and `graph query` also repair a stale search index. The command-effect
classifier therefore marks them rebuildable: they take the store's write
lock, and the global `--read-only` guard rejects them.

- The session gate of ADR 0007 runs read-only, but the skill sends an agent
  that wants focused context through `mem operation inspect` and
  `mem config show` to a `mem prime --focus "<intent>"` without the guard.
- A store served read-only (ADR 0006) cannot be focused at all.
- A review of 0.12 asked for read-only focused priming and suggested that
  `--read-only` permit rebuilding `index/`.

A full rebuild takes about 40 ms for 100 memories, 0.3 s for 1,000, 2.3 s for
10,000, and 23 s for the 100,000-memory canary (`docs/benchmarks/`).

## Decision

- The commands listed above become read commands. Each reads
  `index/graph.db` when it is fresh. When it is stale or missing, the command
  builds the same projection in the connection's TEMP schema, answers from
  it, and drops it with the connection. No file in the store changes.
- The graph queries name `graph_nodes` and `graph_edges` without a schema,
  and SQLite resolves such names in TEMP first, so one builder and one set of
  queries serve both projections. A read-only or immutable connection can
  still write its TEMP schema.
- Their searches stop repairing the search index. A plain read never answers
  from an index that misses memories and never repairs it; `mem reindex` and
  `mem query --repair-index` do. When the index is stale or unusable,
  focused priming leaves out the memories it would have matched, says so in
  its graph section, names `mem reindex`, and prints the rest of the context;
  `graph query` fails as `mem query` does.
- `mem graph rebuild` persists the projection, and so do the graph writes and
  `mem merge`, which refresh it today. Saves stay as they are.
- The classifier marks these commands read-only, so `--read-only` keeps
  rejecting every rebuildable effect (ADR 0005), and a read-only store keeps
  its files untouched (ADR 0006).

## Alternatives considered

- **Let `--read-only` rebuild derived state.** A guarded process would take
  the store's write lock and write `index/`, so the guard would mean "no
  durable writes" rather than "no writes". On a read-only store the files
  cannot be written anyway.
- **Derive in memory only under `--read-only`.** An ordinary invocation would
  keep persisting what it rebuilds. The classifier would depend on the global
  flag, ordinary graph reads would keep the write lock, and agents, which run
  read-only, would derive the projection on every stale read anyway.
- **Refresh the projection on every write.** Reads would almost always find
  it fresh, but each save would pay a full rebuild: 0.3 s at 1,000 memories
  and 2.3 s at 10,000.
- **Leave out the graph when the projection is stale.** A focused prime after
  any save would lose its graph context until someone ran
  `mem graph rebuild`.

## Consequences

- An agent focuses with one command,
  `mem --read-only prime --focus "<intent>"`, and the skill drops the
  inspection steps before it.
- Graph reads no longer take the store's write lock, so they run beside
  writes and beside each other.
- A read on a stale projection spends the rebuild time in that call, until
  `mem graph rebuild` persists the projection. If that becomes slow on large
  stores, writes can refresh the projection, which moves the cost to them.
- A read-only store answers focused primes and graph reads.
- `mem graph stats` and `mem graph review` keep reporting the persisted
  projection as it is, stale or not.

## Rollout

- Ships in 0.12 with the session gate of ADR 0007. The skill, the
  agent-behavior evals, and the effect-classifier tests use the read-only
  focused prime.
