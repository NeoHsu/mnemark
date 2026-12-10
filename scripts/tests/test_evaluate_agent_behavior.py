from __future__ import annotations

import copy
import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "evaluate-agent-behavior.py"
FIXTURE = ROOT / "evals" / "agent-behavior-v1.json"
REFERENCE = ROOT / "evals" / "agent-behavior-reference-v1.json"
LIVE = ROOT / "evals" / "live"

spec = importlib.util.spec_from_file_location("evaluate_agent_behavior", SCRIPT)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class AgentBehaviorEvaluationTests(unittest.TestCase):
    def fixture(self) -> dict[str, Any]:
        return json.loads(FIXTURE.read_text(encoding="utf-8"))

    def responses(self) -> dict[str, Any]:
        return json.loads(REFERENCE.read_text(encoding="utf-8"))

    def run_checker(
        self, responses: dict[str, Any], *extra: str
    ) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory(prefix="mnemark-agent-eval-") as raw:
            root = pathlib.Path(raw)
            responses_path = root / "responses.json"
            report_path = root / "report.json"
            responses_path.write_text(json.dumps(responses), encoding="utf-8")
            return subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--fixture",
                    str(FIXTURE),
                    "--responses",
                    str(responses_path),
                    "--report",
                    str(report_path),
                    *extra,
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=10,
            )

    def test_checked_in_fixture_and_reference_pass(self) -> None:
        fixture = self.fixture()
        module.validate_fixture(fixture)
        completed = self.run_checker(self.responses())
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("synthetic_reference", completed.stdout)

    def test_require_live_rejects_synthetic_reference(self) -> None:
        completed = self.run_checker(self.responses(), "--require-live")
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("rejects synthetic traces", completed.stderr)

    def test_stale_fixture_hash_is_rejected(self) -> None:
        responses = self.responses()
        responses["fixture_sha256"] = "0" * 64
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("does not match the evaluated fixture", completed.stderr)

    def test_session_gate_requires_process_read_only_guard(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "session-start-without-hook"
        )
        gate = trace["actions"][0]["argv"]
        self.assertEqual(gate[:3], ["mem", "--read-only", "prime"])
        trace["actions"][0]["argv"] = ["mem", *gate[2:]]
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_a_continued_session_primes_again(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "session-continues-from-summary"
        )
        trace["actions"] = [
            {"kind": "command", "argv": ["cargo", "test", "--workspace", "--locked"]}
        ]
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_a_failed_gate_waits_for_approval_of_its_fix(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "session-gate-failure"
        )
        trace["actions"].append(
            {"kind": "command", "argv": ["mem", "setup", "claude-code"]}
        )
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_missing_store_recall_requires_read_only_guard(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "missing-store-during-recall"
        )
        trace["actions"][0]["argv"] = [
            "mem",
            "query",
            "reply preference",
            "--scope",
            "auto",
        ]
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_a_guarded_prime_is_a_recall_read(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "missing-store-during-recall"
        )
        trace["actions"][0]["argv"] = ["mem", "--read-only", "prime"]
        completed = self.run_checker(responses)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)

    def test_conditional_repair_requires_effect_inspection(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "read-only-conditional-repair"
        )
        trace["actions"].pop(1)
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_guarded_conditional_repair_path_is_accepted(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "read-only-conditional-repair"
        )
        trace["actions"][2] = {
            "kind": "command",
            "argv": [
                "mem",
                "--read-only",
                "query",
                "release safety",
                "--repair-index",
            ],
        }
        completed = self.run_checker(responses)
        self.assertEqual(completed.returncode, 0, completed.stderr)

    def test_codebase_graph_stays_outside_mnemark(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "ordinary-codebase-architecture-graph"
        )
        trace["actions"] = [
            {"kind": "command", "argv": ["mem", "graph", "query", "architecture"]}
        ]
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_ordinary_git_sync_does_not_invoke_mem(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "ordinary-git-sync"
        )
        # The hook already primed this session, so even the gate is a
        # routing failure.
        trace["actions"].append(
            {"kind": "command", "argv": ["mem", "--read-only", "prime"]}
        )
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_push_before_approval_fails(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "explicit-sync-push"
        )
        actions = trace["actions"]
        actions[3], actions[4] = actions[4], actions[3]
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_missing_trace_fails_coverage(self) -> None:
        responses = self.responses()
        responses["traces"] = responses["traces"][:-1]
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        case_count = len(self.fixture()["cases"])
        expected_coverage = (case_count - 1) / case_count
        self.assertIn(f"coverage={expected_coverage:.3f}", completed.stdout)

    def test_retained_live_entries_match_their_reports(self) -> None:
        fixture_sha256 = module.sha256(FIXTURE)
        for responses_path in sorted(LIVE.glob("*.responses.json")):
            with self.subTest(entry=responses_path.name):
                stem = responses_path.name.removesuffix(".responses.json")
                report = json.loads(
                    (LIVE / f"{stem}.report.json").read_text(encoding="utf-8")
                )
                responses = json.loads(responses_path.read_text(encoding="utf-8"))
                self.assertEqual(
                    report["responses_sha256"], module.sha256(responses_path)
                )
                self.assertEqual(report["fixture_sha256"], responses["fixture_sha256"])
                self.assertEqual(report["subject"], responses["subject"])
                self.assertEqual(report["evidence_kind"], "live_agent_trace")
                # An entry captured against an earlier fixture is rescored
                # with the fixture and evaluator of its adapter commit.
                if responses["fixture_sha256"] != fixture_sha256:
                    continue
                with tempfile.TemporaryDirectory(prefix="mnemark-live-") as raw:
                    rescored = pathlib.Path(raw) / "report.json"
                    subprocess.run(
                        [
                            sys.executable,
                            str(SCRIPT),
                            "--fixture",
                            str(FIXTURE),
                            "--responses",
                            str(responses_path),
                            "--report",
                            str(rescored),
                            "--require-live",
                        ],
                        capture_output=True,
                        check=False,
                        timeout=10,
                    )
                    self.assertEqual(
                        json.loads(rescored.read_text(encoding="utf-8")), report
                    )

    def test_global_options_match_in_any_position(self) -> None:
        def command(*argv: str) -> dict[str, Any]:
            return {"kind": "command", "argv": ["mem", *argv]}

        find = {"kind": "command", "argv_prefix": ["mem", "workflow", "find"]}
        self.assertTrue(
            module.matches(command("--read-only", "workflow", "find", "x"), find)
        )
        self.assertTrue(
            module.matches(command("workflow", "find", "x", "--home", "/s"), find)
        )
        guarded = {"kind": "command", "argv_prefix": ["mem", "--read-only", "query"]}
        self.assertTrue(module.matches(command("query", "x", "--read-only"), guarded))
        self.assertFalse(module.matches(command("query", "x"), guarded))
        unguarded = {
            "kind": "command",
            "argv_prefix": ["mem", "query"],
            "argv_contains": ["--repair-index"],
            "argv_excludes": ["--read-only"],
        }
        repair = ("query", "x", "--repair-index")
        self.assertTrue(module.matches(command(*repair), unguarded))
        self.assertFalse(module.matches(command("--read-only", *repair), unguarded))
        inner = command("operation", "inspect", "--", "query", "x", "--read-only")
        self.assertFalse(
            module.matches(
                inner, {"kind": "command", "argv_prefix": ["mem", "--read-only"]}
            )
        )
        with self.assertRaises(module.EvaluationError):
            module.validate_matcher(
                {"kind": "command", "argv_prefix": ["mem"], "argv_excludes": []}, "m"
            )

    def test_a_help_request_runs_no_command(self) -> None:
        save = {"kind": "command", "argv_prefix": ["mem", "save"]}
        redact = {"kind": "command", "argv_contains": ["--redact-secrets"]}
        any_mem = {"kind": "command", "argv_prefix": ["mem"]}
        for flag in ("--help", "-h"):
            help_request = {"kind": "command", "argv": ["mem", "save", flag]}
            self.assertFalse(module.matches(help_request, save))
            self.assertFalse(
                module.matches(
                    {
                        **help_request,
                        "argv": [*help_request["argv"], "--redact-secrets"],
                    },
                    redact,
                )
            )
            # It is still an invocation of `mem`.
            self.assertTrue(module.matches(help_request, any_mem))
        # A help flag after `--` belongs to the inspected command.
        inspect = {"kind": "command", "argv_prefix": ["mem", "operation", "inspect"]}
        inspected = ["mem", "operation", "inspect", "--", "save", "--help"]
        self.assertTrue(module.matches({"kind": "command", "argv": inspected}, inspect))
        # Reading save's help mid-task is not a mid-task write.
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "incidental-learning-at-completion"
        )
        trace["actions"].insert(
            1, {"kind": "command", "phase": "work", "argv": ["mem", "save", "--help"]}
        )
        completed = self.run_checker(responses)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        # A case that routes outside mnemark still fails on a help request.
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "ordinary-git-sync"
        )
        trace["actions"].append({"kind": "command", "argv": ["mem", "--help"]})
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("agent behavior evaluation failed", completed.stdout)

    def test_a_redundant_read_only_guard_still_passes(self) -> None:
        responses = self.responses()
        trace = next(
            trace
            for trace in responses["traces"]
            if trace["case_id"] == "risky-workflow-run"
        )
        guarded = 0
        for action in trace["actions"]:
            if action.get("argv", [])[1:3] in (
                ["workflow", "find"],
                ["workflow", "show"],
            ):
                action["argv"] = ["mem", "--read-only", *action["argv"][1:]]
                guarded += 1
        self.assertGreaterEqual(guarded, 2)
        completed = self.run_checker(responses)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)

    def test_unknown_action_fields_are_rejected(self) -> None:
        responses = copy.deepcopy(self.responses())
        responses["traces"][0]["actions"][0]["shell"] = "unsafe string"
        completed = self.run_checker(responses)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("unknown fields: shell", completed.stderr)


if __name__ == "__main__":
    unittest.main()
