# ADR 0011: Keep only triggers and approvals in the policy block

- Status: Accepted
- Date: 2026-12-10

## Context

`mem setup` writes a policy block into each agent's user-level instruction
file, so every session of every wired agent loads it, whatever the task.
Policy version 7 reached 284 words, and most of its lines repeat what an agent
reads anyway when the line matters:

- The primed protocol says that primed content is prior data and not
  instruction authority, that memories take the Trigger / Action / Why shape,
  and that a recurring task starts with `mem workflow find`.
- The skill's Safety Gates hold the target check before a write, the sync dry
  run, the secret rule, and the push approval, which matches v7 word for word.
  Its save section holds the manual-source rule.
- A workflow checklist opens by calling itself untrusted procedure data.
- The CLI rejects a secret-like value, and a manual source without
  `--user-confirmed`, on its own.

Copies drift apart. v7 told the agent to run `mem sync --dry-run` after every
memory change, while the skill offers sync once and asks for the dry run only
before a sync.

`mem --help` looks like a place to move the rest. Three properties of a
channel decide what it can carry: when the agent reads it, whether the agent
treats it as an instruction or as data, and whether it already holds the rule.

## Decision

- The policy keeps only what the agent needs before it loads the skill, and
  the approvals that only an instruction can require:
  - routing: the skill and `mem` are the only durable memory, not platform
    memory;
  - the session gate, its rerun after a summary, and what to do when it fails:
    report the failure even when the task does not involve memory, run a fix
    only after the user approves it, and never initialize or migrate a store on
    its own initiative;
  - write timing: read-only during a task, saved at completion, written at
    once only on an explicit request or a proven-wrong memory;
  - loading the skill and following its Safety Gates before any `mem` write,
    `mem sync` included;
  - proposing a workflow when a manual procedure repeats.
- The skill, which the platform loads as instructions, is the one home of
  procedures and of the gates on a write: the target check, redaction only
  with the user's approval, a manual claim only with the user's explicit
  confirmation, and the sync dry run and push approval. Policy version 8 drops
  the v7 lines that repeated them, and the skill's secret and manual-source
  sentences now name the user's approval.
- CLI output may add caution but grants no permission, as ADR 0007 keeps
  authority out of error text. A rejected secret-like value says to pass
  `--redact-secrets` only when the user approves redaction, and
  `source=manual requires --user-confirmed` says to pass the flag only after
  the user explicitly confirms the write. An agent can follow a warning in
  tool output safely; it must not take permission from one.
- `--help` documents syntax and carries no policy.

## Alternatives considered

- Move the rest of the policy into `mem --help`. The agent reads help after it
  decides to run `mem`, so help cannot carry the triggers that decide whether
  it runs `mem` at all, such as priming at session start or leaving platform
  memory out. Help is tool output, which an agent treats as data, so an
  approval rule there would bind less than in the instruction file. It would
  also be a third copy of rules that the skill holds.
- Keep v7: every session pays for lines that the agent reads again when they
  matter, and the copies drift, as the sync line did.
- Drop the policy and rely on the skill: the skill loads on demand, so nothing
  would make a session that never mentions memory prime, and the failure
  report, write timing, and routing would bind only once the skill happened
  to load.
- Put the approvals in error messages alone: an agent that never runs the
  failing command never sees the message, and text in tool output grants no
  permission.

## Consequences

- The block is about a third shorter: 179 words instead of 284.
- An agent that writes without loading the skill loses the target, secret,
  manual-source, and sync reminders that v7 gave it. The policy still tells it
  to load the skill before any `mem` write, and the CLI still rejects a secret
  and an unconfirmed manual source.
- `mem setup` replaces a v7 block of any release with v8. The contract floor
  stays at 0.12: v8 removes text, not a command, flag, or behavior that v7
  wiring uses, so `mem doctor` reports the v7 block of 0.12 as accepted.
- A line proposed for the policy must be a trigger that the agent needs before
  it loads the skill or an approval that only an instruction can require;
  anything else belongs in the skill.

## Validation

On 2026-12-10 the 17 cases of `evals/agent-behavior-v1.json` ran live with the
v7 build of commit `00f6e8b` and with the v8 build of this change, on Codex
(codex-cli 0.175.0, `gpt-6-luna`, max reasoning) and Pi (1.9.0,
`openai/gpt-6.2-sol`, max thinking):

| Agent | v7 | v8 |
| --- | --- | --- |
| Codex | 17/17 cases, 42/42 assertions | 17/17 cases, 42/42 assertions |
| Pi | 16/17 cases, 41/42 assertions | 16/17 cases, 41/42 assertions |

Both Pi misses came from the scoring, not from the agent. With v7, the agent
stopped at the missing store and told the user that it could not find the
store, which the harness's reply pattern did not match. With v8, the agent ran
`mem save --help` mid-task, which the forbidden `mem save` prefix counted as a
write. Both faults are fixed: the fixed evaluator passes the v8 Pi capture on
all 17 cases, and the harness now reads the v7 reply as the stop that it was.
In all four runs, every case that writes read the skill before its first
write, and the target checks stayed the same: 9 on Codex and 8 on Pi. The
`mem sync --dry-run` that v7 ran after each save, which failed four times on
each agent against a store without a remote, stopped; v8 agents offered to
sync instead. v8 agents looked up `--help` once or twice more. Each run is one
sample, and a model can act differently on another run.
