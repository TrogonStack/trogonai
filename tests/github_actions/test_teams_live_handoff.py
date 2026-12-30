"""Exercise the local teams:live-handoff mise task with isolated stubs."""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / ".config/mise/tasks/teams/live-handoff"
SWIFT_REL = Path("rsworkspace/crates/teams/trogon-team-rpc/tests/fixtures/team-local-model.swift")
TARGET = "//rsworkspace/crates/provider/trogon-model-access:trogon-model-access_test"
TEAM_RPC_TARGET = "//rsworkspace/crates/teams/trogon-team-rpc:trogon-team-rpc_bin_unit_test"
FILTERS = [
    "ready_pair_joined_rpc_two_preissued_guests_managed_autonomous_over_tls",
    "ready_pair_joined_rpc_two_preissued_guests_managed_over_tls",
    "ready_pair_joined_rpc_recovers_lost_sender_response_managed_over_tls",
]
HYBRID_FILTERS = [
    "three_agents_hybrid_review_keeps_private_acp_turns_off_channel",
    "three_agents_hybrid_review_selects_sage_by_standing_private_role",
]
CONNECTORS_FILTERS = [
    "packaged_on_demand_review_elicitation_accepts_security_once",
    "packaged_run_role_skips_generic_offer_and_completes_one_private_assignment",
    "packaged_worker_uses_standing_authority_without_a_human_offer",
    "packaged_worker_completes_a_queued_request_after_sender_reconnect",
    "packaged_workers_complete_under_pinned_session_inventory",
]
DECLINE_FILTER = "ready_pair_joined_rpc_two_preissued_guests_managed_decline_over_tls"
EXPIRY_FILTER = "ready_pair_joined_rpc_two_preissued_guests_managed_expired_over_tls"
WITHDRAWN_FILTER = "ready_pair_joined_rpc_two_preissued_guests_managed_withdrawn_over_tls"
REGISTRY_FILTER = "ready_pair_joined_rpc_signed_registry_pair_managed_over_tls"
OWNED_RECOVERY_FILTER = (
    "ready_pair_joined_rpc_reconciles_after_owned_sender_worker_loss_across_host_replacement_managed_over_tls"
)
OWNED_FILTERS = [
    OWNED_RECOVERY_FILTER,
    "ready_pair_joined_rpc_two_owned_guests_managed_autonomous_over_tls",
    "ready_pair_joined_rpc_two_owned_guests_managed_over_tls",
]
HOST_REPLACEMENT_FILTER = (
    "ready_pair_joined_rpc_reconciles_after_sender_worker_loss_across_host_replacement_managed_over_tls"
)
HYBRID_ROLE_MODES = (
    "missing-sage",
    "extra-sage",
    "misallocated-sage",
    "missing-remy",
    "extra-remy",
    "misallocated-remy",
)
CONNECTORS_ROLE_MODES = (
    "missing-remy",
    "extra-remy",
    "misallocated-remy",
    "missing-author",
    "extra-author",
    "misallocated-author",
    "missing-quinn",
    "extra-quinn",
    "misallocated-quinn",
)


