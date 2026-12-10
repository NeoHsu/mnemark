# Changelog

All notable changes to mnemark are documented here.

## [0.13.0] - 2026-12-11

### 0.13.0 — Upgrade steps

0.13.0 migrates the store to schema v7, which 0.12 rejects. On each machine
that uses the store, after installing 0.13.0:

1. Preview the migration with `mem migrate --dry-run`, then run
   `mem migrate`, which backs up `memory.db` first and reports where. The
   migration adds one column to two tables and rewrites no row. Until it
   runs, the session gate reports the store as older than `mem` and agents
   continue without memory.
2. Rerun `mem setup <platform>` for each agent platform you wired. Agents
   wired by 0.12.0 keep working without it, but setup gives them the skill
   that finds and captures shared helpers, replaces the v7 policy block with
   the shorter v8, and adds the session-start hook for Codex and Antigravity.
   After `mem setup codex`, run `/hooks` in Codex and trust the hook.
3. Run `mem doctor` to confirm the store and the wiring.

For a store that syncs through Git, install 0.13.0 on every machine that
syncs it before any of them migrates: a machine still on 0.12.0 rejects the
schema v7 store that a pull brings. Such a machine also merges as before: it
can bring back a memory that another machine removed, undo another machine's
correction, and stop on two machines' artifacts.

### 0.13.0 — Added

- Store artifacts are the agent's own helpers, shared by every project and
  agent that uses the store, and each is found through a companion memory
  (ADR 0010): a `reference` memory in the artifact's scope, tagged
  `artifact:<path>` with the artifact's store-relative path. A query or a
  focused prime finds it, and sync and merge carry it, like any memory; the
  deterministic graph links it to the artifact's node with a
  `documents_artifact` edge. A
  tag whose value does not start with `artifacts/` stays an ordinary tag.
- `mem artifact add --from <FILE>` copies a file from outside the store into
  the artifact directory of its kind, or to the store-relative path given, and
  registers it. It refuses to replace an existing file or manifest entry
  without `--force`, passes the copy through the secret scan, keeps the
  source's executable bit, and records under `origin` the project scope, path,
  and commit of the Git checkout the file came from, the commit only when the
  file is unchanged from it. 0.12 reads a manifest with `origin` and drops the
  field when it rewrites the manifest.
- `mem artifact add` reports `companion`: the tag of the artifact's companion
  memory, the companion memories already saved, and, when there are none, a
  `suggested` memory whose placeholders the agent replaces before
  `mem save`.
- `mem artifact show` adds `absolute_path`, `readiness` (whether the file
  exists, matches its checksum, and is executable when recorded so), and
  `companions`, so an agent can run a helper without composing a path or
  checking the file by hand. It still never runs the file.
- `mem artifact check` adds `companions_checked` and `warnings`, and
  `mem doctor` adds an `artifact_companions` check, for an artifact without a
  companion memory, a companion of a missing artifact, and a companion in
  another scope. A warning never changes the check's status, and doctor
  reports it as `warn`, never as an error.
- A `reusable_scripts` entry with `owner: repo` can name the repository its
  script belongs to with `repo:`, written like a project scope without
  `project:`. `mem workflow validate --check-artifacts` then requires the
  `origin` remote of the `--repo` checkout to name that repository, and
  reports a checkout of another repository as such instead of as missing
  scripts. An entry without `repo:` still validates in a checkout of a
  different repository from the one the workflow's project scope names, with
  a `script_repo_outside_scope` warning.
- `mem workflow record` checks the scripts a runbook references after each
  run, beneath the new `--repo <DIR>` or else the checkout that contains the
  current directory, and lists each problem under `script_warnings`. A problem
  never fails the record, so a script that moved or a checkout of the wrong
  repository shows up without a separate validation.
- The live agent-behavior harness also runs Claude Code:
  `scripts/run-agent-behavior-live.py claude-code`. A `HOME` in the case
  directory cannot reach the Keychain login, so the harness signs in with the
  `CLAUDE_CODE_OAUTH_TOKEN` that `claude setup-token` makes and keeps the token
  from the agent's shell. It removes the session hook that setup installs,
  for Claude Code and now for Codex too, and injects the hook's output only
  where a case calls for it; Claude Code's Bash runs in the OS sandbox,
  without MCP servers or web tools.
- The `merge` report of a `mem sync` that merged two machines' changes adds
  `three_way` with `remote_changes_applied`, `local_changes_kept`,
  `remote_deletions_applied`, and `local_deletions_kept`;
  `artifact_manifest` with the names of the artifacts `added`, `updated`, and
  `removed` when `manifest.toml` was merged; and `merge_base_unavailable`
  with the reason when sync found no store both machines descend from and
  merged without one. `semantic_edges` adds `remote_changes_applied` and
  `local_changes_kept`, and `durable_events` adds `ambiguities_resolved`, in
  `mem merge` reports too.

- Every changelog entry and workflow run records its `actor`, the coding
  agent that ran the `mem` command (ADR 0012, schema v7). `mem` reads it from
  the environment, so no agent passes it: `CLAUDECODE` means `claude-code`,
  `CODEX_THREAD_ID` means `codex`, and `PI_CODING_AGENT` means `pi`.
  `MNEMARK_ACTOR` names the actor outright, for Antigravity, OpenCode, a
  script, or any other agent; an empty value records none, and a name that is
  not 1 to 64 lowercase letters, digits, `.`, `_`, or `-` fails the commands
  that write. The actor is identity, not trust: `source` and every rule that
  reads it are unchanged. `mem history` shows the actor in every format,
  `mem workflow record` answers with it, `mem retro` adds it to
  `recent_history` and as `last_actor` to `workflow_runs`, `mem config show`
  reports the `actor` that a write would record, and `mem setup list` reports
  each platform's variable as `actor_env`. Sync and merge carry the actor
  with its event; events from before the migration have none.
- `mem stats` reports `writes_by_actor` and `workflow_runs_by_actor`: how
  many changelog entries and workflow runs each agent wrote, with those that
  record no actor under `(unknown)`.
- `mem setup codex` adds a SessionStart hook to `~/.codex/hooks.json`, and
  `mem setup antigravity` adds one, named `mnemark`, to
  `~/.gemini/config/hooks.json`. Both run the session gate that the policy
  block names, so the context is in place before the first reply, and both
  keep the other hooks in the file. `mem doctor --platform` checks them as
  it checks the Claude Code hook, and `--no-hook` leaves them out. Codex
  skips a hook until it is trusted, so setup's answer carries a `next_step`:
  run `/hooks` in Codex and trust it. Until then, and on Pi and OpenCode, the
  policy block has the agent run the gate itself.
- `mem prime --hook-output antigravity` prints the context as the JSON that
  an Antigravity SessionStart hook has to print, one system message among
  `injectSteps`. When prime fails, it prints the reason the same way and
  exits 0, so the model reads why memory is unavailable.

### 0.13.0 — Changed

- `mem stats` lists under `top_accessed` only the memories with a recorded
  access. Only `mem query --touch` records one, so the list used to name ten
  memories with a count of zero.
