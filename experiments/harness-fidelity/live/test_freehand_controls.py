"""FreeHand controls supply inputs before the original tool runs."""

import platform
import tempfile
import time
import unittest
import uuid
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from freehand_controls import _install, controlled_command

COMMAND = ["/usr/bin/python3", "-B", "-m", "freehand", "-p", "task"]
SID = f"{0xABCDE:05x}-{0x123ABC:06x}"
FILE = "t001_c1.txt"


def create(*, interactive=False):
    return (
        time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6],
        time.strftime("metadata"),
        interactive,
    )


def environment():
    return (
        platform.system(),
        platform.release(),
        platform.machine(),
        time.strftime("%Y-%m-%d"),
    )


def now():
    return 123


class ControlsTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)

        class Agent:
            def __init__(self):
                self.h = root
                self.meta = {"t0": now(), "session_id": uuid.uuid4().hex}
                self.turn = 1
                self.journal = []

            def out_path(self, k):
                return self.h / "log" / f"t{self.turn:03d}_c{k}.txt"

            def tool_bash(self, args, k):
                start = now()
                result = args["run"](self.out_path(k))
                self.journal.append((now() - start, self.timestamp()))
                return result

            def status_line(self):
                return now() - self.meta["t0"]

            def timestamp(self):
                return now()

        self.session = SimpleNamespace(
            create=create,
            environment=environment,
            auth=SimpleNamespace(home=lambda: root),
        )
        _install(self.session, Agent, SID)
        self.agent = Agent()

    def test_request_inputs_do_not_change_live_clocks_or_storage_ids(self):
        self.assertEqual(
            self.session.environment(), ("Linux", "6.12.0", "aarch64", "2026-12-13")
        )
        self.agent.meta["t0"] = 1
        self.assertEqual(self.agent.status_line(), 0)
        self.assertEqual(self.agent.timestamp(), 123)
        self.assertEqual(
            self.agent.meta["session_id"], type(self.agent)().meta["session_id"]
        )
        self.assertNotEqual(self.agent.meta["session_id"], SID)
        self.assertEqual(len(self.agent.meta["session_id"]), 32)

    def test_clock_belongs_to_each_call_and_does_not_touch_the_result(self):
        sentinel = object()
        ticks = [900_000_000, 1_850_000_000, 1_920_000_000, 3_000_000_000]
        with patch("time.monotonic_ns", side_effect=ticks):
            for k in (1, 2):
                result = self.agent.tool_bash({"run": lambda _: sentinel}, k)
                self.assertIs(result, sentinel)
        self.assertEqual(self.agent.journal, [(0.0, 123), (1.0, 123)])
        self.assertIs(type(self.agent.journal[0][0]), float)

    def test_session_metadata_and_uuid_sources_are_isolated(self):
        self.assertEqual(self.session.create(), (SID, "metadata", False))
        self.assertEqual(
            self.session.sessions_dir(), self.agent.h / ".trogonai-agent/sessions"
        )
        self.assertIs(create.__globals__["time"], time)
        self.assertIs(create.__globals__["uuid"], uuid)

    def test_output_basename_still_comes_from_the_original_allocator(self):
        directory = self.agent.h / ".bash-output"
        self.assertEqual(self.agent.out_path(1), directory / FILE)
        self.assertTrue(directory.is_dir())
        self.assertEqual(self.agent.out_path(2), directory / "t001_c2.txt")
        self.agent.turn += 1
        self.assertEqual(self.agent.out_path(1), directory / "t002_c1.txt")

    def test_arguments_round_trip_for_new_and_resumed_cli(self):
        for flags in ([], ["-c"]):
            args = [*COMMAND[:-2], *flags, *COMMAND[-2:]]
            cmd = controlled_command(args, session_id=SID, recovery_name=FILE)
            self.assertEqual(cmd[-len(args[4:]) :], args[4:])
            self.assertEqual(cmd[:2], args[:2])
            compile(cmd[cmd.index("-c") + 1], "<bootstrap>", "exec")

    def test_unsupported_requests_are_refused(self):
        for sid, filename in (
            ("../other", FILE),
            (SID.upper(), FILE),
            (SID, "../file"),
            (SID, "other.txt"),
        ):
            with self.assertRaises(ValueError):
                controlled_command(COMMAND, session_id=sid, recovery_name=filename)
        with self.assertRaises(ValueError):
            controlled_command(["node"], session_id=SID, recovery_name=FILE)
