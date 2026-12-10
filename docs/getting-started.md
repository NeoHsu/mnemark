# Getting Started

This guide covers installing `mem`, initializing one private store, saving and
querying the first memory, and wiring one coding agent.
It documents source version `0.13.0`. Verify `mem --version` and use the matching
Git tag and GitHub Release after its artifact workflow succeeds.

## Install a verified release

Prefer release assets over building from source.

### macOS and Linux

```bash
base=https://github.com/NeoHsu/mnemark/releases/latest/download
curl --proto '=https' --tlsv1.2 -LsSfO "$base/mnemark-installer.sh"
curl --proto '=https' --tlsv1.2 -LsSfO "$base/mnemark-installer.sh.sha256"
if command -v sha256sum >/dev/null; then
  sha256sum -c mnemark-installer.sh.sha256
else
  shasum -a 256 -c mnemark-installer.sh.sha256
fi
sh mnemark-installer.sh
mem --version
```

### Windows PowerShell

```powershell
$base = "https://github.com/NeoHsu/mnemark/releases/latest/download"
Invoke-WebRequest "$base/mnemark-installer.ps1" -OutFile mnemark-installer.ps1
Invoke-WebRequest "$base/mnemark-installer.ps1.sha256" -OutFile mnemark-installer.ps1.sha256
$expected = ((Get-Content -Raw mnemark-installer.ps1.sha256).Trim() -split '\s+')[0]
$actual = (Get-FileHash -Algorithm SHA256 mnemark-installer.ps1).Hash.ToLowerInvariant()
if ($actual -ne $expected) { throw "installer checksum verification failed" }
& .\mnemark-installer.ps1
mem --version
```

Direct archives are published for:

| Platform | Asset |
| --- | --- |
| Apple Silicon macOS | `mnemark-aarch64-apple-darwin.tar.xz` |
| Intel macOS | `mnemark-x86_64-apple-darwin.tar.xz` |
| ARM64 Linux | `mnemark-aarch64-unknown-linux-gnu.tar.xz` |
| x64 Linux | `mnemark-x86_64-unknown-linux-gnu.tar.xz` |
| x64 Windows | `mnemark-x86_64-pc-windows-msvc.zip` |

Release assets include checksum sidecars, a CycloneDX SBOM, and GitHub
build-provenance attestations. Verify the archive attestation when GitHub CLI is
available:

```bash
archive=mnemark-aarch64-apple-darwin.tar.xz
gh attestation verify "$archive" --repo NeoHsu/mnemark
```

## Initialize the intended store

Store discovery is `--home → MNEMARK_HOME → user config → ~/.mnemark`. A source
checkout is never selected implicitly. Inspect the resolved target before the
first write:

```bash
mem config show
mem init
mem doctor
```

Do not initialize a path until the reported root is the private location you
intend to use. Stores and bundles are plaintext; read
[Security](../SECURITY.md) before storing sensitive private material.

## Save and query the first memory

```bash
mem save \
  --type feedback \
  --name no_emoji \
  --scope global \
  --source manual \
  --user-confirmed \
  --tags '["style:no-emoji"]' \
  --content 'Trigger: user-facing replies. Action: do not use emoji. Why: explicit preference.'
mem --read-only query "emoji" --format compact
mem --read-only query "name:no_emoji" --raw-query
```

Supported memory types are `user`, `feedback`, `project`, `reference`,
`preference`, and `workflow`. Manual provenance requires `--user-confirmed`.
Secret-like values reject writes unless explicit destructive redaction is
approved.

## Wire one coding agent

Setup writes user-level policy and skill files; for Claude Code, Codex, and
Antigravity it also adds a session-start hook. Preview one platform before
applying it:

```bash
mem setup list
mem setup pi --dry-run
mem setup pi
mem doctor --platform pi
```

Replace `pi` with one platform you actually use:

- `claude-code`
- `codex`
- `antigravity`
- `opencode`

Setup is idempotent. The shared skill is installed under
`~/.agents/skills/mnemark`. Pi and OpenCode read that directory themselves.
Claude Code, Codex, and Antigravity read their own skill directory, where
setup keeps a managed symlink to the shared copy. Every platform also receives
the policy block in its instruction file.

For Antigravity the link is `~/.gemini/config/skills/mnemark`, which its App,
CLI (`agy`), and IDE read, and the policy block goes in `~/.gemini/GEMINI.md`.
The Gemini CLI that came before it reads the same instruction file and finds
the shared copy in `~/.agents/skills`, so `mem setup antigravity` wires it
too. `mem setup gemini-cli`, the platform's name before 0.13, still works.