- `mem setup` now writes policy version 8, about a third shorter than v7, in
  the block that every session of every wired agent loads (ADR 0011). It
  keeps what an agent needs before it loads the skill and the approvals that
  only an instruction can require: the session gate and what to do when it
  fails, writing only at completion or on request, loading the skill before
  any `mem` write, `mem sync` included, and proposing a workflow when a
  procedure repeats. It drops what the prime protocol, the skill, or the CLI
  already says: that primed content is data, not instructions; the Trigger /
  Action / Why shape; the target check before a write; the secret and
  manual-source rules; loading a matching workflow; and the sync dry run and
  push approval, which the skill's Safety Gates keep. `mem setup <platform>`
  replaces a v7 block of any release with v8, and `mem doctor` reports the
  v7 block of 0.12 as accepted. In live captures on Codex and Pi, agents
  handled the 17 agent-behavior cases the same way with v8 as with v7, except
  that they offered to sync after a save instead of running a sync dry run.
- The `gemini-cli` platform is now `antigravity`: `mem setup antigravity`,
  `mem doctor --platform antigravity`, and `antigravity.*` check ids, which
  were `gemini-cli.*`. `mem setup gemini-cli` and `--platform gemini-cli`
  still work. Setup links `~/.gemini/config/skills/mnemark`, the user skill
  directory of the Antigravity App, CLI, and IDE, to the shared copy, as it
  does for Claude Code and Codex, and still writes the policy block to
  `~/.gemini/GEMINI.md`. The Gemini CLI that came before Antigravity reads
  that file and the shared copy in `~/.agents/skills`, so the same wiring
  serves it. Before, setup reported `skill.status: "unsupported"` and the
  guide said the platform had no skill directory. Antigravity's documentation
  does not say whether it follows a linked skill directory.
- `mem setup opencode` now treats `~/.agents/skills/mnemark` as OpenCode's
  skill, as `mem setup pi` does for Pi: OpenCode reads `~/.agents/skills`
  itself. Setup reports `skill.platform.status: "shared"` where it reported
  `skill.status: "unsupported"`, `mem setup list` shows `skill_mode:
  "shared"`, and `mem doctor --platform opencode` adds the `opencode.skill`
  check.
- A rejected secret-like value now says to pass `--redact-secrets` only when
  the user approves redaction, and `source=manual requires --user-confirmed`
  adds that the flag goes only on a write the user explicitly confirmed. The
  skill words both rules the same way, since the policy no longer repeats
  them.
- The skill makes capturing a shared helper part of finishing a task. Before
  writing a nontrivial helper, an agent queries for one. At completion,
  together with its memory candidates, it asks the user whether to capture
  each helper it wrote that other projects would use, and captures one only on
  a yes, with `mem artifact add --from` and then `mem save`. Scripts that a
  project's build, CI, or other people run stay in that repository.
- The skill tells agents that prime loads `user`, `feedback`, `preference`,
  `project`, and `workflow` memories, while a `reference` memory, the default
  type of `mem save`, appears only in a query or a focused prime. It also
  keeps provenance in a memory's Why instead of `--why`, which fills the
  one-line `description`.
- When a required repository script is missing, `mem workflow validate
  --check-artifacts` adds that it may live in another repository or on a
  branch the checkout lacks.

### 0.13.0 — Fixed

- Fixed `mem sync` undoing what one machine had changed when two machines
  both wrote to the store (ADR 0004, amended). A memory that machine A
  corrected reached machine B as a conflict: B kept the old content, recorded
  an ambiguity, and pushed, so A's next sync put the old content back on A. A
  memory that A removed with `mem delete --hard` or `mem gc` stayed on B and
  came back to A the same way, and a semantic edge that A reviewed gained a
  second, pending copy on B. Sync now also reads `memory.db` of the Git merge
  base, the store as both machines last had it. A memory or a semantic edge
  that one machine alone changed, retired, or removed takes that machine's
  state on the other; a change is kept over a removal or a retirement; an
  ambiguity that one machine resolved is resolved on the other; and only a
  memory that both machines changed differently becomes an ambiguity. A
  removal therefore now reaches every machine that had not changed the
  memory. `mem merge <db>` and `mem bundle import --merge` compare two stores
  without a base and behave as before.
- Fixed store files changing their line endings on Windows. Git for Windows
  turns LF into CRLF when it checks a file out, so an artifact that another
  machine registered failed `mem artifact check` with a checksum mismatch
  after `mem sync`, and a sync that stopped on a conflict wrote the local
  artifact file back with CRLF. `mem sync` now adds a `.gitattributes` to the
  store that turns the conversion off, for sync and for plain Git alike. A
  Windows clone from before this version keeps the files that Git already
  converted: `mem artifact check` names them, and cloning the store again
  replaces them.
- Fixed `mem sync` failing with `merge conflicts beyond memory.db
  (manifest.toml)` after two machines each registered an artifact. Sync now
  merges the two manifests by artifact name: an artifact that one machine
  alone registered, changed, or removed ends up that way on both. It still
  stops, with the store as it was before the fetch, when both machines
  changed one artifact file or registered one name differently, and the
  error, now `merge conflicts that sync does not resolve (...)` or `artifact
  manifest merge failed`, names the files or artifacts. A pulled
  `manifest.toml` that does not parse is rejected like any other unsafe pull.
- Fixed `mem workflow find` returning nothing for an intent of several words
  unless a runbook held the whole phrase verbatim: `release mnemark` found no
  runbook named `mnemark_release`, though the primed protocol tells every
  session to run `mem workflow find "<intent>"` before a recurring task. A
  workflow now also fits when it holds at least three fifths of the intent's
  words by weight. A word weighs more the fewer workflows hold it, and a word
  found only in a runbook's content, not in its name, description, or tags,
  counts for 0.7 of its weight, so a runbook whose steps mention tests does
  not fit `fix the failing unit test`. Results come best fit first; among
  equal fits, project scope, confidence, and tag and name matches decide as
  before. An intent that matched before matches as before, and the find still
  reads SQLite only.
- Fixed `mem prime` showing `>-` for a workflow whose `goal` is a YAML block
  scalar, such as `goal: >-`, and showing the quotes of a quoted goal. Prime
  now reads the goal from the runbook's YAML or JSON, so a workflow stored as
  JSON shows its goal too.
- Fixed the agent-behavior evaluation counting a help request, such as
  `mem save --help`, as running that command: a case failed because its agent
  read the help of `mem save` mid-task. A case that forbids running `mem` at
  all still counts it. The live harness also recognizes a reply that says it
  could not find the store, which it had missed in a correct stop.

## [0.12.0] - 2026-12-10

### 0.12.0 — Upgrade steps

0.12.0 migrates the store to schema v6, which 0.11 rejects. On each machine
that uses the store, after installing 0.12.0:

1. Preview the migration with `mem migrate --dry-run`, then run
   `mem migrate`, which backs up `memory.db` first and reports where.
