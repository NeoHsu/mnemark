#!/usr/bin/env python3
"""Advance every versioned surface of the mnemark source to VERSION in lockstep.

Edits the workspace and mem-cli manifests, the workspace entries in Cargo.lock,
tag-pinned docs, schema $id URLs, schema fixtures, agent-behavior evals, and the
bundled skill, then recomputes the agent-eval fixture digest. A minor or major
bump also moves the wording that names only the minor version. In CHANGELOG.md,
a development bump opens `## [Unreleased — VERSION]`, and --release-date dates
that entry for release qualification.

Nothing is written unless every edit applies and no other tracked file still
names the current version, so a new version pin cannot be skipped silently.
Release history and retained live evidence under evals/live/, which records the
version that produced it, keep their mentions.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from collections.abc import Callable
from pathlib import Path

SEMVER = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$"
)
ISO_DATE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
# Files in which every mention of the current version pins the source contract.
PINNED_FILES = (
    "README.md",
    "docs/compatibility.md",
    "docs/evaluation.md",
    "docs/getting-started.md",
    "docs/performance.md",
    "docs/schemas/fixtures/contract-v1.json",
    "docs/schemas/fixtures/skill-compatibility-v1.json",
    "evals/agent-behavior-v1.json",
    "evals/agent-behavior-reference-v1.json",
    "scripts/check-skill-version.py",
    "skills/mnemark/SKILL.md",
    "skills/mnemark/compatibility.json",
    "skills/mnemark/references/cli-guide.md",
)
SCHEMA_DIRECTORY = "docs/schemas"
# Wording that names only the minor version, such as "Source version 0.11".
MINOR_WORDING = (
    ("SECURITY.md", "Source version {} "),
    ("docs/runtime-model.md", "Source version {} "),
    ("docs/compatibility.md", "Version {} contract"),
)
WORKSPACE_PACKAGES = ("mem-core", "mnemark")
EVAL_FIXTURE = "evals/agent-behavior-v1.json"
EVAL_REFERENCE = "evals/agent-behavior-reference-v1.json"
CHANGELOG = "CHANGELOG.md"
# Files whose remaining mentions are release history or other packages.
UNPINNED_FILES = frozenset({CHANGELOG, "Cargo.lock"})
# Retained evidence records the version that produced it.
UNPINNED_DIRECTORIES = ("evals/live/",)

Replacement = str | Callable[[re.Match[str]], str]


class BumpError(Exception):
    """An edit that cannot apply; the bump writes nothing."""


class Edits:
    """Pending file contents, read and written as exact UTF-8 bytes."""

    def __init__(self, repo: Path) -> None:
        self.repo = repo
        self.original: dict[str, str] = {}
        self.updated: dict[str, str] = {}

    def text(self, relative: str) -> str:
        if relative not in self.updated:
            try:
                text = (self.repo / relative).read_bytes().decode("utf-8")
            except (OSError, UnicodeDecodeError) as error:
                raise BumpError(f"cannot read {relative}: {error}") from error
            self.original[relative] = text
            self.updated[relative] = text
        return self.updated[relative]

    def substitute(
        self,
        relative: str,
        pattern: re.Pattern[str],
        replacement: Replacement,
        label: str,
        expected: int | None = None,
    ) -> None:
        text, count = pattern.subn(replacement, self.text(relative))
        if count == 0 or (expected is not None and count != expected):
            wanted = "at least one" if expected is None else str(expected)
            raise BumpError(f"{relative}: expected {wanted} {label}, found {count}")
        self.updated[relative] = text

    def changed(self) -> dict[str, str]:
        return {
            relative: text
            for relative, text in self.updated.items()
            if text != self.original[relative]
        }


def release_date(value: str) -> str:
    parsed = None
    if ISO_DATE.fullmatch(value):
        try:
            parsed = datetime.date.fromisoformat(value)
        except ValueError:
            parsed = None
    if parsed is None:
        raise argparse.ArgumentTypeError(f"{value!r} is not a date such as 2026-12-31")
    return parsed.isoformat()


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("version", help="new version, for example 1.2.3")
    parser.add_argument(
        "--release-date",
        type=release_date,
        help="date the changelog entry for release qualification (YYYY-MM-DD)",
    )
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="repository root",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="list the files without writing"
    )
    return parser.parse_args()


def version_pattern(version: str) -> re.Pattern[str]:
    """Match `version`, but not a longer version that contains it."""
    return re.compile(rf"(?<![0-9.]){re.escape(version)}(?!\.?[0-9])")


def version_parts(version: str) -> tuple[int, int, int]:
    match = SEMVER.fullmatch(version)
    if match is None:
        raise BumpError(f"{version!r} is not a SemVer version such as 1.2.3")
    return int(match[1]), int(match[2]), int(match[3])


def minor_version(version: str) -> str:
    major, minor, _patch = version_parts(version)
    return f"{major}.{minor}"


def toml_document(edits: Edits, relative: str) -> dict:
    try:
        return tomllib.loads(edits.text(relative))
    except tomllib.TOMLDecodeError as error:
        raise BumpError(f"{relative} is not valid TOML: {error}") from error


def workspace_version(edits: Edits) -> str:
    try:
        version = toml_document(edits, "Cargo.toml")["workspace"]["package"]["version"]
    except (KeyError, TypeError) as error:
        raise BumpError("Cargo.toml has no workspace.package.version") from error
    if not isinstance(version, str):
        raise BumpError("Cargo.toml workspace.package.version is not a string")
    return version


def check_versions(old: str, new: str) -> None:
    old_parts = version_parts(old)
    new_parts = version_parts(new)
    if new == old:
        raise BumpError(f"the workspace is already at {old}")
    if new_parts < old_parts:
        raise BumpError(f"{new} is older than the current version {old}")


def bump_manifests(edits: Edits, old: str, new: str) -> None:
    quoted = re.escape(old)
    edits.substitute(
        "Cargo.toml",
        re.compile(rf'(?m)^version = "{quoted}"$'),
        lambda _match: f'version = "{new}"',
        "workspace version line",
        expected=1,
    )
    edits.substitute(
        "crates/mem-cli/Cargo.toml",
        re.compile(rf'version = "={quoted}"'),
        lambda _match: f'version = "={new}"',
        "exact mem-core requirement",
        expected=1,
    )
    for package in WORKSPACE_PACKAGES:
        edits.substitute(
            "Cargo.lock",
            re.compile(rf'(?m)^name = "{package}"\nversion = "{quoted}"$'),
            lambda _match, package=package: f'name = "{package}"\nversion = "{new}"',
            f"{package} lock entry",
            expected=1,
        )

    if workspace_version(edits) != new:
        raise BumpError(f"Cargo.toml workspace.package.version is not {new}")
    mem_cli = toml_document(edits, "crates/mem-cli/Cargo.toml")
    requirement = mem_cli.get("dependencies", {}).get("mem-core", {})
    if not isinstance(requirement, dict) or requirement.get("version") != f"={new}":
        raise BumpError(f"crates/mem-cli/Cargo.toml does not require mem-core ={new}")
    for package in toml_document(edits, "Cargo.lock").get("package", []):
        if package.get("name") in WORKSPACE_PACKAGES and package.get("version") != new:
            raise BumpError(f"Cargo.lock {package.get('name')} is not at {new}")


def pinned_files(repo: Path) -> list[str]:
    schemas = sorted((repo / SCHEMA_DIRECTORY).glob("*.schema.json"))
    if not schemas:
        raise BumpError(f"{SCHEMA_DIRECTORY} has no published JSON Schemas")
    return [*PINNED_FILES, *(f"{SCHEMA_DIRECTORY}/{path.name}" for path in schemas)]


def bump_pins(edits: Edits, old: str, new: str) -> None:
    pattern = version_pattern(old)
    for relative in pinned_files(edits.repo):
        edits.substitute(relative, pattern, lambda _match: new, f"mention of {old}")


def bump_minor_wording(edits: Edits, old: str, new: str) -> None:
    old_minor, new_minor = minor_version(old), minor_version(new)
    if old_minor == new_minor:
        return
    for relative, template in MINOR_WORDING:
        current = template.format(old_minor)
        edits.substitute(
            relative,
            re.compile(re.escape(current)),
            lambda _match, template=template: template.format(new_minor),
            repr(current),
        )


def refresh_eval_digest(edits: Edits) -> None:
    digest = hashlib.sha256(edits.text(EVAL_FIXTURE).encode("utf-8")).hexdigest()
    edits.substitute(
        EVAL_REFERENCE,
        re.compile(r'("fixture_sha256":\s*")[0-9a-f]{64}(")'),
        lambda match: f"{match[1]}{digest}{match[2]}",
        "fixture_sha256 value",
        expected=1,
    )


def bump_changelog(edits: Edits, new: str, date: str | None) -> None:
    text = edits.text(CHANGELOG)
    lines = text.splitlines()
    unreleased = f"## [Unreleased — {new}]"
    if any(line.startswith(f"## [{new}] - ") for line in lines):
        return
    if unreleased in lines:
        if date is not None:
            edits.substitute(
                CHANGELOG,
                re.compile(rf"(?m)^{re.escape(unreleased)}$"),
                lambda _match: f"## [{new}] - {date}",
                "unreleased heading",
                expected=1,
            )
        return
    if date is not None:
        raise BumpError(
            f"{CHANGELOG} has no {unreleased!r} entry to date; "
            f"write the {new} entry under that heading first"
        )
    newest = re.search(r"(?m)^## \[", text)
    if newest is None:
        raise BumpError(f"{CHANGELOG} has no version heading")
    start = newest.start()
    edits.updated[CHANGELOG] = f"{text[:start]}{unreleased}\n\n{text[start:]}"


def tracked_files(repo: Path) -> list[str]:
    completed = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z"],
        capture_output=True,
        check=False,
    )
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()
        raise BumpError(f"git ls-files failed: {detail}")
    return [path for path in completed.stdout.decode("utf-8").split("\0") if path]


def remaining_mentions(edits: Edits, old: str) -> list[str]:
    pattern = version_pattern(old)
    remaining = []
    for relative in tracked_files(edits.repo):
        if relative in UNPINNED_FILES or relative.startswith(UNPINNED_DIRECTORIES):
            continue
        text = edits.updated.get(relative)
        if text is None:
            try:
                text = (edits.repo / relative).read_bytes().decode("utf-8")
            except (OSError, UnicodeDecodeError):
                continue
        if pattern.search(text):
            remaining.append(relative)
    return remaining


def plan(repo: Path, new: str, date: str | None) -> tuple[str, dict[str, str]]:
    edits = Edits(repo)
    old = workspace_version(edits)
    check_versions(old, new)
    bump_manifests(edits, old, new)
    bump_pins(edits, old, new)
    bump_minor_wording(edits, old, new)
    refresh_eval_digest(edits)
    bump_changelog(edits, new, date)

    remaining = remaining_mentions(edits, old)
    if remaining:
        raise BumpError(
            f"{old} still appears in {', '.join(remaining)}; add each file to "
            "PINNED_FILES in scripts/bump-version.py or reword the mention"
        )
    changes = edits.changed()
    for relative, text in changes.items():
        if relative.endswith(".json"):
            try:
                json.loads(text)
            except json.JSONDecodeError as error:
                raise BumpError(
                    f"{relative} would not be valid JSON: {error}"
                ) from error
    return old, changes


def main() -> int:
    args = parse_args()
    try:
        repo = args.repo.resolve(strict=True)
        old, changes = plan(repo, args.version, args.release_date)
    except (BumpError, OSError) as error:
        sys.stderr.write(f"version bump failed: {error}\n")
        return 1

    if args.dry_run:
        for relative in sorted(changes):
            sys.stdout.write(f"would update {relative}\n")
        sys.stdout.write(
            f"dry run: {old} -> {args.version} would change {len(changes)} files\n"
        )
        return 0
    for relative, text in sorted(changes.items()):
        (repo / relative).write_bytes(text.encode("utf-8"))
    sys.stdout.write(
        f"advanced {old} -> {args.version} in {len(changes)} files; "
        "verify with python3 scripts/check-skill-version.py\n"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