The session-start hook runs the command that the policy names, so the context
is there before the agent's first reply. `--no-hook` leaves it out, and the
policy block then has the agent run the command itself, as it does on Pi and
OpenCode.

| Platform | Hooks file | What the hook prints |
| --- | --- | --- |
| Claude Code | `~/.claude/settings.json` | the context as text |
| Codex | `~/.codex/hooks.json` | the context as text |
| Antigravity | `~/.gemini/config/hooks.json`, as the hook named `mnemark` | JSON `injectSteps` with one system message |

Codex skips a hook until you trust it: after `mem setup codex` adds or changes
the hook, run `/hooks` in Codex and trust it. Until then the policy block
still has the agent run the command. For Antigravity, the hook command ends in
`--hook-output antigravity`, which prints the context, or the reason there is
none, in the JSON that Antigravity reads, and exits 0 either way.

After upgrading `mem`, rerun setup for every platform you wired. It replaces
the skill and the policy block with those of the new release and updates the
version that the session hook pins. Until then, agents keep the previous
wiring, which the session gate accepts back to the contract floor (see
[Agent skill lockstep](compatibility.md#agent-skill-lockstep)); with wiring
from before the floor, the gate reports the older skill and agents continue
without memory. A release that changes the store schema also needs
`mem migrate --dry-run`, then `mem migrate`; see
[Upgrade and rollback](production.md#upgrade-and-rollback).

The installed policy has the agent run one command before its first reply in
a session, and again when the conversation continues from a summary, unless a
delimited context block was already injected. The session hook runs the
same command:

```bash
mem --read-only prime --skill-version 0.13.0
```

This session gate checks that `mem` accepts the skill, that the store exists,
and that `mem` reads its schema, then prints the context. A failure prints no
context, and its error names the cause and the fix: `mem setup <platform>` for
a skill older than `mem`, an upgrade for a `mem` older than the skill,
`mem config show` to check the resolved root when there is no store, and
`mem migrate --dry-run` for an older schema. The agent shows the message once,
continues with memory unavailable, and runs the fix only once the user approves
it; it never initializes or migrates a store on its own. The Claude Code hook
puts the same message into the session context ahead of its
`[mnemark unavailable ...]` line.

## Configure private Git sync

The store must be its own Git repository, never an enclosing source repository.
Change to the `root` reported by `mem config show`, then configure a private
remote:

```bash
cd ~/.mnemark
git init -b main
git remote add origin <private-repo-url>
mem sync --dry-run
mem sync
```

A normal sync creates a local checkpoint and fetches only when a remote exists.
Pass `--push` only after reviewing the dry-run result. An agent asks for your
approval of that result first, even when you asked for the push.

When two machines both wrote to the store since they last synced, sync merges
them by meaning. A memory that one machine alone changed, retired, or removed
ends up that way on both, and so does an artifact that one machine alone
registered or removed. A memory that both machines changed differently keeps
its local content and waits in `mem ambiguity list --pending`. Sync stops,
leaving the store as it was before the fetch, when both machines changed one
artifact file or gave one artifact name to different files; make the two agree
on one machine, sync it, and run the sync again on the other.

Sync keeps two Git settings files in the store: `.gitignore`, for the
rebuildable index and the lock files, and `.gitattributes`, which turns off
Git's line-ending conversion. Git for Windows converts by default, and the
checksum of an artifact file matches only when every machine holds the same
bytes.

## Manual skill installation

`mem setup <platform>` is preferred because it installs the exact embedded
skill. An equivalent exact-version manual install, followed by a check that
`mem` accepts the skill, is:

```bash
npx skills add https://github.com/NeoHsu/mnemark/tree/v0.13.0 --skill mnemark
mem --json-errors contract --skill-version 0.13.0
```

For development from a local checkout:

```bash
npx skills add ./skills/mnemark
```

## Next steps

| Need | Read |
| --- | --- |
| System overview | [Overview](overview.md) |
| Store discovery and effects | [Runtime Model](runtime-model.md) |
| Workflow, artifacts, bundles, and retrospectives | [Workflows](workflows.md) |
| Graph retrieval | [Graph Memory](graph-memory.md) |
| Machine contracts | [Compatibility](compatibility.md) and [JSON Contracts](json-schemas.md) |
| Backup, recovery, and incidents | [Production Operations](production.md) |
| Repository development | [Development](development.md) |
