# ADR 0012: Events record the coding agent that wrote them

- Status: Accepted
- Date: 2026-12-11

## Context

Several coding agents share one store: that is what the store is for. A
changelog entry and a workflow run recorded `source`, which is `agent` for
all of them, so the store could not answer which agent saved a memory,
changed it, or ran a workflow. A wrong memory could not be traced to the
agent that wrote it, and a workflow that fails under one agent looked the
same as one that fails under all of them.

`source` cannot carry the answer. It is the trust of a write: merge
precedence, the confirmation that `manual` requires, and the ranking of
recall all read it. A name in that field would either weaken those rules or
have to be excluded from each of them.

Access counts cannot carry it either. Only `mem query --touch` records an
access, because reads do not write (ADR 0008), so a count says nothing about
which agent used a memory.

## Decision

- Schema v7 adds a nullable `actor` column to `changelog` and
  `workflow_runs`. An actor is 1 to 64 lowercase letters, digits, `.`, `_`,
  or `-`, starting with a letter or a digit; the column's check and
  `validate_actor` accept the same names. Earlier events keep `NULL`.
- The actor is identity, not trust. No rule of merge, recall, confirmation,
  or approval reads it, and a write is `agent` or `manual` exactly as before.
- `mem` reads the actor from the environment, so no agent passes it and no
  skill or policy text names it. `MNEMARK_ACTOR` names the actor outright.
  Without it, the platform table holds the variable that each agent sets for
  the commands it runs: `CLAUDECODE`, `CODEX_THREAD_ID`, `PI_CODING_AGENT`.
  The variables of two agents at once record no actor, and so does an empty
  `MNEMARK_ACTOR`. A name that is not a valid actor fails the commands that
  write.
- The CLI names the actor once per connection, in a temporary table of that
  connection, and `log_change` and `log_workflow_run` read it there. No write
  path passes the actor along, so no write path can forget it.
- Merge copies an event's actor with the event and drops a name that is not a
  valid actor. A source from before schema v7 merges with no actor. The
  process that runs a merge records itself only on the events that the merge
  itself writes.
- `mem history`, `mem workflow record`, `mem retro`, and `mem stats` report
  the actor. `mem stats` also stops listing memories with no recorded access
  as the most accessed.

## Alternatives considered

- **A flag such as `--actor` on every write.** The skill would have to tell
  each agent its own name, an agent that forgets records nothing, and the
  always-loaded policy block would grow (ADR 0011).
- **The actor in `source`**, as `agent:codex`. `source` is checked,
  compared, and ranked in many places, and every one of them would need to
  parse it.
- **The actor on the memory row.** A memory is written by one agent and
  corrected by another. The changelog already has one row per write, which is
  where the question is asked.
- **Counting reads per agent.** It would make every read a write, against
  ADR 0008, and change `memory.db` on every session for Git to carry.

## Consequences

- A store must be migrated before 0.13 opens it, and every machine that syncs
  a store moves to 0.13 before any of them migrates it.
- An agent whose variable is not in the table, such as Antigravity or
  OpenCode, records no actor until `MNEMARK_ACTOR` is set in its environment.
- The actor is what the environment says. A process that sets
  `MNEMARK_ACTOR=codex` is recorded as `codex`: the field is a record for the
  store's owner to read, not a control.
- A platform that renames its variable stops being detected, and its writes
  record no actor until the table follows. The live evaluation of a platform
  is where that shows.
