# ADR 0004: Git byte transport and semantic database merge

- Status: Accepted; amended 2026-12-11 (the merge base decides one-sided changes)
- Date: 2026-07-29

## Context

Git can version and transfer a private store, but SQLite is binary and ordinary
file conflict resolution cannot preserve memory scope, provenance, ambiguity,
semantic revisions, or trust ordering.

## Decision

`mem sync` checkpoints and commits locally, fetches only when a remote exists,
and never pushes without `--push`. When both sides changed `memory.db`, Git
transports the remote copy while `mem merge` performs semantic, UID-aware,
trust-aware reconciliation. Unsafe pulled state rolls back before use.

## Consequences

- Same-name differences become explicit ambiguities instead of silent loss.
- Hooks, signing, prompts, and unsafe worktree files are disabled or rejected.
- Sync remains a local checkpoint by default and network push is auditable.
- Git history alone is not the semantic conflict-resolution mechanism.

## Amendment (2026-12-11): the merge base decides one-sided changes

The merge above compared two stores and nothing else. Two machines that sync
one store are not two unrelated stores: each started from the store as the
merge base commit holds it, and without that third copy the merge could not
tell which machine had changed a memory. Three results followed. The first two
were measured on the 0.12 release with two clones of one store, the third by a
merge of three copies of one store:

- A memory that machine A corrected reached machine B as a same-name
  difference. B kept the old content and recorded an ambiguity, and when A
  next pulled, B's `memory.db` replaced A's: the correction was undone on the
  machine that made it.
- A memory that A removed with `mem delete --hard` or `mem gc` was still in
  B's store, and a merge that only reads the incoming rows never looked for a
  missing one. B pushed it back, so the removal was undone everywhere.
- A semantic edge that A reviewed arrived at B as a conflict with B's
  unreviewed copy, so B gained a second, pending copy of the edge.

A fourth result, also measured on the 0.12 release, was outside the database.
Two machines that each ran `mem artifact add` both rewrote `manifest.toml`,
Git reported a text conflict, and sync aborted on every conflict outside
`memory.db`.

Sync now reads `memory.db` and `manifest.toml` of the merge base commit and
passes them to the merge:

- A memory or a semantic edge that one machine alone changed takes that
  machine's state. Retiring a memory with `mem delete` is such a change.
- A memory that one machine removed is removed on the other, unless the other
  changed it. A change is kept over a removal or a retirement on either side,
  and the memory stays active.
- A memory or an edge that both machines changed differently follows the
  decision above: trust order first, then an ambiguity.
- An ambiguity that one machine resolved is resolved on the other.
- Manifest entries merge by artifact name under the same rules, except that an
  artifact both machines registered or changed differently stops the sync, as
  does a conflict in an artifact file. No rule can pick one of two scripts.

Whether a side changed a row is read from the columns that a person or an
agent writes. Timestamps, version counters, and access telemetry are not
compared, so a row rewritten with the values it had counts as unchanged.

Alternatives considered:

- Last writer wins by `updated_at`. Rejected: clocks differ between machines,
  and a newer timestamp does not make a lower-trust write right.
- Replaying each machine's changelog on the other. Rejected: the changelog
  records content only, so a change of tags, scope, or confidence could not be
  replayed, and a store written by raw SQL or an older release has gaps.
- Tombstone rows for removed memories. Rejected: it needs a schema change and
  a retention rule, and the merge base already says what was removed.

Consequences of the amendment:

- A one-sided change or removal is applied without review. `mem merge <db>`
  and `mem bundle import --merge` have no base and behave as before.
- When the merge base commit has no readable `memory.db`, or the two histories
  have more than one merge base, sync merges without a base and reports why
  under `merge.merge_base_unavailable`.
- A removal now travels between machines, so one machine's `mem delete --hard`
  removes the memory from every machine that had not changed it. The other
  machine's Git history still holds it.
