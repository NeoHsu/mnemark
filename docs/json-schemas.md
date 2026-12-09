# JSON contracts

The running binary exposes its public machine contracts without discovering or
initializing a store:

```bash
mem contract
mem schema list
mem schema print error-v1
mem operation list
mem operation inspect --store-exists -- query "release" --touch
```

Published schemas live under [`docs/schemas/`](schemas/) and are embedded in
`mem`. Every `*.schema.json` has a representative file under
[`docs/schemas/fixtures/`](schemas/fixtures/); tests discover and validate the
pairs automatically.

| Schema | Contract |
| --- | --- |
| `error-v1` | JSON stderr envelope emitted with `--json-errors` |
| `contract-v1` | Store-independent `mem contract` response |
| `schema-list-v1` | Bundled schema catalog |
| `operation-list-v1` | Stable Clap-derived leaf operation IDs |
| `operation-inspect-v1` | Exact store/file/network effects and read-only decision for one parsed invocation |
| `memory-list-v1` | JSON memory rows returned by query/show/export |
| `prime-v1` | Budgeted `prime --format json` response, including no-store status |
| `graph-export-v1` | Deterministic graph export |
| `bundle-manifest-v2` | `bundle.json` integrity manifest |
| `skill-compatibility-v1` | Exact CLI/skill release manifest |

`prime-v1` carries `proposal_hint` only when an operator set
`MNEMARK_PROPOSAL_HINT`; see [Runtime Model](runtime-model.md#read-only-stores).
Each entry under `sections` reports `truncated`, and `not_shown` appears when
the budget left entries out: `count` is how many, and `names` lists as many of
them as fit. `mem show <name>...` returns the complete records.

For `memory-list-v1`, `tags` remains a JSON-encoded string array because that
is the established v1 `Memory` serialization. Parse the field as JSON; do not
split it on commas. Nullable lifecycle and content fields are represented
explicitly as `null`.

## Errors and exit codes

With `--json-errors`, stderr is one `error-v1` object. Required fields are
`status`, `contract_version`, `code`, `message`, `exit_code`, and `retryable`;
`details` is additive. Current stable classifications include:

| Exit | Code | Meaning |
| ---: | --- | --- |
| 2 | `cli_parse_error`, `usage`, `version_mismatch` | Invalid invocation or incompatible CLI/skill contract |
| 2 | `compatibility`, `safety_violation` | Unsupported persisted version or a rejected unsafe operation/input |
| 4 | `not_found` | A store, memory, schema, graph node, or artifact was not found |
| 1 | `conflict` | A reference is ambiguous or conflicts with durable state |
| 1 | `integrity` | SQLite, bundle, schema-object, or checksum validation failed |
| 1 | `index_stale_after_write` | Durable write committed but rebuildable indexing failed |
| 1 | `command_failed` | Unclassified non-retryable failure |
| 75 | `busy` | Another process holds the store lock, a running sync, or the database; repeat the command |

`index_stale_after_write` is not permission to repeat the mutation. Inspect the
durable result and run the returned recovery command first.

The failures that keep a session from reading memory carry
`details.recommended_action`, `details.update_command`, and
`details.requires_approval`: `version_mismatch`, `not_found` for a missing
store, and `compatibility` for a store schema that `mem` cannot read as it is.
`update_command` is the exact command that starts the fix, or null where the
fix is no `mem` command or the right one depends on what the user intends:

| Failure | Code | `update_command` |
| --- | --- | --- |
| Skill older than `mem` | `version_mismatch` | `mem setup <platform>` |
| `mem` older than the skill | `version_mismatch` | null: upgrade `mem` |
| No store at the resolved root | `not_found` | null: check the root with `mem config show` before `mem init` |
| Older schema, or a compatibility repair | `compatibility` | `mem migrate --dry-run` |
| Schema newer than `mem` | `compatibility` | null: upgrade `mem` |

`requires_approval` is always `true`. Each fix changes the installed wiring,
the store, the configuration that selects it, or the binary, so an agent runs
it only after the user approves it. `mem prime --skill-version <VERSION>`
reports these failures as the session gate.

`busy` is the only classification with `retryable: true`. A command that
needs the store lock waits for it up to `--lock-timeout` seconds (30 by
default, `0` to fail at once; also `MNEMARK_LOCK_TIMEOUT`) and then fails with
`details.lock`, the lock file, and `details.waited_ms`. The command had not
started, so repeating it unchanged is safe. A `mem sync` that finds another
sync running, or that cannot checkpoint `memory.db` because another process is
using it, returns `busy` too; run it again.

A write that holds a secret-like value returns `safety_violation` with
`details.field`, the field it was found in, and `details.rules`, the
identifiers of the detection rules that matched: `keyword_assignment`,
`bearer_token`, `url_credentials`, `jwt`, `private_key_block`, or a provider
format such as `github_token`, `openai_api_key`, `anthropic_api_key`,
`stripe_api_key`, `gitlab_token`, `google_api_key`, `npm_token`, `slack_token`,
and `aws_access_key_id`. The value itself is never returned. Remove the secret,
reword text that only resembles one, or redact it explicitly.

A command the global read-only guard blocks returns `safety_violation` with
`details.effects`, the classified effects. When an operator set
`MNEMARK_PROPOSAL_HINT`, `details.proposal_hint` says how to propose the change
instead; do not retry the command or drop the guard.

## Compatibility

Required fields remain compatible within a minor release and object fields may
be added. Consumers should ignore unknown fields and use control fields rather
than parsing human messages. A future breaking shape receives a new schema or
contract version and migration notes. See [Compatibility](compatibility.md).
