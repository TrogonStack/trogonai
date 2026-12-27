"""Publish only complete immutable blobs and refuse superseded local observations."""

import json
import os
import subprocess
import sys
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import diagnostics
import evidence as ev
import test_evidence as fixtures


class Storage(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.store = self.root / "evidence"
        self.store.mkdir(mode=0o700)
        self.name = "journal-lean"
        self.output = fixtures.lean().encode()

    def collect(self):
        with patch.object(ev, "execute", return_value=self.output):
            return ev.collect(self.store, self.name, 1)

    def test_interrupted_write_hides_digest_and_retry_can_finish(self):
        key = ev.digest(self.output)

        def interrupt(_fd):
            self.assertFalse((self.store / key).exists())
            raise OSError("interrupted write")

        with (
            patch.object(os, "fsync", side_effect=interrupt),
            self.assertRaisesRegex(OSError, "interrupted"),
        ):
            ev.put(self.store, self.output)
        self.assertFalse((self.store / key).exists())
        self.assertEqual(ev.put(self.store, self.output), key)
        self.assertEqual(ev.get(self.store, key), self.output)

    def test_duplicate_puts_share_one_private_object_and_never_replace_a_conflict(self):
        with ThreadPoolExecutor(max_workers=6) as pool:
            keys = list(pool.map(lambda _: ev.put(self.store, self.output), range(12)))
        self.assertEqual(set(keys), {ev.digest(self.output)})
        path = self.store / keys[0]
        self.assertEqual(path.stat().st_mode & 0o077, 0)
        self.assertEqual(path.read_bytes(), self.output)
        path.write_bytes(b"different bytes")
        with self.assertRaisesRegex(ValueError, "corrupt"):
            ev.put(self.store, self.output)
        self.assertEqual(path.read_bytes(), b"different bytes")
        with patch.object(ev, "MAX_OUTPUT", 2), self.assertRaises(ValueError):
            ev.put(self.store, b"too long")
        self.assertFalse((self.store / ev.digest(b"too long")).exists())

    def test_retained_inputs_outputs_and_artifacts_must_be_complete_regular_files(self):
        name = ev.owner.STORE
        output = fixtures.transcript(name).encode()
        with patch.object(ev, "capture", return_value=(output, fixtures.exported())):
            key = ev.collect(self.store, name, 1)
        packet = ev.inspect(self.store, key)
        self.assertEqual(packet["schema"], 2)
        for path in (
            self.store / "inputs" / packet["inputs"][ev.RUNNER],
            self.store / packet["output"],
            self.store / packet["artifacts"]["jetstream.json"],
        ):
            with self.subTest(path=path):
                saved = self.root / "saved"
                path.rename(saved)
                with self.assertRaises(ValueError):
                    ev.inspect(self.store, key)
                path.symlink_to(saved)
                with self.assertRaises(ValueError):
                    ev.inspect(self.store, key)
                path.unlink()
                os.mkfifo(path)
                with self.assertRaises(ValueError):
                    ev.inspect(self.store, key)
                path.unlink()
                path.write_bytes(b"changed")
                with self.assertRaises(ValueError):
                    ev.inspect(self.store, key)
                saved.replace(path)
        self.assertFalse(ev.inspect(self.store, key)["changed"])

    def test_store_creation_is_private_and_rejects_linked_directories(self):
        self.store = self.root / "new"
        key = self.collect()
        self.assertEqual(self.store.stat().st_mode & 0o077, 0)
        saved = self.root / "other"
        (self.store / "inputs").rename(saved)
        (self.store / "inputs").symlink_to(saved, target_is_directory=True)
        with self.assertRaises(ValueError):
            ev.inspect(self.store, key)
        with self.assertRaises(ValueError):
            self.collect()
        alias = self.root / "alias"
        alias.symlink_to(self.store, target_is_directory=True)
        with self.assertRaises(ValueError):
            ev.put(alias, self.output)
        with self.assertRaises(ValueError):
            ev.get(alias, key)

    def test_incomplete_index_or_reversed_clock_prevents_a_new_receipt(self):
        first = self.collect()
        with (
            patch.object(diagnostics, "MAX_OBJECTS", 1),
            patch.object(ev, "capture") as launch,
        ):
            with self.assertRaisesRegex(ValueError, "incomplete evidence index"):
                ev.collect(self.store, self.name, 1)
            launch.assert_not_called()
        future = (self.store / first).stat().st_mtime_ns + 3_600_000_000_000
        os.utime(self.store / first, ns=(future, future))
        with self.assertRaisesRegex(ValueError, "cannot order receipt"):
            self.collect()
        self.assertEqual(diagnostics.newest(self.store)[0][self.name][1], first)

    def test_oversized_receipt_is_never_published(self):
        with (
            patch.object(diagnostics, "MAX_PACKET", 8),
            self.assertRaisesRegex(ValueError, "index limit"),
        ):
            self.collect()
        self.assertEqual(diagnostics.newest(self.store), ({}, False))

    def test_damaged_output_before_publication_leaves_an_incomplete_index(self):
        put = ev.put

        def tamper(store, data, **kwargs):
            key = put(store, data, **kwargs)
            if data == self.output:
                (store / key).write_bytes(b"damaged")
            return key

        with (
            patch.object(ev, "put", side_effect=tamper),
            self.assertRaisesRegex(ValueError, "incomplete evidence index"),
        ):
            self.collect()
        self.assertEqual(diagnostics.newest(self.store), ({}, True))
        self.assertEqual({p.name for p in self.store.iterdir()}, {"inputs", ev.digest(self.output)})

    def test_late_input_change_blocks_publication_after_blob_writes(self):
        old = ev.fingerprint(ev.programs()[self.name])
        drift = dict(old, **{ev.LEAN: "0" * 64})

        def fingerprint(_program):
            return drift if (self.store / ev.digest(self.output)).exists() else old

        with (
            patch.object(ev, "fingerprint", side_effect=fingerprint),
            self.assertRaisesRegex(ValueError, "inputs changed"),
        ):
            self.collect()
        self.assertEqual(diagnostics.newest(self.store), ({}, False))

    def test_late_process_cannot_displace_a_newer_published_observation(self):
        code = """
import sys
from pathlib import Path
import evidence as ev
from test_evidence import lean

def delayed(_program, _timeout):
    print("capturing", flush=True)
    sys.stdin.readline()
    return (lean() + "\\n").encode()

ev.execute = delayed
try:
    ev.collect(Path(sys.argv[1]), "journal-lean", 1)
except ValueError as error:
    print(str(error))
else:
    sys.exit("late publication")
"""
        with subprocess.Popen(
            [sys.executable, "-B", "-c", code, self.store],
            cwd=Path(ev.__file__).parent,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ) as child:
            try:
                self.assertEqual(child.stdout.readline(), "capturing\n")
                winner = self.collect()
                text, error = child.communicate("\n", timeout=10)
                self.assertEqual(child.returncode, 0, error)
                self.assertIn("newer receipt", text)
            finally:
                if child.poll() is None:
                    child.kill()
        with patch.object(
            subprocess, "Popen", side_effect=AssertionError("producer launched")
        ):
            latest, truncated = diagnostics.newest(self.store)
            self.assertFalse(truncated)
            self.assertEqual(latest[self.name][1], winner)
            row = next(
                row
                for row in diagnostics.report(self.store)["producers"]
                if row["producer"] == self.name
            )
            self.assertEqual((row["receipt"], row["status"]), (winner, "current"))
            self.assertTrue(ev.inspect(self.store, winner)["advisory"])

    def test_receipt_shape_and_encoding_are_consistent_across_readers(self):
        packet = json.loads(ev.get(self.store, self.collect()))
        for changes, field in (
            ({"duration_ns": True}, "duration_ns"),
            ({"duration_ns": -1}, "duration_ns"),
            ({"duration_ns": 2**63}, "duration_ns"),
            ({"qualification": None}, "qualification"),
            ({"qualification": "unsafe"}, "qualification"),
            ({"producer": []}, "producer"),
            ({"schema": True}, "schema"),
            ({"schema": 3}, "schema"),
            ({"advisory": False}, "fields"),
            ({"changed": []}, "fields"),
        ):
            with self.subTest(field=field, change=changes):
                key = ev.put(self.store, ev.encode({**packet, **changes}))
                with self.assertRaisesRegex(ValueError, field):
                    ev.inspect(self.store, key)
        for field in packet:
            reduced = {k: v for k, v in packet.items() if k != field}
            with self.subTest(missing=field), self.assertRaisesRegex(ValueError, "fields"):
                ev.inspect(self.store, ev.put(self.store, ev.encode(reduced)))
        for raw in (ev.encode(packet) + b" ", b'{"schema":2,' + ev.encode(packet)[1:]):
            with self.assertRaises(ValueError):
                ev.inspect(self.store, ev.put(self.store, raw))
        self.assertEqual(ev.inspect(self.store, ev.put(self.store, ev.encode(packet)))["changed"], [])

    def test_legacy_receipt_remains_inspectable_and_advisory(self):
        packet = json.loads(ev.get(self.store, self.collect()))
        packet["schema"] = 1
        with self.assertRaisesRegex(ValueError, "retained direct inputs"):
            ev.inspect(self.store, ev.put(self.store, ev.encode(packet)))
        packet["inputs"][ev.RUNNER] = ev.digest(b"legacy runner")
        key = ev.put(self.store, ev.encode(packet))
        self.assertTrue(ev.inspect(self.store, key)["advisory"])
