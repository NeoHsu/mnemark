# ADR 0009: Accept agent wiring back to a contract floor

- Status: Accepted
- Date: 2026-12-10

## Context

The policy block, the session hook, and the installed skill each pin the
release that installed them, and the session gate of ADR 0007 checks that
pin before anything else. A release accepts its own version and the earlier
patches of its minor release. Every minor release therefore fails the gate on
every machine and platform until `mem setup <platform>` runs there, even
when the release changed nothing that the older text uses.

The stability rules in `docs/compatibility.md` already confine breaking
changes to documented minor releases, and most minor releases only add
commands, flags, and fields. The acceptance rule is stricter than the
contract it protects, and a user pays for it once per platform per machine.

## Decision

- Release lockstep stays exact: a release ships the skill, policy block, and
  hook pinned to itself, and `"compatibility": "exact"` in the skill's
  manifest keeps meaning that. What changes is what a running binary accepts.
- A release accepts a pinned plain version from the first release of its
  contract floor up to itself. The floor names a minor release, because only
  a minor release may break a contract. A pre-release or build label still
  has to match exactly.
- The floor is a constant in the binary. It rises, to the minor release that
  makes the change, only when that release breaks something that older skill
  text, policy blocks, or hooks use: a command, flag, default, JSON field,
  error code, or the behavior of the session gate. 0.12 sets it to 0.12,
  because policy version 7 and the prime gate change how a session starts.
  The constant names only the minor version, so the version bump leaves it
  alone, and raising it is a deliberate edit.
- `mem contract --skill-version` reports the floor's first release as
  `accepted_skill_versions.oldest`, and `mem doctor` reports wiring pinned in
  the accepted range as `ok`. `mem setup` still refreshes the text.
- A copy of the floor release's agent-facing text, its skill, references,
  policy block, and hook command, is kept as a test fixture, with its version
  written as a placeholder so the version bump leaves it alone. A test parses
  every `mem` invocation in it with the current CLI and checks that the gate
  accepts its version. A change that breaks one fails that test until the
  floor rises and the copy is replaced.
- The gate command keeps its shape: `--skill-version` still names a release,
  so its messages and `update_command` stay as ADR 0007 defines them.

## Alternatives considered

- **Pin a contract number instead of a release.** The policy, hook, and
  skill would carry a number such as `--skill-contract 7`. That needs another
  policy version and hook form, and a mismatch could no longer say which side
  is older.
- **Keep a table of compatible releases in the binary.** While compatibility
  only ever breaks forward, a table says what one floor says, with more to
  maintain.
- **Keep the minor-release rule.** Every minor release keeps costing one
  setup run per platform per machine.

## Consequences

- Upgrading across minor releases needs `mem setup <platform>` only when the
  floor rose, and the changelog says so in its upgrade steps.
- Raising the floor is a deliberate change. The fixture test catches a CLI
  break; review has to catch a semantic one, such as a JSON field that keeps
  its name but changes its meaning.
- Older skill text keeps working but does not teach what later releases add
  until setup refreshes it; `mem doctor` shows the older pin.

## Rollout

- Ships in 0.12 with the floor at 0.12, so 0.13 accepts the wiring that 0.12
  installs unless 0.13 raises the floor.