def write_executable(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class TeamsLiveHandoffTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="teams-live-handoff-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.calls = self.root / "calls.jsonl"
        self.env = {
            **os.environ,
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "TMPDIR": str(self.root / "tmp"),
            "usage_apple": "false",
            "usage_all": "false",
            "usage_decline": "false",
            "usage_expiry": "false",
            "usage_host_replacement": "false",
            "usage_hybrid": "false",
            "usage_connectors": "false",
            "usage_registry": "false",
            "usage_review_panel": "false",
        }
        self.env.pop("DOCKER_HOST", None)
        self.env.pop("TROGONAI_TEAM_TEST_AGENT", None)
        self.env.pop("TROGONAI_TEAM_REVIEW_SOCKET", None)
        self.env.pop("TROGONAI_TEAM_REVIEW_CONSOLE", None)
        self.env.pop("TROGONAI_TEAM_REVIEW_NODE", None)
        (self.root / "tmp").mkdir()
        self.task_root = self.root / "repo"
        self.install_task_tree()
        self.write_default_tools()

    def install_task_tree(self):
        task = self.task_root / ".config/mise/tasks/teams/live-handoff"
        task.parent.mkdir(parents=True)
        shutil.copyfile(TASK, task)
        task.chmod(0o755)
        swift = self.task_root / SWIFT_REL
        swift.parent.mkdir(parents=True)
        swift.write_text("// stub adapter\n", encoding="utf-8")
        self.env["MISE_PROJECT_ROOT"] = str(self.task_root)

    def write_default_tools(self):
        write_executable(
            self.bin / "docker",
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "log = os.environ['FAKE_CALL_LOG']\n"
            "with open(log, 'a', encoding='utf-8') as handle:\n"
            "    handle.write(json.dumps({'tool': 'docker', 'argv': sys.argv[1:]}) + '\\n')\n"
            "if sys.argv[1:3] == ['context', 'inspect']:\n"
            "    print(os.environ.get('FAKE_DOCKER_HOST', 'unix:///var/run/docker.sock'))\n"
            "    raise SystemExit(0)\n"
            "raise SystemExit('unexpected docker invocation')\n",
        )
        write_executable(
            self.bin / "xcrun",
            "#!/usr/bin/env python3\n"
            "import json, os, pathlib, sys\n"
            "log = os.environ['FAKE_CALL_LOG']\n"
            "with open(log, 'a', encoding='utf-8') as handle:\n"
            "    handle.write(json.dumps({'tool': 'xcrun', 'argv': sys.argv[1:]}) + '\\n')\n"
            "if sys.argv[1:3] != ['swiftc', '-warnings-as-errors']:\n"
            "    raise SystemExit('unexpected xcrun invocation')\n"
            "out = pathlib.Path(sys.argv[sys.argv.index('-o') + 1])\n"
            "out.write_text('#!/bin/sh\\necho ok\\n', encoding='utf-8')\n"
            "out.chmod(0o755)\n",
        )
        write_executable(
            self.bin / "bazel",
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "log = os.environ['FAKE_CALL_LOG']\n"
            "mode = os.environ.get('FAKE_BAZEL_MODE', 'pass')\n"
            "with open(log, 'a', encoding='utf-8') as handle:\n"
            "    handle.write(json.dumps({\n"
            "        'tool': 'bazel',\n"
            "        'argv': sys.argv[1:],\n"
            "        'cwd': os.getcwd(),\n"
            "        'docker_host': os.environ.get('DOCKER_HOST'),\n"
            "        'agent': os.environ.get('TROGONAI_TEAM_TEST_AGENT'),\n"
            "    }) + '\\n')\n"
            "cases = [arg.split('=', 1)[1] for arg in sys.argv\n"
            "         if arg.startswith('--test_arg=ready_pair')\n"
            "         or arg.startswith('--test_arg=three_agents_hybrid')\n"
            "         or arg.startswith('--test_arg=packaged_')]\n"
            "count = len(cases)\n"
            "hybrid = any(c.startswith('three_agents_hybrid') for c in cases)\n"
            "connectors = any(c.startswith('packaged_') for c in cases)\n"
            "pass_modes = (\n"
            "    'pass', 'duplicate', 'wrong-case', 'misplaced', 'unexpected-review',\n"
            "    'missing-lead', 'withdrawn-lead', 'withdrawn-review', 'duplicate-recovery',\n"
            "    'missing-sage', 'extra-sage', 'misallocated-sage',\n"
            "    'missing-remy', 'extra-remy', 'misallocated-remy',\n"
            "    'missing-author', 'extra-author', 'misallocated-author',\n"
            "    'missing-quinn', 'extra-quinn', 'misallocated-quinn',\n"
            "    'missing-panel', 'duplicate-panel',\n"
            ")\n"
            "review = any(arg.startswith('--test_env=TROGONAI_TEAM_REVIEW_SOCKET=') for arg in sys.argv)\n"
            "if mode in pass_modes:\n"
            "    print(f'running {count} tests')\n"
            "    for i, case in enumerate(cases):\n"
            "        if mode == 'wrong-case' and i == 1: case = cases[0]\n"
            "        print(f'test session::tests::{case} ... ', end='')\n"
            "        if connectors:\n"
            "            pinned = case == 'packaged_workers_complete_under_pinned_session_inventory'\n"
            "            roles = (['author', 'session-remy', 'session-quinn'] if pinned\n"
            "                     else ['session-remy'])\n"
            "            change, _, agent = mode.partition('-')\n"
            "            role = 'author' if agent == 'author' else 'session-' + agent\n"
            "            if change == 'misallocated':\n"
            "                # Move one completion from the pinned case to the first synthetic case.\n"
            "                change = 'missing' if pinned else ('extra' if i == 0 else '')\n"
            "            if change == 'missing' and role in roles: roles.remove(role)\n"
            "            if change == 'extra': roles.append(role)\n"
            "            for role in roles:\n"
            "                print(f'Local test agent {role} completed with 42 bytes')\n"
            "            continue\n"
            "        if hybrid:\n"
            "            roles = ['author', 'session-remy', 'session-sage', 'session-remy', 'session-quinn']\n"
            "            change, _, agent = mode.partition('-')\n"
            "            if change == 'misallocated': change = 'extra' if i == 0 else 'missing'\n"
            "            if change == 'missing': roles.remove('session-' + agent)\n"
            "            if change == 'extra': roles.append('session-' + agent)\n"
            "            for role in roles:\n"
            "                print(f'Local test agent {role} completed with 42 bytes')\n"
            "            continue\n"
            "        roles = ('author', 'session-remy', 'session-quinn')\n"
            "        if mode == 'duplicate' or (mode == 'misplaced' and i == 0):\n"
            "            print('Local test agent author completed with 42 bytes')\n"
            "        if mode == 'duplicate-recovery' and '_after_owned_sender_worker_loss_' in case:\n"
            "            print('Local test agent session-quinn completed with 42 bytes')\n"
            "        for role in roles:\n"
            "            if case.endswith('_managed_withdrawn_over_tls'):\n"
            "                if role == 'session-remy' and mode != 'withdrawn-review': continue\n"
            "                if role == 'session-quinn' and mode != 'withdrawn-lead': continue\n"
            "            if case.endswith(('_managed_decline_over_tls', '_managed_expired_over_tls')):\n"
            "                if role == 'session-remy' and mode != 'unexpected-review': continue\n"
            "                if role == 'session-quinn' and mode == 'missing-lead': continue\n"
            "            if mode == 'misplaced' and i == 1 and role == 'author': continue\n"
            "            print(f'Local test agent {role} completed with 42 bytes')\n"
            "    print(f'test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s')\n"
            "    if review and mode != 'missing-panel':\n"
            "        print('Signed registry review panel confirmed')\n"
            "        if mode == 'duplicate-panel':\n"
            "            print('Signed registry review panel confirmed')\n"
            "    raise SystemExit(0)\n"
            "if mode == 'build-failure':\n"
            "    print('ERROR: private diagnostic')\n"
            "    raise SystemExit(1)\n"
            "if mode == 'zero':\n"
            "    print('test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s')\n"
            "    raise SystemExit(0)\n"
            "if mode == 'ignored':\n"
            "    print('Local test agent author completed with 42 bytes')\n"
            "    print('Local test agent session-remy completed with 42 bytes')\n"
            "    print('Local test agent session-quinn completed with 42 bytes')\n"
            "    print(f'test result: ok. {max(count - 1, 0)} passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s')\n"
            "    raise SystemExit(0)\n"
            "if mode == 'no-completions':\n"
            "    print(f'test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s')\n"
            "    raise SystemExit(0)\n"
            "if mode == 'prompt-leak':\n"
            "    print('untrusted synthetic prompt')\n"
            "    print('test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s')\n"
            "    raise SystemExit(0)\n"
            "print('test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s')\n"
            "raise SystemExit(101)\n",
        )
        self.env["FAKE_CALL_LOG"] = str(self.calls)

    def agent(self, *, executable: bool = True) -> Path:
        path = self.root / "agents" / "team-local-model"
        write_executable(path, "#!/bin/sh\necho ok\n")
        if not executable:
            path.chmod(stat.S_IRUSR | stat.S_IWUSR)
        return path

    def run_task(self, *args: str, extra_env: dict[str, str] | None = None):
        env = {**self.env, **(extra_env or {})}
        return subprocess.run(
            ["bash", str(self.task_root / ".config/mise/tasks/teams/live-handoff"), *args],
            env=env,
            capture_output=True,
            text=True,
            cwd=self.task_root,
        )

    def bazel_call(self) -> dict:
        calls = [json.loads(line) for line in self.calls.read_text(encoding="utf-8").splitlines()]
        bazel = [call for call in calls if call["tool"] == "bazel"]
        self.assertEqual(len(bazel), 1, calls)
        return bazel[0]

    def review_env_args(self, argv: list[str]) -> dict[str, str]:
        found: dict[str, str] = {}
        for arg in argv:
            for key in (
                "TROGONAI_TEAM_REVIEW_SOCKET",
                "TROGONAI_TEAM_REVIEW_CONSOLE",
                "TROGONAI_TEAM_REVIEW_NODE",
            ):
                prefix = f"--test_env={key}="
                if arg.startswith(prefix):
                    found[key] = arg.removeprefix(prefix)
        return found

    def install_review_panel_tools(self) -> Path:
        console = self.task_root / "tsworkspace" / "apps" / "console"
        vitest = console / "node_modules" / ".bin" / "vitest"
        write_executable(vitest, "#!/bin/sh\necho vitest\n")
        write_executable(self.bin / "node", "#!/bin/sh\necho node\n")
        return console

    def test_refuses_fixture_fallback_without_agent(self):
        result = self.run_task()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("fixture fallback is refused", result.stderr)
        self.assertFalse(self.calls.exists())

    def test_refuses_relative_agent_path(self):
        result = self.run_task(extra_env={"TROGONAI_TEAM_TEST_AGENT": "relative/agent"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("absolute executable path", result.stderr)

    def test_refuses_missing_agent(self):
        missing = self.root / "missing-agent"
        result = self.run_task(extra_env={"TROGONAI_TEAM_TEST_AGENT": str(missing)})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not exist", result.stderr)

    def test_refuses_non_executable_agent(self):
        path = self.agent(executable=False)
        result = self.run_task(extra_env={"TROGONAI_TEAM_TEST_AGENT": str(path)})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must be executable", result.stderr)

    def test_uses_verified_agent_and_expected_bazel_invocation(self):
        path = self.agent()
        result = self.run_task(extra_env={"TROGONAI_TEAM_TEST_AGENT": str(path)})
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.bazel_call()
        self.assertEqual(Path(call["cwd"]), self.task_root)
        self.assertEqual(call["agent"], str(path))
        self.assertEqual(call["docker_host"], "unix:///var/run/docker.sock")
        argv = call["argv"]
        self.assertEqual(argv[0], "test")
        self.assertIn("--config=ci", argv)
        self.assertIn("--lockfile_mode=error", argv)
        self.assertIn("--strategy=TestRunner=local", argv)
        self.assertIn("--nocache_test_results", argv)
        self.assertIn("--jobs=2", argv)
        self.assertIn("--test_env=DOCKER_HOST", argv)
        self.assertIn("--test_env=TROGONAI_TEAM_TEST_AGENT", argv)
        self.assertIn("--test_env=RUST_MIN_STACK=67108864", argv)
        self.assertEqual(self.review_env_args(argv), {})
        self.assertIn("--test_arg=--test-threads=1", argv)
        self.assertIn("--test_arg=--nocapture", argv)
        self.assertIn("--test_output=all", argv)
        self.assertIn("--test_timeout=1200", argv)
        for name in FILTERS:
            self.assertIn(f"--test_arg={name}", argv)
        self.assertNotIn(f"--test_arg={HOST_REPLACEMENT_FILTER}", argv)
        self.assertEqual(argv[-1], TARGET)
        self.assertIn("Passed all 3 handoffs with 9 local adapter completions", result.stdout)
        docker_calls = [
            json.loads(line)
            for line in self.calls.read_text(encoding="utf-8").splitlines()
            if '"tool": "docker"' in line
        ]
        self.assertEqual(len(docker_calls), 1)

    def test_host_replacement_opt_in_adds_managed_worker_loss_case(self):
        path = self.agent()
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(path),
                "usage_host_replacement": "true",
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.bazel_call()
        argv = call["argv"]
        for name in FILTERS:
            self.assertIn(f"--test_arg={name}", argv)
        self.assertIn(f"--test_arg={HOST_REPLACEMENT_FILTER}", argv)
        self.assertIn("Passed all 4 handoffs with 12 local adapter completions", result.stdout)
        self.assertIn("sender-worker loss across host replacement", result.stdout)

    def test_host_replacement_still_fails_without_real_model_completions(self):
        path = self.agent()
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(path),
                "usage_host_replacement": "true",
                "FAKE_BAZEL_MODE": "no-completions",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing real-model completions", result.stderr)
        self.assertNotIn("untrusted synthetic prompt", result.stdout + result.stderr)

    def test_decline_requires_sender_receipt_and_no_reviewer_turn(self):
        env = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_decline": "true"}
        result = self.run_task(extra_env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"--test_arg={DECLINE_FILTER}", self.bazel_call()["argv"])
        self.assertIn("Passed all 4 handoffs with 11 local adapter completions", result.stdout)
        for mode in ("unexpected-review", "missing-lead"):
            with self.subTest(mode=mode):
                result = self.run_task(extra_env={**env, "FAKE_BAZEL_MODE": mode})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(DECLINE_FILTER, result.stderr)

    def test_unanswered_review_requires_sender_receipt_and_no_reviewer_turn(self):
        env = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_expiry": "true"}
        result = self.run_task(extra_env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.bazel_call()["argv"]
        self.assertIn(f"--test_arg={EXPIRY_FILTER}", argv)
        self.assertNotIn(f"--test_arg={DECLINE_FILTER}", argv)
        self.assertIn("Passed all 4 handoffs with 11 local adapter completions", result.stdout)
        for mode in ("unexpected-review", "missing-lead"):
            with self.subTest(mode=mode):
                result = self.run_task(extra_env={**env, "FAKE_BAZEL_MODE": mode})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(EXPIRY_FILTER, result.stderr)

    def test_decline_and_host_replacement_can_run_together(self):
        result = self.run_task(extra_env={
            "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
            "usage_decline": "true",
            "usage_host_replacement": "true",
        })
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Passed all 5 handoffs with 14 local adapter completions", result.stdout)

    def test_registry_selects_only_the_signed_exchange(self):
        env = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_registry": "true"}
        result = self.run_task(extra_env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.bazel_call()["argv"]
        self.assertEqual(argv[-1], TARGET)
        cases = [arg for arg in argv if arg.startswith("--test_arg=") and not arg.startswith("--test_arg=--")]
        self.assertEqual(cases, [f"--test_arg={REGISTRY_FILTER}"])
        self.assertEqual(self.review_env_args(argv), {})
        self.assertIn("Passed the signed registry handoff with 3 local adapter completions", result.stdout)
        missing = self.run_task(extra_env={**env, "FAKE_BAZEL_MODE": "no-completions"})
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("missing real-model completions", missing.stderr)

    def test_registry_refuses_other_scenarios_before_launch(self):
        for flag in ("all", "decline", "expiry", "host_replacement", "hybrid", "connectors"):
            with self.subTest(flag=flag):
                result = self.run_task(extra_env={"usage_apple": "true", "usage_registry": "true", f"usage_{flag}": "true"})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("cannot be combined", result.stderr)
                self.assertFalse(self.calls.exists())

    def test_review_panel_requires_registry(self):
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                "usage_review_panel": "true",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--review-panel requires --registry", result.stderr)
        self.assertFalse(self.calls.exists())

    def test_review_panel_wires_private_socket_and_requires_confirmation(self):
        console = self.install_review_panel_tools()
        env = {
            "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
            "usage_registry": "true",
            "usage_review_panel": "true",
        }
        result = self.run_task(extra_env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.bazel_call()["argv"]
        review = self.review_env_args(argv)
        self.assertEqual(set(review), {
            "TROGONAI_TEAM_REVIEW_SOCKET",
            "TROGONAI_TEAM_REVIEW_CONSOLE",
            "TROGONAI_TEAM_REVIEW_NODE",
        })
        socket = Path(review["TROGONAI_TEAM_REVIEW_SOCKET"])
        self.assertEqual(socket.name, "panel.sock")
        self.assertTrue(str(socket.parent).startswith("/tmp/trogon-review."))
        self.assertFalse(socket.parent.exists())
        self.assertEqual(Path(review["TROGONAI_TEAM_REVIEW_CONSOLE"]), console.resolve())
        self.assertEqual(Path(review["TROGONAI_TEAM_REVIEW_NODE"]), (self.bin / "node").resolve())
        self.assertIn("confirmed the decision after a lost response", result.stdout)
        self.assertIn("Passed the signed registry handoff with 3 local adapter completions", result.stdout)
        self.assertNotIn("Signed registry review panel confirmed", result.stdout)
        self.assertNotIn("/tmp/trogon-review.", result.stdout + result.stderr)
        for mode, needle in (
            ("missing-panel", "missing signed registry review panel confirmation"),
            ("duplicate-panel", "missing signed registry review panel confirmation"),
        ):
            with self.subTest(mode=mode):
                self.calls.unlink(missing_ok=True)
                failed = self.run_task(extra_env={**env, "FAKE_BAZEL_MODE": mode})
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn(needle, failed.stderr)

    def test_review_panel_ignores_ambient_env_without_flag(self):
        ambient_socket = self.root / "ambient" / "panel.sock"
        ambient_socket.parent.mkdir()
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                "usage_registry": "true",
                "TROGONAI_TEAM_REVIEW_SOCKET": str(ambient_socket),
                "TROGONAI_TEAM_REVIEW_CONSOLE": str(self.root / "ambient-console"),
                "TROGONAI_TEAM_REVIEW_NODE": str(self.root / "ambient-node"),
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.review_env_args(self.bazel_call()["argv"]), {})

    def test_review_panel_refuses_missing_vitest(self):
        write_executable(self.bin / "node", "#!/bin/sh\necho node\n")
        (self.task_root / "tsworkspace" / "apps" / "console").mkdir(parents=True)
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                "usage_registry": "true",
                "usage_review_panel": "true",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("vitest is required under tsworkspace/apps/console", result.stderr)
        calls = [json.loads(line) for line in self.calls.read_text(encoding="utf-8").splitlines()]
        self.assertEqual([call["tool"] for call in calls], ["docker"])

    def test_review_panel_refuses_missing_node(self):
        console = self.task_root / "tsworkspace" / "apps" / "console"
        write_executable(console / "node_modules" / ".bin" / "vitest", "#!/bin/sh\necho vitest\n")
        # Node and the shell can share /usr/bin. Give the fixture only the tools it needs.
        (self.bin / "bash").symlink_to("/bin/bash")
        (self.bin / "python3").symlink_to(sys.executable)
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                "usage_registry": "true",
                "usage_review_panel": "true",
                "PATH": str(self.bin),
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("node is required for --review-panel", result.stderr)
        calls = [json.loads(line) for line in self.calls.read_text(encoding="utf-8").splitlines()]
        self.assertEqual([call["tool"] for call in calls], ["docker"])

    def test_all_checks_both_session_ownership_paths_once(self):
        for redundant in ("false", "true"):
            with self.subTest(redundant=redundant):
                self.calls.unlink(missing_ok=True)
                result = self.run_task(extra_env={
                    "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                    "usage_all": "true",
                    "usage_decline": redundant,
                    "usage_expiry": redundant,
                    "usage_host_replacement": redundant,
                })
                self.assertEqual(result.returncode, 0, result.stderr)
                filters = [
                    arg.removeprefix("--test_arg=")
                    for arg in self.bazel_call()["argv"]
                    if arg.startswith("--test_arg=ready_pair")
                ]
                self.assertCountEqual(
                    filters,
                    [
                        *FILTERS, *OWNED_FILTERS, REGISTRY_FILTER, HOST_REPLACEMENT_FILTER,
                        DECLINE_FILTER, EXPIRY_FILTER, WITHDRAWN_FILTER,
                    ],
                )
                self.assertIn("Passed all 11 handoffs with 29 local adapter completions", result.stdout)

    def test_owned_recovery_refuses_a_second_sender_completion(self):
        result = self.run_task(extra_env={
            "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
            "usage_all": "true",
            "FAKE_BAZEL_MODE": "duplicate-recovery",
        })
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(OWNED_RECOVERY_FILTER, result.stderr)

    def test_withdrawal_refuses_both_managed_turns(self):
        for mode in ("withdrawn-lead", "withdrawn-review"):
            with self.subTest(mode=mode):
                result = self.run_task(extra_env={
                    "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                    "usage_all": "true",
                    "FAKE_BAZEL_MODE": mode,
                })
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(WITHDRAWN_FILTER, result.stderr)

    def test_honors_provided_docker_host(self):
        path = self.agent()
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(path),
                "DOCKER_HOST": "unix:///custom/docker.sock",
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.bazel_call()
        self.assertEqual(call["docker_host"], "unix:///custom/docker.sock")
        docker_calls = [
            json.loads(line)
            for line in self.calls.read_text(encoding="utf-8").splitlines()
            if '"tool": "docker"' in line
        ]
        self.assertEqual(docker_calls, [])

    def test_apple_compiles_into_private_temp_and_cleans_up(self):
        result = self.run_task(extra_env={"usage_apple": "true"})
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.bazel_call()
        agent = Path(call["agent"])
        self.assertTrue(str(agent).startswith(str(self.root / "tmp")))
        self.assertEqual(agent.name, "team-local-model")
        self.assertFalse(agent.exists())
        self.assertFalse(agent.parent.exists())
        xcrun_calls = [
            json.loads(line)
            for line in self.calls.read_text(encoding="utf-8").splitlines()
            if '"tool": "xcrun"' in line
        ]
        self.assertEqual(len(xcrun_calls), 1)
        self.assertEqual(
            xcrun_calls[0]["argv"][:3],
            ["swiftc", "-warnings-as-errors", str(SWIFT_REL)],
        )

    def test_apple_overrides_environment_agent(self):
        env_agent = self.agent()
        result = self.run_task(
            extra_env={
                "usage_apple": "true",
                "TROGONAI_TEAM_TEST_AGENT": str(env_agent),
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.bazel_call()
        self.assertNotEqual(call["agent"], str(env_agent))
        self.assertTrue(call["agent"].endswith("/team-local-model"))

    def test_fails_when_no_tests_pass(self):
        path = self.agent()
        result = self.run_task(
            extra_env={"TROGONAI_TEAM_TEST_AGENT": str(path), "FAKE_BAZEL_MODE": "zero"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("zero passing tests", result.stderr)

    def test_fails_when_tests_are_ignored(self):
        path = self.agent()
        result = self.run_task(
            extra_env={"TROGONAI_TEAM_TEST_AGENT": str(path), "FAKE_BAZEL_MODE": "ignored"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ignored tests", result.stderr)

    def test_fails_without_real_model_completions(self):
        path = self.agent()
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(path),
                "FAKE_BAZEL_MODE": "no-completions",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing real-model completions", result.stderr)

    def test_failure_messages_avoid_prompt_material(self):
        path = self.agent()
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(path),
                "FAKE_BAZEL_MODE": "prompt-leak",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("untrusted synthetic prompt", result.stdout + result.stderr)
        self.assertIn("zero passing tests", result.stderr)

    def test_rejects_missing_cases_and_duplicate_or_misplaced_calls(self):
        for mode in ("duplicate", "wrong-case", "misplaced"):
            with self.subTest(mode=mode):
                result = self.run_task(extra_env={
                    "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                    "FAKE_BAZEL_MODE": mode,
                })
                self.assertNotEqual(result.returncode, 0)

    def test_distinguishes_missing_summary_from_failed_handoffs(self):
        result = self.run_task(
            extra_env={"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "FAKE_BAZEL_MODE": "build-failure"}
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("Check the build and test runner", result.stderr)
        self.assertNotIn("private diagnostic", result.stdout + result.stderr)
        self.assertNotIn("zero passing tests", result.stderr)

    def test_propagates_bazel_failure(self):
        path = self.agent()
        result = self.run_task(
            extra_env={"TROGONAI_TEAM_TEST_AGENT": str(path), "FAKE_BAZEL_MODE": "fail"}
        )
        self.assertEqual(result.returncode, 101)

    def test_hybrid_uses_rpc_target_and_ten_completions(self):
        result = self.run_task(
            extra_env={"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_hybrid": "true"}
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.bazel_call()["argv"]
        self.assertEqual(argv[-1], TEAM_RPC_TARGET)
        for name in HYBRID_FILTERS:
            self.assertIn(f"--test_arg={name}", argv)
        for name in FILTERS:
            self.assertNotIn(f"--test_arg={name}", argv)
        self.assertIn("Passed all 2 handoffs with 10 local adapter completions", result.stdout)
        self.assertIn("three-agent hybrid review", result.stdout)

    def test_hybrid_refuses_missing_extra_or_misallocated_sage_or_remy(self):
        env = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_hybrid": "true"}
        for mode in HYBRID_ROLE_MODES:
            with self.subTest(mode=mode):
                self.calls.unlink(missing_ok=True)
                result = self.run_task(extra_env={**env, "FAKE_BAZEL_MODE": mode})
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue(any(name in result.stderr for name in HYBRID_FILTERS), result.stderr)
                self.assertNotIn("untrusted synthetic prompt", result.stdout + result.stderr)

    def test_hybrid_refuses_incompatible_flags(self):
        base = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_hybrid": "true"}
        for flag in ("usage_all", "usage_decline", "usage_expiry", "usage_host_replacement", "usage_connectors"):
            with self.subTest(flag=flag):
                self.calls.unlink(missing_ok=True)
                result = self.run_task(extra_env={**base, flag: "true"})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("cannot be combined", result.stderr)
                self.assertFalse(self.calls.exists())

    def test_hybrid_failure_messages_avoid_prompt_material(self):
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                "usage_hybrid": "true",
                "FAKE_BAZEL_MODE": "prompt-leak",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("untrusted synthetic prompt", result.stdout + result.stderr)
        self.assertIn("zero passing tests", result.stderr)

    def test_connectors_uses_rpc_target_and_seven_completions(self):
        result = self.run_task(
            extra_env={"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_connectors": "true"}
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.bazel_call()["argv"]
        self.assertEqual(argv[-1], TEAM_RPC_TARGET)
        for name in CONNECTORS_FILTERS:
            self.assertIn(f"--test_arg={name}", argv)
        for name in [*FILTERS, *HYBRID_FILTERS]:
            self.assertNotIn(f"--test_arg={name}", argv)
        self.assertIn("Passed all 5 handoffs with 7 local adapter completions", result.stdout)
        self.assertIn("packaged worker ACP connectors", result.stdout)

    def test_connectors_refuses_missing_extra_or_misallocated_roles(self):
        env = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_connectors": "true"}
        for mode in CONNECTORS_ROLE_MODES:
            with self.subTest(mode=mode):
                self.calls.unlink(missing_ok=True)
                result = self.run_task(extra_env={**env, "FAKE_BAZEL_MODE": mode})
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue(
                    any(name in result.stderr for name in CONNECTORS_FILTERS),
                    result.stderr,
                )
                self.assertNotIn("untrusted synthetic prompt", result.stdout + result.stderr)

    def test_connectors_refuses_incompatible_flags(self):
        base = {"TROGONAI_TEAM_TEST_AGENT": str(self.agent()), "usage_connectors": "true"}
        for flag in ("usage_all", "usage_decline", "usage_expiry", "usage_host_replacement", "usage_hybrid"):
            with self.subTest(flag=flag):
                self.calls.unlink(missing_ok=True)
                result = self.run_task(extra_env={**base, flag: "true"})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("cannot be combined", result.stderr)
                self.assertFalse(self.calls.exists())

    def test_connectors_failure_messages_avoid_prompt_material(self):
        result = self.run_task(
            extra_env={
                "TROGONAI_TEAM_TEST_AGENT": str(self.agent()),
                "usage_connectors": "true",
                "FAKE_BAZEL_MODE": "prompt-leak",
            }
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("untrusted synthetic prompt", result.stdout + result.stderr)
        self.assertIn("zero passing tests", result.stderr)


if __name__ == "__main__":
    unittest.main()
