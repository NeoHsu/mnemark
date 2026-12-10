# Architecture decision records

ADRs record context, alternatives, decisions, and consequences. Current
behavior remains documented in user/developer guides; ADRs explain why the
load-bearing boundary exists.

| ADR | Status | Decision |
| --- | --- | --- |
| [0001](0001-sqlite-source-rebuildable-indexes.md) | Accepted, amended | SQLite is durable truth; search and deterministic graph projections rebuild, and revisions tell when they are stale |
| [0002](0002-runtime-only-store-discovery.md) | Accepted | Runtime stores are selected explicitly and never inferred from source checkouts |
| [0003](0003-deterministic-non-rag-graph.md) | Accepted | Graph memory remains local, evidence-bearing, and provider-independent |
| [0004](0004-git-byte-transport-semantic-merge.md) | Accepted, amended | Git transports store bytes while mem performs semantic database conflict merge; the merge base decides what one machine alone changed |
| [0005](0005-effect-and-domain-boundaries.md) | Accepted | One effect policy and versioned core write boundary prevent CLI safety drift |
| [0006](0006-read-only-stores-and-proposal-hint.md) | Accepted | Read-only stores read without side files; only the operator's environment marks a store as managed |
| [0007](0007-prime-session-gate.md) | Accepted | Prime with `--skill-version` becomes the one session-start command and gate; the policy, not the hook, is the contract |
| [0008](0008-graph-reads-derive-in-memory.md) | Accepted | Focused priming and graph reads build a stale projection in memory, so they run under `--read-only` without writing the store |
| [0009](0009-contract-floor-for-agent-wiring.md) | Accepted | A release accepts skills, policy blocks, and hooks back to a contract floor that rises only when older agent text breaks |
| [0010](0010-find-artifacts-through-companion-memories.md) | Accepted | Store artifacts are the agent's shared tools; each is found through a companion memory that says when and how to use it |
| [0011](0011-policy-holds-triggers-and-approvals.md) | Accepted | The always-loaded policy block keeps only triggers and approvals; the skill holds procedures, and CLI output adds caution but grants no permission |
| [0012](0012-events-record-their-actor.md) | Accepted | A changelog entry and a workflow run record the coding agent that wrote them, read from the environment; the actor is identity and grants no trust |
