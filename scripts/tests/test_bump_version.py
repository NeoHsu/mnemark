from __future__ import annotations

import hashlib
import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "bump-version.py"
OLD = "1.2.3"
SPEC = importlib.util.spec_from_file_location("bump_version", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
BUMP = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BUMP)


class BumpVersionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="mnemark-bump-version-")
        self.root = pathlib.Path(self.temporary.name)
        files = {
            "Cargo.toml": (
                '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.2.3"\n'
                'rust-version = "1.85.0"\n'
            ),
            "crates/mem-cli/Cargo.toml": (
                '[dependencies]\nmem-core = { path = "../mem-core", version = "=1.2.3" }\n'
            ),
            "Cargo.lock": "".join(
                f'[[package]]\nname = "{name}"\nversion = "1.2.3"\n\n'
                for name in ("mem-core", "mnemark", "third-party")
            ),
            "CHANGELOG.md": "# Changelog\n\n## [1.2.3] - 2026-01-02\n\n- Shipped.\n",
            "SECURITY.md": "Source version 1.2 does not encrypt stores.\n",
            "docs/runtime-model.md": "Source version 1.2 does not encrypt stores.\n",
            "docs/compatibility.md": (
                "This policy describes `1.2.3`.\n\n| Surface | Version 1.2 contract |\n"
            ),
            "README.md": "Documents `1.2.3` and v1.2.3, not 1.2.30 or 11.2.3.\n",
            "docs/schemas/example-v1.schema.json": json.dumps(
                {"$id": "https://example.invalid/blob/v1.2.3/example-v1.schema.json"}
            ),
            "evals/agent-behavior-reference-v1.json": json.dumps(
                {"fixture_sha256": "0" * 64, "skill_version": OLD}
            ),
        }
        for relative in BUMP.PINNED_FILES:
            if relative not in files:
                files[relative] = (
                    json.dumps({"version": OLD})
                    if relative.endswith(".json")
                    else f"pinned {OLD}\n"
                )
        for relative, text in files.items():
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        self.git("init", "-q")
        self.git("add", "-A")

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def git(self, *args: str) -> None:
        subprocess.run(["git", "-C", str(self.root), *args], check=True)

    def bump(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.root), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def read(self, relative: str) -> str:
        return (self.root / relative).read_text(encoding="utf-8")

    def snapshot(self) -> dict[str, bytes]:
        return {
            str(path.relative_to(self.root)): path.read_bytes()
            for path in self.root.rglob("*")
            if path.is_file() and ".git" not in path.relative_to(self.root).parts
        }

    def test_patch_bump_updates_every_pin_and_opens_a_changelog_entry(self) -> None:
        result = self.bump("1.2.4")

        self.assertEqual(result.returncode, 0, result.stderr)
        for relative in BUMP.PINNED_FILES:
            self.assertIn("1.2.4", self.read(relative), relative)
            self.assertIsNone(BUMP.version_pattern(OLD).search(self.read(relative)))
        self.assertEqual(
            self.read("README.md"),
            "Documents `1.2.4` and v1.2.4, not 1.2.30 or 11.2.3.\n",
        )
        self.assertIn('\nversion = "1.2.4"\n', self.read("Cargo.toml"))
        self.assertIn('version = "=1.2.4"', self.read("crates/mem-cli/Cargo.toml"))
        lock = self.read("Cargo.lock")
        self.assertIn('name = "mnemark"\nversion = "1.2.4"', lock)
        self.assertIn('name = "third-party"\nversion = "1.2.3"', lock)
        self.assertIn("v1.2.4", self.read("docs/schemas/example-v1.schema.json"))
        self.assertIn("Source version 1.2 ", self.read("SECURITY.md"))
        digest = hashlib.sha256(
            (self.root / "evals/agent-behavior-v1.json").read_bytes()
        ).hexdigest()
        reference = json.loads(self.read("evals/agent-behavior-reference-v1.json"))
        self.assertEqual(reference["fixture_sha256"], digest)
        self.assertIn(
            "## [Unreleased — 1.2.4]\n\n## [1.2.3] - 2026-01-02",
            self.read("CHANGELOG.md"),
        )

    def test_minor_release_dates_the_entry_and_moves_minor_wording(self) -> None:
        (self.root / "CHANGELOG.md").write_text(
            "# Changelog\n\n## [Unreleased — 1.3.0]\n\n### 1.3.0 — Added\n\n"
            "- New.\n\n## [1.2.3] - 2026-01-02\n",
            encoding="utf-8",
        )

        result = self.bump("1.3.0", "--release-date", "2026-12-09")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "## [1.3.0] - 2026-12-09\n\n### 1.3.0 — Added", self.read("CHANGELOG.md")
        )
        self.assertIn("Source version 1.3 ", self.read("SECURITY.md"))
        self.assertIn("Source version 1.3 ", self.read("docs/runtime-model.md"))
        self.assertIn("Version 1.3 contract", self.read("docs/compatibility.md"))

    def test_retained_live_evidence_keeps_the_version_it_ran(self) -> None:
        evidence = json.dumps({"cli_version": OLD}) + "\n"
        path = self.root / "evals/live/entry.json"
        path.parent.mkdir(parents=True)
        path.write_text(evidence, encoding="utf-8")
        self.git("add", "-A")
        result = self.bump("1.2.4")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.read("evals/live/entry.json"), evidence)

    def test_refuses_without_writing_anything(self) -> None:
        (self.root / "docs/extra.md").write_text(f"Pinned {OLD}.\n", encoding="utf-8")
        before = self.snapshot()
        cases = {
            ("1.2.4",): "docs/extra.md",
            ("v1.2.4",): "not a SemVer version",
            ("1.2",): "not a SemVer version",
            ("1.2.2",): "older than the current version",
            (OLD,): "already at",
        }
        self.git("add", "docs/extra.md")
        for args, message in cases.items():
            with self.subTest(args=args):
                result = self.bump(*args)
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)
                self.assertEqual(self.snapshot(), before)

        self.git("rm", "-q", "--cached", "docs/extra.md")
        result = self.bump("1.2.4", "--release-date", "2026-12-09")
        self.assertEqual(result.returncode, 1)
        self.assertIn("Unreleased — 1.2.4", result.stderr)
        self.assertEqual(self.snapshot(), before)

        result = self.bump("1.2.4", "--release-date", "2026-02-30")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.snapshot(), before)

    def test_dry_run_lists_changes_without_writing(self) -> None:
        before = self.snapshot()

        result = self.bump("1.2.4", "--dry-run")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("would update Cargo.lock", result.stdout)
        self.assertIn("would update skills/mnemark/SKILL.md", result.stdout)
        self.assertIn("dry run: 1.2.3 -> 1.2.4", result.stdout)
        self.assertEqual(self.snapshot(), before)


class RepositoryBumpTests(unittest.TestCase):
    def test_this_repository_can_prepare_its_next_minor_release(self) -> None:
        """A tracked file that names the current version outside the pins,
        such as a test literal, stops release preparation. This finds it in
        the change that adds it rather than when the release is prepared."""
        if not (ROOT / ".git").exists():
            self.skipTest("the bump lists tracked files with git")
        current = BUMP.workspace_version(BUMP.Edits(ROOT))
        major, minor, _patch = BUMP.version_parts(current)

        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--repo",
                str(ROOT),
                f"{major}.{minor + 1}.0",
                "--dry-run",
            ],
            capture_output=True,
            text=True,
            check=False,
        )

        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