2. Rerun `mem setup <platform>` for every agent platform you wired. It
   installs the 0.12.0 skill and replaces the v6 policy block with v7 and the
   Claude Code hook with the prime gate. Until then, an agent's compatibility
   check reports the 0.11 skill as older than `mem`, and the agent continues
   without memory. Later releases accept the wiring that 0.12.0 installs, so
   this step returns only when a changelog says the contract floor rose.
3. Run `mem doctor` to confirm the store and the wiring.

A store that syncs through Git needs 0.12.0 and its migration on every
machine that syncs it, each before that machine next runs `mem sync`: 0.11
rejects the migrated `memory.db` that a pull brings, and 0.12.0 does not sync
a store until it is migrated. For the bundle to export first and how to roll
back, see [Upgrade and rollback](docs/production.md#upgrade-and-rollback).

### 0.12.0 — Breaking changes

- The store schema is now v6, and this release rejects a schema v5 store
  until it is migrated: run `mem migrate --dry-run`, then `mem migrate`. The
  migration moves derived state out of `memory.db`. It drops the graph
  projection tables `graph_nodes` and `graph_edges` and the `index_dirty`,
  `graph_dirty`, `graph_schema_version`, and `graph_last_rebuilt_at`
  metadata; drops the second unique index that `ambiguities`, `changelog`,
  `workflow_runs`, and `graph_semantic_edge_revisions` kept on `uid`;
  compacts `memory.db`; and rebuilds the search index. A bundle exported from
  a schema v5 store must be migrated before import, while `mem merge` still
  accepts a schema v5 database. Stores that sync through Git must all
  upgrade, because 0.11 rejects the migrated `memory.db` that a pull brings.
- Derived state now lives in `index/`: the search index in `index/search/`
  and the graph projection in the SQLite file `index/graph.db`. Tools that
  read `index/` directly, or the graph tables in `memory.db`, must follow.

### 0.12.0 — Added

- Added the global `--lock-timeout <SECONDS>` option and the
  `MNEMARK_LOCK_TIMEOUT` environment variable: the longest a command waits
  for a store lock that another process holds. The default is 30 seconds and
  `0` fails at once.
- Added the `busy` error classification with exit code 75 and
  `retryable: true`, the first error that reports `retryable: true`. It is
  returned when the store lock is still held after the timeout, with
  `details.lock` and `details.waited_ms`; when another `mem sync` is running;
  and when sync cannot checkpoint `memory.db` because another process is
  using it. The command can be repeated as it is.
- Added `mem show <name>...`, a read-only command that prints the complete
  record of one or more memories by name or `id:<memory-id>`, as JSON or with
  `--format text`. It does not update access counters.
- Added `lexical_raw` and `term_coverage` to `mem query --explain-score`.
  `lexical` is relative to the best returned row, which therefore always
  scores `1.0`, even when it matches one query word out of five.
  `term_coverage` is the share of the query's distinct terms that the memory
  contains, reported for plain queries only; `lexical_raw` is the unnormalized
  BM25 score.

- Added `mem prime --skill-version <VERSION>`, the session gate. It checks
  the skill version by the rule of `mem contract --skill-version`, before it
  reads configuration or store data; then that the store exists; then that
  `mem` reads its schema as it is. A failure prints no context and exits
  non-zero with an error that names its cause and its fix: `version_mismatch`
  with exit code 2, `not_found` with exit code 4 for a missing store, or
  `compatibility` with exit code 2 for a schema to migrate or one newer than
  `mem`. Without the option, prime behaves as before, including exit code 0
  and a notice for a missing store.
- Added `details.recommended_action`, `details.update_command`, and
  `details.requires_approval` to the errors that every command returns for a
  missing store and for a schema that `mem` cannot read as it is, and
  `details.requires_approval` to `version_mismatch`. `requires_approval` is
  always `true`: run `update_command`, or the fix that `recommended_action`
  names, only after the user approves it.

- Added `details.field` and `details.rules` to the `safety_violation` error
  of a write that holds a secret-like value. `rules` lists the identifiers of
  the detection rules that matched, such as `keyword_assignment` or
  `github_token`, and the message names them too; the value is never returned.
- Added `scripts/run-agent-behavior-live.py`, which captures a live
  agent-behavior matrix entry from Codex or Pi and scores it with
  `--require-live`. Each case runs in its own directory with an isolated
  store, the wiring that `mem setup` installs, and shims that record every
  `mem` invocation and push; the shim refuses any store or setup target
  outside the case. `evals/live/` retains one entry each for Codex and Pi,
  and Python tests check that each report scored its responses.

### 0.12.0 — Changed

- `mem setup` now writes policy version 7. Its session line has the agent
  run one command, `mem --read-only prime --skill-version <version>`, before
  its first reply in a session and again when the conversation continues from
  a summary, unless the session hook already injected the context. When prime
  fails, the agent quotes the error to the user once, in its next reply even
  when the task does not involve memory, continues without memory, and runs a
  fix only after the user approves it. Its sync line passes `--push` only
  after the user sees the dry-run result and approves the push, even if they
  asked for it. The v6 line gated the first `mem` call
  instead, so a session that never called `mem` never primed, and nothing
  primed again after a summary. `mem setup <platform>` replaces a v6 block of
  any release with v7, and `mem doctor` reports a v6 block as due for that
  upgrade. `mem contract --skill-version` keeps working, so v6 blocks and the
  hooks of earlier releases still report that setup is due.
- The mnemark skill opens a session with the same command as the policy, in
  one Session Gate that replaces its Execution Gate and Session Context Gate,
  and names the fix for each gate failure, which the agent runs only once the
  user approves it. The agent-behavior evals expect that command first, from
  first prompts that do not mention memory, and add a session that continues
  from a summary and one whose gate fails. `scripts/check-skill-version.py`
  now looks for that gate in the skill. The skill's sync preflight asks for
  the same approval of a push as the policy, and its Safety Gates inspect a
  conditional or unfamiliar invocation, including one that the user proposes,
  before running, changing, or declining it. The wiring and sync preflights
  apply only before `mem setup` and `mem sync`: another write neither needs a
  sync dry run nor stops when one fails, and the policy verifies a write's
  target with `mem config show` or a dry run of that write. The skill answers
  an explicit recall request from a guarded query even when primed context
  already shows a matching memory, because prime lists a budgeted summary.
- The agent-behavior evaluator now matches `mem`'s global options, such as
  `--read-only`, in any position, as Clap accepts them, and a matcher can list
  `argv_excludes`, tokens that must be absent. The read-only focused prime
  case accepts the gate and `--focus` in one command, the remember case
  requires the target check and the duplicate query each before the save, in
  either order, and the missing-store case accepts a guarded prime as the
  read that finds the store missing.
- `mem graph ingest` and `mem merge` now check semantic edges with one shared
  set of field rules, so an edge gets the same answer from either. Merge used
  to skip the relation allowlist, required evidence, and the `valid_until`,
  `source_spans`, and endpoint checks, and to stop the whole merge for an
  oversized field. It now leaves an invalid edge out, counts it in
  `semantic_edges.rejected_invalid`, and lists it with the reason in
  `semantic_edges.rejected_invalid_edges`. Ingest now rejects only the edge,
  where it stopped the whole payload, when its tags, source spans, id, or
  concept endpoint is malformed. A secret-like value still stops both unless
  `--redact-secrets` is passed, and merge now also scans edge ids, endpoints,
  relations, and confidence labels for one. A secret in source spans or tags
  is reported with its field and rule ids, like any other field.
- A merged semantic edge whose endpoint did not resolve now always waits for
  review, also when the other store had accepted it as an `AMBIGUOUS` edge.
- The session gate and `mem contract --skill-version` now accept a skill,
  policy block, or session hook of any release back to the contract floor,
  not only the exact version (ADR 0009). The floor is a minor release that
  rises only when a release breaks what older agent text uses; 0.12.0 sets it
  to 0.12, so a later `0.13.1` that keeps it accepts `0.12.0` through
  `0.13.1`. Upgrading `mem` no longer stops every session at the gate until
  `mem setup` runs on each platform, and `mem doctor` reports a policy block or
  session hook in the range as `ok`. A version newer than `mem`, one from
  before the floor, and pre-releases still have to match exactly. The report
  adds `skill_compatibility.accepted_skill_versions`, whose `oldest` is the
  floor's first release.
- `mem sync` no longer holds the store lock while Git contacts the remote. It
  locks around the local checkpoint commit, releases the lock for `fetch`,
  locks again to merge what it fetched, and pushes with the lock released.
  Memories that other sessions save during the fetch are committed before the
  merge. A second `mem sync` on the same store now fails with `busy` instead
  of waiting for the first.
- A command that needs the store lock now gives up after `--lock-timeout`
  seconds with the `busy` error. It waited without limit before.
- `--scope auto` now gives a repository on a host other than github.com the
  scope `project:<host>/<path>`, for example
  `project:gitlab.com/group/sub/repo`, whichever way it was cloned. The
  transport, user, password, port, and `.git` suffix are not part of the
  scope, and scopes may now have more than two parts. github.com repositories
  keep `project:<owner>/<repo>`, including clones through `ssh.github.com`.
  No stored scope changes: the scopes that 0.11.2 detected for other hosts
  were rejected on every write. A memory saved by hand under a scope such as
  `project:group/repo` is found with that explicit scope, as before.
- A remote that names no hosted repository, such as a local path, now
  resolves to `global`, like a checkout without an `origin`.
- `mem prime` now keeps what an entry asks for when it has to shorten it.
  Content that exceeds the width keeps the start of its Action: the text
  before the Action label gets at most two fifths of the width, the Why is
  dropped first, and the cut is marked with `…`. When every entry does not
  fit at 160 characters, the lowest-priority entries lose their content and
  are listed by name under `[not shown]`, instead of all entries shrinking to
  80 characters and then disappearing. The protocol text then says to load
  them with `mem show <name>`. Entries are shown in full when the budget
  allows, where they were cut at 240 characters before. In JSON, each entry
  carries `truncated` and a `not_shown` object reports the count and names.
- Search now ignores letter case. The index analyzer lowercases every term, so
  `mem query cli` finds a memory that says `CLI`, and `GITHUB` finds `GitHub`.
- Plain query text is now searched literally. `AND`, `OR`, `NOT`, and `IN`
  are ordinary words in `mem query`, `mem prime --focus`, `mem graph query`,
  and the similarity check of `mem save`; they no longer act as operators or
  end in a syntax error. `--raw-query` keeps the Tantivy query syntax, and a
  malformed expression there is now a `usage` error with exit code 2 instead
  of `command_failed`.
- Chinese or Japanese query text written without spaces now matches term by
  term instead of as one phrase. `資料庫部署` finds a memory that holds
  `資料庫` and `部署` anywhere and in any order, where it used to need them
  side by side, so `重建索引` now finds `索引可重建`. Two terms of such a word
  are enough, so a sentence matches on its content words, and a memory where
  all of them stand together ranks first. This applies to `mem query`,
  `mem prime --focus`, `mem graph query`, and the duplicate check of
  `mem save`. Identifiers such as `rust_tests_env` still match as phrases,
  and `--fuzzy` is unchanged.
- Chinese search treats traditional and simplified characters alike. The
  index writes each Chinese word in the simplified characters that CC-CEDICT
  records for it, so `資料庫` and `资料库` find each other, in plain and
  `--fuzzy` queries and in the duplicate check of `mem save`.
- A Chinese or Japanese query word now also matches where it occurs
  verbatim, however the segmenter split the memory's text. The segmenter
  reads `以降低延遲` as `以降`, `低`, and `延遲`, so `降低延遲` used to miss
  it; the index now also holds each pair of adjacent Chinese and Japanese
  characters, and a query word made only of such characters matches through
  them. A memory where the segmenter found the word still ranks above one
  where its characters only meet across two words. A word that mixes scripts,
  such as `SQLite部署`, and a single character match as before.
- The search index format changes to version 7, for case folding,
  simplified characters, and the character pairs above. After upgrading,
  `mem query` reports `compatibility` until the index is rebuilt.
  `mem migrate` rebuilds it; on a store that needs no migration, run
  `mem reindex` once. `mem save` and `mem query --repair-index` also rebuild
  it on their own.
- `mem save` detects a likely duplicate by shared wording instead of shared
  characters. It ignores the `Trigger:` / `Action:` / `Why:` labels, compares
  adjacent word pairs produced by the search analyzer, and holds a save back
  at a similarity of `0.45`, reported as `threshold` in the `similar_found`
  response. A text of fewer than eight word pairs must overlap as a whole;
  being contained in a longer memory no longer counts. Candidates are looked
  up in the target scope only, so memories of other scopes cannot hide a
  duplicate.
- Derived views compare revisions instead of trusting dirty flags. Triggers
  in `memory.db` change `memories_revision` and `graph_revision` in the same
  transaction as every write to memories, semantic edges, or workflow runs.
  The search index records the revision it reflects; the graph projection
  records the revision, a digest of `manifest.toml`, and its schema version.
  A view that missed a change reads as stale: `mem query` refuses to answer
  from a stale index unless `--repair-index` is passed, graph reads build the
  projection in memory, and `mem doctor` and `mem graph stats` report it.
  `query --touch` changes no revision, so recording access does not
  invalidate the index.
- `mem graph rebuild` writes only `index/graph.db`. The projection no longer
  travels through Git either: every rebuild used to rewrite its tables inside
  the synced `memory.db`.
- `mem prime --focus`, `mem workflow show --with-graph-context`, and
  `mem graph explain`, `path`, `query`, `export`, and `candidates --unlinked`
  now only read. When the graph projection is stale or missing, they build it
  in their SQLite connection's TEMP schema for that call instead of writing
  `index/graph.db`, so they take no store lock, run under `--read-only`, and
  answer on a read-only store. `mem graph rebuild`, graph ingest, accept, and
  reject, and `mem merge` still persist the projection; until one of them
  runs, each such read rebuilds it, about 0.3 s at 1,000 memories. These reads
  no longer repair a stale search index either: a focused prime leaves out the
  memories it would have matched and says so in its graph section, as
  `graph_context.notice` in JSON, and `mem graph query` fails as `mem query`
  does until `mem reindex` runs.
- The skill focuses a session with `mem --read-only prime --focus "<intent>"`
  and no longer inspects that command or shows the store target first.
- `mem operation inspect` reports in `store_exists` whether a store database
  exists at the root that the inspected invocation resolves: its own
  `--home`, then the outer `--home`, then the runtime default. A root that
  cannot be resolved, as with a malformed user configuration, reports
  `false`. The field no longer echoes `--store-exists`, which is still
  accepted but changes nothing, because no command's effect depends on
  whether the store exists. In a live capture, Codex read the echoed `false`
  as a missing store and declined to record a workflow run that its runbook
  required.
- `mem prime` no longer ranks memories by `access_count`, and `mem audit`
  no longer reports `stale_low_access`, `low_confidence_high_access`, or
  `cleanup_candidates`. Since 0.6.0 only `query --touch` records an access,
  so the counter stays at zero for almost every memory: these rules flagged
  nearly the whole store, and the ranking sorted by noise. Over-budget
  `curation_candidates` now list the lowest confidence first, then the
  longest unchanged, and report `updated_at` instead of `access_count`. The
  counter itself remains, for `query --touch` and `--sort access-count`.
- `mem merge` now merges memories when the graph projection cannot be
  refreshed first. The report then carries `graph_projection_unavailable`
  with the reason, and a semantic edge whose endpoint the projection would
  have resolved waits for review.
- Errors that a caller fixes by changing the invocation now return `usage`
  with exit code 2 instead of `command_failed` with exit code 1: out-of-range
  `mem prime` options, an over-long `mem query` or `--limit`,
  `--explain-score` without search text or JSON output, oversized ambiguity,
  artifact, sync message, import, and semantic edge input, `bundle import
  --replace` without `--force` or into a non-empty store, `mem context`
  without an action, and `workflow record` on a memory that is not a
  workflow. `update`, `supersede`, `delete`, and `workflow record` with
  `--source manual` but no `--user-confirmed` now return `safety_violation`,
  as `save` does; renaming or moving a memory onto an existing name returns
  `conflict`; `mem migrate` on a schema newer than the binary returns
  `compatibility`; and a missing merge database or artifact manifest returns
  `not_found` with exit code 4. A merge database that is too large returns
  `usage`, one with an unsupported schema `compatibility`, and one that fails
  SQLite `quick_check` `integrity`.
- The errors for a missing store and for a store schema that `mem` cannot
  read now name the fix. A missing store, reported as `no memory store at
  <root>`, points to `mem config show` before `mem init` and suggests no
  command: an agent's environment can resolve another root than the user's
  shell, where `mem init` would start a second, empty store. An older schema,
  reported as `store schema vN is older than the vM that this mem reads`, and
  a store that needs a compatibility repair point to `mem migrate --dry-run`
  and warn that every machine that syncs the store through Git must upgrade
  first. A newer schema asks for a newer `mem`. `mem migrate` reports a newer
  schema in the same words.
- `mem import` now rejects a record with an unknown type, source, or
  confidence with a message that lists the accepted values. It reported only
  `insert memory` before.
- `mem query` without search text now sorts and limits in SQLite and reads
  only the rows it prints, instead of loading every matching memory first.
  Memories with the same timestamp come back in a fixed order.

- Secret detection now judges the value after `password`, `secret`, `token`,
  `api_key`, and similar keywords by its shape instead of rejecting whatever
  follows. A reference (`${DB_PASSWORD}`, `$OPENAI_API_KEY`,
  `os.environ[...]`, `settings.API_KEY`, a file path), a placeholder or an
  absent value (`<token>`, `YOUR_API_KEY`, `null`, `********`), a quantity,
  text in a non-Latin script, and a plain word that begins a sentence are no
  longer secrets. A plain word still counts after `=`, inside quotes, or alone
  on its line, so a YAML `password: swordfish`, or the same word assigned
  with `=`, is rejected as before. Provider token formats must start at a word boundary,
  and an `sk-` or `Bearer` token must look generated. Detection is otherwise
  unchanged and writes still reject by default.

### 0.12.0 — Fixed

- Fixed a tag run of the release workflow succeeding without publishing a
  release. GitHub Actions drops a job output that holds text it masks as a
  credential, such as a `password` assigned with `=` or `Bearer` and a value;
  when the release notes held such text, the plan output was dropped and every
  build and publish job was skipped. The run now fails unless `host` publishes
  the release, and `scripts/check-release-metadata.py` rejects release notes
  with the patterns seen masked.
- Fixed `mem graph ingest --redact-secrets` writing the unredacted evidence of
  a pending edge into its ambiguity record, where `mem ambiguity list` showed
  it and the store kept it. The edge itself was redacted.
- Fixed writes in every other session waiting for as long as a `mem sync`
  took to reach its remote, with no limit and no error when the network hung.
- Fixed `--scope auto` on hosts other than github.com: the detected scope was
  the raw remote URL, such as `project:git@gitlab.com:group/repo`, which every
  write rejected as invalid and which differed between SSH and HTTPS clones.
- Fixed credentials in an HTTPS remote URL appearing in the scope that
  `mem context --detect` prints and in the `mem prime` header.
- Fixed `mem prime` cutting entries from the front, which left only the
  Trigger of a Trigger / Action / Why memory once the store outgrew the
  budget: an agent saw when each memory applied but not what to do.
- Fixed `mem save` returning `similar_found` for unrelated memories that
  share only the Trigger / Action / Why format. Saving the README example and
  then the getting-started example was held back with a score of `0.81`.
- Fixed writes being rejected as secret-like for ordinary text:
  `token: approximately 8k`, a `password` set to `${DB_PASSWORD}`,
  `API_KEY=$OPENAI_API_KEY`, `access_token: null`, `secret: 一律放 1Password`,
  `Bearer` followed by a phrase such as `authentication-with-refresh`, and
  words that contain `sk-`, such as `task-runner-configuration` and
  `risk-assessment-checklist`.
- Fixed a save without `--force` failing with `Syntax Error` when its content
  held a dangling operator word, such as `IN PROGRESS`, `AND, OR, NOT`, or a
  sentence that ends in `OR`.
- Fixed a write that stopped between its SQLite commit and its search index
  update, for example because the process was killed, leaving an index that
  looked current but missed the write: queries silently left the memory out,
  and the duplicate check of `mem save` let a copy through. Such an index now
  reads as stale until it is rebuilt, and so does an index that missed a raw
  SQL edit or a `git pull` of the store.
- Fixed `mem sync` leaving the graph projection marked fresh after a pull
  that changed only artifacts, so `graph explain`, `graph path`, and
  `prime --focus` did not show the pulled artifacts until `mem graph rebuild`.
- Fixed workflow content with deeply nested flow collections taking minutes
  to parse while the store was locked: a 1 MiB nest of `{a: ` held `mem save`
  for three minutes before it was refused, a merge parsed such a workflow
  again, and one saved with `--no-validate-workflow` was parsed by every
  `mem graph rebuild` and checklist. Workflow YAML or JSON that holds more
  than 1,024 `[` or `{` characters is now refused with a `usage` error before
  it is parsed.
- Fixed `mem doctor` advising `mem reindex` for a store that needs
  `mem migrate`, where `mem reindex` fails too: on a schema v5 store its
  `index` check reported an `error`, because such a store keeps no revision
  yet. The check now reports the index as not checked and points to the
  migration, which rebuilds the index; on a schema newer than the binary, it
  points to a newer binary.
- Fixed the Claude Code session hook hiding why memory was unavailable. Its
  compatibility gate wrote the reason, such as a skill older than `mem`, to
  stderr, which Claude Code never shows the model from a hook that exits 0, so
  an agent saw only `[mnemark unavailable ...]`. The hook now runs the command
  that the policy names, `mem --read-only prime --skill-version <version>`,
  with its stderr sent to stdout, so the reason reaches the session as text
  ahead of that line, whether the skill, the store, or its schema failed the
  gate. `mem setup claude-code` replaces the hook that 0.10.0 through 0.11.x
  installed, and `mem doctor` reports that hook as one of an earlier
  release.

## [0.11.2] - 2026-12-08

### 0.11.2 — Fixed

- Fixed `mem contract --skill-version` suggesting the wrong fix for a version
  mismatch. It always offered `npx skills add` for its own release. After a
  `mem` upgrade, that updated only the skill, left the policy block and session
  hook on the old release, and, without `-g`, installed the skill into the
  current directory. When the `mem` on `PATH` was older than the skill, it
  offered that older skill. Now a skill, policy, or hook that pins an older
  release gets `mem setup <platform>` as `update_command`, which replaces all
  three; when `mem` itself is older, `update_command` is null and
  `recommended_action` asks to upgrade `mem`, or to restart the agent if `PATH`
  still resolves the older binary.
- The bundled skill's compatibility gate now reports `recommended_action` and
  never runs the `update_command` of a `mem` older than the skill, because
  releases up to 0.11.1 offer an older skill there. When `mem` does not
  recognize `--skill-version`, the gate asks for a `mem` upgrade instead of
  offering a skill install.

## [0.11.1] - 2026-12-08

### 0.11.1 — Fixed

- Fixed `mem setup` not updating the policy block and Claude Code hook that an
  earlier release installed. Both pin the installing release's skill version,
  so after an upgrade their compatibility check failed and agents continued
  without memory, while setup reported the policy as drifted without writing it
  and kept the old hook. Setup now replaces both, reports the replaced version
  as `previous_version`, and also recognizes a policy block whose following
  blank line was removed. After upgrading from 0.10.0 or later, rerun
  `mem setup <platform>` for each wired agent.
- Fixed `mem doctor` reporting a Claude Code hook from an earlier release as a
  working custom hook. It now warns when the policy block or hook pins another
  release and points to `mem setup`.

## [0.11.0] - 2026-12-08

### 0.11.0 — Added

- Added reads from store directories that cannot be written, such as a
  read-only mount, a container image path, or a tree after `chmod -R a-w`.
  When SQLite cannot create `memory.db-wal` and `memory.db-shm` there, `mem`
  reopens the database as an immutable snapshot on Unix, refusing a non-empty
  `memory.db-wal` with `safety_violation`; a search whose Tantivy meta lock
  cannot be created reads through a lock-free view. Writable stores keep SQLite
  locking and the meta lock.
- Added `MNEMARK_PROPOSAL_HINT`, which an operator sets to enable the global
  read-only guard and to tell agents how to propose changes instead of writing
  them. The hint appears in `mem config show`, in text and JSON `prime` output
  outside the prior-data block, and as `details.proposal_hint` in a blocked
  command's `safety_violation`, which now also reports `details.effects`.
  `mem contract` ignores it; see
  [ADR 0006](docs/adr/0006-read-only-stores-and-proposal-hint.md).

### 0.11.0 — Changed

- Upgraded Lindera to 7.3 with the 2026-10-21 CC-CEDICT build, which segments
  some Chinese text differently, and bumped the search index schema to 5. The
  next write rebuilds the index; until then, text queries report a stale index.
  Run `mem reindex` once after upgrading.
- Upgraded rusqlite to 0.43, which bundles SQLite 3.54.1 and fixes
  RUSTSEC-2026-0459 (CVE-2026-119375) in the shipped binary, and Tantivy to
  0.27, which keeps index format 7. Every other dependency moved to its newest
  compatible release.
- Replaced the unmaintained chrono (RUSTSEC-2026-0543) with jiff. Stored
  timestamps keep chrono's exact RFC 3339 text; a leap second is now stored as
  `:59`, and UTC timestamps after year 9999 and `gc` cutoffs beyond 9999 years
  are rejected instead of being stored unreadably or matching nothing.
- Raised Rust and the MSRV to 1.100.1. Building from source needs Rust 1.100.1;
  the shell and PowerShell installers ship prebuilt binaries.
- CI and release jobs install Rust with rustup and keep every action SHA pin on
  an exact release, and Apple Silicon artifacts are built and verified on
  macos-15 because GitHub retired the macos-14 image.
- `cargo audit` and `cargo deny` ignore RUSTSEC-2024-0449, which lists
  unsafe-libyaml (used through serde_yaml_ng) as unmaintained without reporting
  a vulnerability, until the workflow YAML parser is replaced.

### 0.11.0 — Fixed

- Fixed store permission hardening re-adding owner write access. On a store its
  owner made read-only, a write that `--read-only` did not block made the store
  root and `memory.db` writable again and, when `.mem.lock` was missing,
  committed. Hardening now only removes group and other access; new stores
  still get modes `0700` and `0600`.

## [0.10.1] - 2026-08-04

### 0.10.1 — Fixed

- Fixed Windows setup rollback for newly created directory symlinks so a later
  hook failure restores earlier policy and skill mutations instead of stopping
  at `remove_file` on the directory link.
- Made release hosting fail closed unless cross-platform verification, all local
  and global artifact builds, and native platform-archive verification succeed.
- Pinned release tooling to Python 3.12.10, the latest exact 3.12 patch available
  for Linux x64, macOS arm64, and Windows x64 in `actions/setup-python`.

## [0.10.0] - 2026-08-04

> Withdrawn after Windows qualification exposed the rollback failure fixed in
> 0.10.1. The tag remains as an audit marker; no 0.10.0 release artifacts are
> supported.

### 0.10.0 — Added

- Added compatibility-first, process-read-only session priming to installed
  policy version 6 and the managed Claude Code hook, including upgrades from
  prior managed policy and hook versions.
- Added global `--read-only` / `MNEMARK_READ_ONLY` enforcement backed by the
  exact command-effect classifier, plus read-only decisions in operation
  inspection.
- Added shared atomic file replacement and transactional rollback across agent
  policy, skill, symlink, and hook setup targets.
- Added versioned save/import wire requests, normalized core-domain requests,
  and typed save outcomes.
- Added bounded-memory stdout spooling plus injected atomic replacement,
  rollback, semantic ingest, and semantic merge regression coverage.

### 0.10.0 — Changed

- Bumped the source contract to 0.10.0 so it no longer reuses the published
  `v0.9.0` identity, and consolidated documentation around canonical
  validation, freshness, evidence, and operational ownership.
- Hardened CLI output against broken pipes and terminal control-sequence
  injection while retaining secret redaction, and added an optional
  `--max-bytes` / `MNEMARK_MAX_BYTES` pre-write stdout bound.
- Migrated the Rust workspace to edition 2024 and Cargo resolver 3.
- Consolidated CLI acceptance tests into one shared integration harness using
  `TempDir`, while retaining an isolated documentation-contract target and
  adding property coverage for atomic writes.
- Split core workflow artifact-reference validation and checklist rendering
  from the schema/ranking façade without changing the public workflow API.
- Expanded local and CI contracts with nextest, sccache, cargo-machete, Ruff,
  gitleaks history/current-source scans, actionlint, zizmor, bounded jobs, a
  50 MiB release size budget, and exact native execution of cargo-dist archive
  binaries on pull requests as well as release tags.
- Raised the declared Rust MSRV from 1.97.0 to 1.97.1 and the measured line
  coverage floor from 84% to 86%.
- Removed Zig from the default Mise toolset; source builds use the platform C/C++
  toolchain while retaining a defensive guard for inherited Zig wrappers.
- Tightened the bundled mnemark skill around compatibility-first session
  priming, process-level read-only guards, parsed command-effect inspection,
  codebase-graph routing, and progressively disclosed CLI guidance.

### 0.10.0 — Fixed

- Ensured direct-main CI exposes the compiled `actionlint` binary on `PATH`
  before validating workflow contracts.
- Recorded the exact release tag for pinned `taiki-e/install-action` SHAs so
  online workflow-security audits can verify pin provenance.

## [0.9.0] - 2026-07-30

> The original `v0.9.0` GitHub Release was withdrawn; this entry describes the
> final reissued build.

### 0.9.0 — Added

- Added a versioned, isolated retrieval-quality fixture and release-binary gate
  covering exact, fuzzy, multilingual, trust/scope, plain-prime, and
  relationship-aware recall, with retained machine-readable reports.
- Added a cross-agent behavior trace protocol and deterministic checker for
  session priming, remember timing, target visibility, sync/workflow approvals,
  secret rejection, and negative routing cases; synthetic reference traces are
  explicitly separated from live-agent evidence.
- Enabled GitHub secret scanning, push protection, and private vulnerability
  reporting, and published repository discovery metadata and topics.

- Added bundled JSON Schema discovery, representative fixtures, stable
  Clap-derived operation IDs, exact parsed command-effect inspection, and a
  generated full CLI surface snapshot.
- Added exact CLI/skill version lockstep with a store-independent fail-closed
  compatibility gate and tag-pinned manual skill installation.
- Added cargo-deny policy, an 84% measured coverage floor, installer checksum
  sidecars, fail-closed archive verification in both generated installers, a
  CycloneDX 1.5 binary SBOM, and global artifact attestations.
- Added a task-oriented documentation hub, compatibility policy, architecture
  decision records, contribution guidance, and GitHub PR/issue templates.
- Added pre-save workflow file validation, optional full helper examples, and
  explicit repository-root checks for repository-owned workflow scripts.
- Added benchmark protocol v2 with sample-level interleaved binary comparisons,
  combined protocol hashes, median absolute deviation, and deterministic
  bootstrap confidence intervals.
- Added a release-build SHA-256 gate for the exact CC-CEDICT source archive
  embedded by Lindera.
- Added retained 10,000-memory interleaved optimization reports and a
  100,000-memory development canary covering latency, sizes, and peak RSS.
- Added the `index_stale_after_write` JSON error code and structured recovery
  details when a durable SQLite write commits before its Tantivy update fails,
  allowing automation to repair the index without blindly retrying the write.

### 0.9.0 — Changed

- JSON error envelopes now include the additive `retryable` field. Typed core
  failures map consistently to usage, compatibility, safety, not-found,
  conflict, and integrity codes while preserving committed-index recovery
  semantics and stable exit statuses.
- Installation documentation now verifies installer bytes before execution.
- Workflow scaffolds now start as rejected drafts with explicit placeholders,
  and agent checklists render fail-closed gates before actions, completion
  criteria, and separate safe success/failure recording commands.
- Reworked and refined the README around portable-memory outcomes, an isolated
  demo, the product lifecycle, retained evidence, graph and retro boundaries,
  common journeys, and explicit production limits.
- Refreshed SHA-pinned GitHub Actions and Rust dependency groups, including
  Lindera 4.0.1 and rusqlite 0.40.1, with Linux, macOS, and Windows verification.
- Removed the duplicate Ubuntu MSRV lane from pull-request CI while retaining
  stable Linux and Rust 1.97 Linux/macOS/Windows coverage across the two
  workflows; direct `main` pushes still run both stable and MSRV lanes.
- Split deterministic graph materialization into rebuild orchestration,
  memory, workflow, artifact, and shared insertion modules without changing
  graph identities or traversal behavior.
- Split workflow command dispatch into focused listing, display, scaffold,
  validation, and run-recording handlers without changing CLI or JSON output.
- Split agent-platform setup into policy, platform, skill-link, and hook modules
  while preserving managed-file conflict checks and upgrade behavior.
- Split doctor diagnostics into store, platform, and report modules while
  preserving check order, status levels, and recovery guidance.
- Split maintenance commands into migration, runtime contract/config, history,
  stats, audit, garbage-collection, and rendering modules without changing SQL
  or output formats.

### 0.9.0 — Fixed

- Release verification now installs Python 3.13 before running the
  `tomllib`-based version checker, and CLI-surface drift tests normalize CRLF
  checkouts on Windows.

### 0.9.0 — Performance

- Reduced the Tantivy writer memory budget from 50 MB to 20 MB after
  interleaved 10,000-memory trials cut import peak RSS from about 210 MiB to
  about 119 MiB with no material throughput regression.
- Overlapped bundle hashing with archive compression after validation;
  the retained interleaved 10,000-memory comparison reduced median export
  latency by about 18%.

## [0.8.0] - 2026-07-17

### 0.8.0 — Added

- Added `mem contract` for store-independent machine-interface and persisted-
  format version discovery, plus versioned JSON error envelopes and contract
  regression tests.
- Added a clean-tree release-readiness gate, an isolated bundle recovery drill,
  portable benchmark guardrails, retained CI benchmark artifacts, and a
  production deployment/recovery/rollback guide.

### 0.8.0 — Changed

- Release smoke verification now restores and validates memory, workflow-run,
  artifact, graph, and local-sync state; release CI also gates bounded benchmark
  correctness on Linux.
- Workflow validation now rejects unsupported schema versions instead of only
  checking that `schema_version` is present.

### 0.8.0 — Fixed

- Native macOS release builds ignore the known inherited Mise Zig `CC`/`CXX`
  override that passes an incompatible architecture spelling to cc-rs.
- Doctor reports active rather than historical memory count, v4 policy upgrades
  handle a missing final newline, and scope detection recognizes GitHub's
  `ssh://git@github.com/...` remote form.

## [0.7.0] - 2026-07-14

### 0.7.0 — Breaking changes

- Removed the former `setup agent-policy` subcommand. Agent setup is now
  exclusively user-level through `mem setup <platform>`; project knowledge
  remains logically scoped inside the active runtime store.

### 0.7.0 — Added

- Added the global `--json-errors` automation contract for machine-readable
  Clap and runtime failures, with secret-like values redacted from the JSON
  message.
- Added a repository security threat model, explicit encryption/authenticity
  boundaries, Windows ACL guidance, and automated weekly dependency updates.
- Added CJK and mixed-language query coverage plus bundle path-allowlist and
  credential-family regression tests.
- Added `mem import --summary-only` for bounded-memory large-import reporting
  without changing the default per-item result contract.

### 0.7.0 — Changed

- Unified ordinary saves and bulk imports behind one
  trust/provenance/version/changelog persistence pipeline.
- Added package metadata, stripped release symbols, and stale-binary version
  gates to smoke and benchmark scripts.
- Split graph health reporting into its own module.
- Decomposed the graph façade into model, query, materialization, identifier,
  and store modules, with semantic ingest, merge, projection, and review kept in
  separate units without changing the public graph API.
- Removed the dormant hidden `query --semantic` branch; lexical/fuzzy search
  and evidence-bearing graph retrieval remain the explicit non-RAG interfaces.

### 0.7.0 — Fixed

- Fuzzy queries now use the same multilingual analyzer as indexing instead of
  splitting only on whitespace, so Chinese and mixed-language typo searches
  use compatible terms.
- `mem doctor` now reports that automatic user-only ACL verification is
  unavailable on non-Unix platforms instead of silently omitting the permission
  boundary.

### 0.7.0 — Performance

- Graph materialization reuses cached SQLite node/edge upsert statements,
  reducing repeated SQL preparation during full rebuilds.
- JSON array import now performs a bounded-memory validation pass and then
  streams 500-item transaction chunks instead of retaining the full parsed
  array; malformed JSON is rejected before any chunk is written.
- Bulk index completion feeds 500-memory batches through one shared Tantivy
  writer/commit instead of cloning every changed document at once.

## [0.6.0] - 2026-07-13

### 0.6.0 — Breaking changes

- Store discovery is runtime-only: `--home`, `MNEMARK_HOME`, user config,
  then `~/.mnemark`. Source checkouts are never selected implicitly.
- Reads no longer initialize or migrate stores. Use explicit backup-first
  `mem migrate --dry-run` and `mem migrate`.
- `mem query` is no-touch by default; use `--touch` for access telemetry and
  `--repair-index` for explicit index repair.
- `mem sync` no longer pushes by default. Use `--push` only after explicit
  approval.
- `--source manual` requires `--user-confirmed`; unattested imported/merged
  claims are downgraded.
- Secret-like durable values reject writes by default. Explicit
  `--redact-secrets` replaces detected values with `[REDACTED]`.
- Memory names are unique within scope (`UNIQUE(scope, name)`); use
  `id:<memory-id>` for explicit ID resolution.

### 0.6.0 — Added

- Schema v5 store UUIDs, durable event UIDs, origin metadata,
  manual-confirmation provenance, strict RFC3339 lifecycle fields, Unix
  permission hardening, and explicit same-version repair for pre-release v5
  stores.
- Explainable local graph memory with deterministic materialization, semantic
  edge review/revisions, scoped traversal, direction control, weighted path
  tie-breaking, audit, and focused priming.
- Deterministic query reranking across lexical relevance, source trust,
  confidence, scope specificity, and recency, with `--explain-score`.
- Bundle v2 online SQLite snapshots, streaming per-file SHA-256 manifests,
  archive/resource bounds, strict SQLite schema-object validation, and
  rollback-safe replacement.
- Agent-memory acceptance tests for read-only behavior, lifecycle isolation,
  scope isolation, secret leakage, durable merge idempotence, and skill
  packaging.
- Reproducible scale benchmarks with repeated p50/p95 measurements, peak RSS,
  artifact sizes, correctness assertions, binary/script hashes, cache metadata,
  and per-stage `bundle export --profile` timings.
- Configurable bounded query candidate retrieval through
  `[query].candidate_limit` (default 10,000; range 200-100,000).

### 0.6.0 — Fixed

- Expired, deleted, and superseded memories no longer leak into ordinary query,
  prime, workflow, retro, or graph recall.
- Query no longer repairs or recreates stale/missing indexes during read-only
  operation; writes rebuild incomplete indexes, and store/index symlinks are
  rejected.
- Secret validation now covers memory metadata, workflow runs, ambiguities,
  semantic graph state/revisions, artifacts, bundles, and merge side tables;
  artifact add/update/check rejects direct and intermediate symlinks before
  scanning, redaction, or hashing.
- Merge, bundle merge, and sync conflict resolution preserve and idempotently
  remap ambiguities, changelog events, workflow runs, semantic edges, and
  semantic revisions; sync checkpoints merged WAL, disables Git
  hooks/signing/prompts, validates and rolls back unsafe pulls, rebuilds the
  local index, and refuses residual bundle-replacement backups that could
  bypass secret scanning.
- Soft delete, supersede, ambiguity cleanup, and audit repair now increment
  retained memory versions for reliable optimistic concurrency.
- Prime text/JSON output now treats `--budget` as a hard character limit,
  including focused graph context, and reports when the fixed envelope cannot
  fit; ranked sections now apply ordering and `LIMIT` in SQLite instead of
  loading all matching memories.
- Query now pushes exact tag, scope, type, lifecycle, and expiry filters into
  Tantivy and uses adaptive bounded over-fetch before deterministic reranking.
- JSON import now reuses one connection, commits 500-row chunks with per-item
  savepoints, and updates graph/index dirty state once per chunk while
  preserving partial-success summaries.
- Bundle SQLite snapshots use larger cooperative backup steps, removing the
  fixed throttling that dominated export time without weakening snapshot
  consistency.
- Missing rebuildable graph tables are recreated and rebuilt without treating
  durable semantic tables as disposable.
- Release tags are gated by Linux/macOS/Windows tests and native binary smoke
  checks; release Actions are SHA-pinned and platform artifacts receive
  build-provenance attestations.
- The installed skill includes every referenced file, including
  `references/graph-rules.md`, and policy v5 reflects explicit migration,
  redaction, and push gates.
