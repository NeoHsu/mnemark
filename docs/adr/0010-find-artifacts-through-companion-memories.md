# ADR 0010: Find store artifacts through companion memories

- Status: Accepted
- Date: 2026-12-10

## Context

An agent often writes a small helper while working in one project, such as a
script that parses an XML export. The same helper would serve other projects,
and other coding agents working for the same user, but it stays in the first
project's tree or is written again. Every wired agent already shares the
runtime store, so the store is where such a helper can live and be found.

Store artifacts were meant for this: files under `artifacts/` with manifest
metadata (path, kind, scope, checksum, description, tags) that travel with Git
sync and bundles. In practice none were registered. Five months after its
`artifacts/scripts/` directory appeared, the maintainer's store still held no
manifest, and no workflow referenced `owner: knowledge_store`. Four gaps
explain it:

- Nothing finds an artifact. `mem query`, `mem prime`, and `mem workflow find`
  search memories only, and `mem artifact list` has no filter, so an agent in
  another project cannot discover a helper by what it does.
- A workflow's `reusable_scripts` is the only way to reference one, and a
  general helper rarely deserves a runbook.
- `mem artifact add` registers a file that is already under `artifacts/`.
  Copying it there from a project, and noting where it came from, is left to
  the agent.
- The rule that proposes extracting a repeated helper lives in
  `workflow-rules.md`, which an agent reads only to run a workflow.

## Decision

- An artifact keeps the file and its integrity; a memory says when and how to
  use it. Each artifact has one companion memory of type `reference`, in the
  artifact's scope, tagged `artifact:<path>` with the artifact's store-relative
  path, such as `artifact:artifacts/scripts/xml_extract.py`: the identifier
  the graph already gives the artifact's node. Its Trigger names the tasks that
  need the helper, its Action how to run it and what it needs, and its Why
  where it came from. Search, focused priming, scopes, trust, sync, and merge
  then find and carry the helper with no new machinery. A tag whose value does not
  start with `artifacts/`, such as `artifact:gist`, stays an ordinary tag.
- `artifact add` gains `--from <file>`: it copies a file from outside the
  store into the directory of its kind, refuses to replace an existing file
  unless `--force` is given, registers it as before, and records its origin
  (the project scope, path, and commit it came from) in new optional manifest
  fields. The existing secret scan applies to the copy. The scope stays
  `global` unless the caller narrows it.
- Capture stays two writes, each through its existing boundary: the artifact,
  then the companion memory through `mem save`, which keeps its duplicate
  handling, warnings, and secret gate. `artifact add` returns a skeleton of the
  companion memory. `mem artifact check` and `mem doctor` warn about an
  artifact without a companion memory, a companion whose artifact is missing,
  and a scope that differs between them: the check lists warnings that leave
  its status unchanged, and doctor reports a warning check, never an error.
- `mem artifact show` adds the absolute path, whether the file is ready to run
  (it exists, its checksum matches, and its executable bit is as recorded),
  and the companion memory, so an agent can run a helper without composing a
  path or checking the file by hand. Inspection still never executes it.
- The deterministic graph links a companion memory to its artifact's node,
  beside the existing workflow edges.
- The skill makes capture part of finishing a task. Before writing a
  nontrivial helper, an agent queries for an existing one. When a task ends,
  together with its memory candidates, the agent asks the user whether to
  capture each helper it wrote that would serve other projects, and captures
  one only on a yes.
- Artifacts are the agent's own tools. A script that a project's build, CI,
  or other people run belongs in that repository and is referenced with
  `owner: repo`, adding `repo:` when it lives in another repository.

## Alternatives considered

- **Deprecate artifacts.** Project scripts belong in repositories, and no
  artifact was in use. But a helper that serves several projects and agents
  has no other home that travels with the memory that finds it.
- **Index manifest entries directly.** Search and priming would return
  artifacts beside memories from a single record. Manifest entries would then
  need the scope, trust, duplicate, and merge rules that memories already have.
- **Ship shared helpers as skills.** A skill can carry scripts, but every
  installed skill's description stays in every agent's context, which suits a
  few stable capabilities rather than many small helpers. A helper used often
  enough can still graduate into a skill.
- **Keep shared helpers in a Git repository referenced with `repo:`.** That
  adds review and CI, but the checkout's location differs per machine and the
  repository needs its own clone and sync. It remains the right home for a
  helper that deserves review.
- **Add a memory type for tools.** The type column is constrained, so a new
  type needs a schema migration for what a tag on a `reference` memory already
  says.
- **Write the artifact and its memory in one command.** It would duplicate the
  options and duplicate handling of `mem save` and span two write boundaries,
  which a failure between them could leave half applied.

## Consequences

- Each artifact costs two records; the checks report when they drift apart.
- Agents ask about capture at the end of a task that produced a reusable
  helper, once per task, together with saving memories.
- The store holds code that agents run. It stays as private as the rest of the
  store, and an artifact that arrives from someone else through a bundle or a
  sync remote needs review before it runs, as bundles already do.
- Stores with an empty `artifacts/` need no migration, and an artifact
  registered before this change can gain a companion memory at any time.

## Rollout

- Ships in 0.13 as additive changes: an optional flag, optional manifest and
  report fields, and a tag convention. The memory schema is unchanged, and the
  contract floor stays where it is, because older skill text keeps working.
- The same release updates `SKILL.md`, `workflow-rules.md`, the templates,
  `docs/workflows.md`, `docs/runtime-model.md`, and the agent-behavior
  evaluation for the new capture timing.
- The first helper captured after the release serves as the pilot.
