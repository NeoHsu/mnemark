#!/usr/bin/env python3
"""Validate release version metadata and clean-worktree requirements."""

from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys
import tomllib

RELEASE_DATE_RE = re.compile(
    r"(?:19|20)\d{2}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12]\d|3[01])"
)

VERSIONED_DOCS = (
    "README.md",
    "docs/getting-started.md",
    "docs/performance.md",
    "skills/mnemark/references/cli-guide.md",
)
WORKSPACE_PACKAGES = ("mnemark", "mem-core")

# GitHub Actions masks text that looks like a credential and drops a job output
# that holds any; the release notes reach the publish jobs in one, so the run
# then skips every build and publish job. The service sends its patterns to the
# runner, so these are the ones seen masked in a release run, not its full list.
MASKED_BY_ACTIONS = re.compile(r"(?i)password=\S+|\bbearer\s+\S+")


def read_text(path: pathlib.Path, errors: list[str]) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except OSError as error:
        errors.append(f"cannot read {path}: {error}")
        return ""


def command_output(command: list[str], errors: list[str]) -> str:
    try:
        completed = subprocess.run(command, capture_output=True, text=True, check=False)
    except OSError as error:
        errors.append(f"cannot run {' '.join(command)}: {error}")
        return ""
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip()
        errors.append(f"command failed ({' '.join(command)}): {detail}")
        return ""
    return completed.stdout


def release_notes(changelog: str, *headings: str) -> str:
    """The changelog section under the first line that starts with a heading."""
    lines = changelog.splitlines()
    for index, line in enumerate(lines):
        if line.startswith(headings):
            section = lines[index + 1 :]
            end = next(
                (
                    number
                    for number, text in enumerate(section)
                    if text.startswith("## [")
                ),
                len(section),
            )
            return "\n".join(section[:end])
    return ""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=pathlib.Path(__file__).resolve().parents[1],
    )
    parser.add_argument("--release-tag", default="")
    parser.add_argument("--allow-dirty", action="store_true")
    args = parser.parse_args()

    root = args.root.resolve()
    errors: list[str] = []
    cargo_toml = read_text(root / "Cargo.toml", errors)
    version_match = re.search(
        r'(?ms)^\[workspace\.package\].*?^version = "([^"]+)"', cargo_toml
    )
    if version_match is None:
        errors.append("Cargo.toml has no workspace.package version")
        version = ""
    else:
        version = version_match.group(1)

    lock = read_text(root / "Cargo.lock", errors)
    try:
        lock_packages = tomllib.loads(lock).get("package", [])
    except tomllib.TOMLDecodeError as error:
        errors.append(f"Cargo.lock is not valid TOML: {error}")
        lock_packages = []
    for package in WORKSPACE_PACKAGES:
        versions = {
            entry.get("version")
            for entry in lock_packages
            if entry.get("name") == package and isinstance(entry.get("version"), str)
        }
        if not versions:
            errors.append(f"Cargo.lock is missing workspace package {package}")
        elif versions != {version}:
            errors.append(
                f"Cargo.lock {package} versions {sorted(versions)!r} != {version}"
            )

    tag = args.release_tag.strip()
    changelog = read_text(root / "CHANGELOG.md", errors)
    release_prefix = f"## [{version}] - "
    release_heading = bool(
        version
        and any(
            line.startswith(release_prefix)
            and RELEASE_DATE_RE.fullmatch(line.removeprefix(release_prefix))
            for line in changelog.splitlines()
        )
    )
    unreleased_heading = f"## [Unreleased — {version}]"
    if tag and not release_heading:
        errors.append(
            f"CHANGELOG.md has no dated release heading for {version}; "
            f"replace {unreleased_heading!r} before qualification"
        )
    elif version and not release_heading and unreleased_heading not in changelog:
        errors.append(
            f"CHANGELOG.md has neither a dated {version} release heading nor "
            f"{unreleased_heading!r}"
        )

    if version:
        notes = release_notes(changelog, release_prefix, unreleased_heading)
        for match in MASKED_BY_ACTIONS.finditer(notes):
            masked = " ".join(match.group().split()).rstrip("`'\",.;:)")
            errors.append(
                f"CHANGELOG.md notes for {version} contain {masked!r}, which GitHub "
                "Actions masks as a credential, so the release workflow would drop "
                "the plan output and publish nothing; describe it in words"
            )

    expected = f"source version `{version}`"
    for relative in VERSIONED_DOCS:
        if expected not in read_text(root / relative, errors):
            errors.append(f"{relative} does not identify {expected}")

    if tag and tag not in (version, f"v{version}"):
        errors.append(f"release tag {tag!r} does not match {version} or v{version}")

    head = command_output(["git", "-C", str(root), "rev-parse", "HEAD"], errors).strip()
    candidate_tags = {tag} if tag else set()
    for candidate in sorted(candidate_tags):
        listed = command_output(
            ["git", "-C", str(root), "tag", "--list", candidate], errors
        ).splitlines()
        if candidate not in listed:
            continue
        tagged_commit = command_output(
            ["git", "-C", str(root), "rev-list", "-n", "1", candidate], errors
        ).strip()
        if head and tagged_commit and tagged_commit != head:
            errors.append(
                f"existing tag {candidate} points to {tagged_commit}, not HEAD {head}; "
                "bump the version instead of reusing a published tag"
            )

    status = command_output(
        ["git", "-C", str(root), "status", "--porcelain", "--untracked-files=all"],
        errors,
    )
    if status.strip() and not args.allow_dirty:
        errors.append(
            "release qualification requires a clean Git worktree; "
            "use --allow-dirty only for development validation"
        )

    if errors:
        sys.stderr.write("release metadata check failed:\n")
        for error in errors:
            sys.stderr.write(f"- {error}\n")
        return 1

    qualifier = " (dirty development override)" if status.strip() else ""
    print(f"release metadata ok: {version}{qualifier}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
