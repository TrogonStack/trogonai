"""Require replay scripts or specialized driver preconditions for remaining cases."""

from __future__ import annotations

import json
import unittest
import zlib
from pathlib import Path

CASES_ROOT = Path(__file__).resolve().parents[1]
INVENTORY = CASES_ROOT / "inventory.json"
FIXTURES = CASES_ROOT / "fixtures"

REMAINING_CASES = (
    "fh.bash.schema",
    "fh.bash.parallel-serial",
    "fh.history.notes",
    "fh.history.fallback-compaction",
    "fh.history.overflow-retry",
    "fh.loop.max-turns",
    "fh.loop.empty-and-cutoff",
    "fh.recovery.transcript-restore",
    "fh.history.transcript-write",
    "fh.request.defaults",
    "fh.loop.tool-pair-repair",
    "fh.history.image-rejection",
    "fh.host.api-key-routing",
    "pi.tools.default-order",
    "pi.edit.atomic-and-fuzzy",
    "pi.bash.render",
    "pi.read.errors-images-empty",
    "pi.tools.parallel",
    "pi.history.compaction-before-call",
    "pi.recovery.overflow-once",
    "pi.history.summary-shape",
    "pi.request.thinking-medium",
    "pi.session.print-continue",
    "pi.request.tokens-and-cache",
    "pi.tools.optional",
)

FILLED_REMAINING = (
    "fh.bash.schema",
    "fh.history.transcript-write",
    "fh.request.defaults",
    "fh.host.api-key-routing",
    "pi.tools.default-order",
    "pi.edit.atomic-and-fuzzy",
    "pi.bash.render",
    "pi.read.errors-images-empty",
    "pi.request.thinking-medium",
    "pi.session.print-continue",
    "pi.tools.optional",
)

SPECIALIZED_REMAINING = tuple(
    case_id for case_id in REMAINING_CASES if case_id not in FILLED_REMAINING
)

APPLY_FIELDS = ("trust", "model", "time", "host_limits", "cwd", "home")
DRIVER_KINDS = ("synthetic_replay", "specialized")
PNG_MAGIC = bytes.fromhex("89504e470d0a1a0a")


def load_json(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"))


class CaseDriverTests(unittest.TestCase):
    def test_remaining_cases_have_a_script_or_specialized_driver(self) -> None:
        inventory = load_json(INVENTORY)
        case_ids = {case["id"] for case in inventory["cases"]}
        self.assertEqual(len(REMAINING_CASES), 25)
        self.assertEqual(len(set(REMAINING_CASES)), 25)
        missing = [case_id for case_id in REMAINING_CASES if case_id not in case_ids]
        self.assertEqual(missing, [])

        filled = []
        specialized = []
        for case_id in REMAINING_CASES:
            run = load_json(FIXTURES / case_id / "run.json")
            driver = run.get("driver")
            self.assertIsInstance(driver, dict, case_id)
            self.assertIn(driver["kind"], DRIVER_KINDS)
            self.assertEqual(driver["runtime_evidence"], "unmeasured")
            self.assertEqual(driver["missing_evidence"], "unmeasured")
            self.assertTrue(driver["preconditions"], case_id)
            self.assertTrue(driver["observations"], case_id)
            if run["reply_script"]:
                filled.append(case_id)
                self.assertTrue(driver["synthetic_client"], case_id)
                self.assertEqual(driver["kind"], "synthetic_replay")
            else:
                specialized.append(case_id)
                self.assertFalse(driver["synthetic_client"], case_id)
                self.assertEqual(driver["kind"], "specialized")
        self.assertEqual(tuple(filled), FILLED_REMAINING)
        self.assertEqual(tuple(specialized), SPECIALIZED_REMAINING)

    def test_every_case_driver_applies_restored_settings(self) -> None:
        inventory = load_json(INVENTORY)
        for case in inventory["cases"]:
            run = load_json(FIXTURES / case["id"] / "run.json")
            driver = run["driver"]
            apply = driver["apply"]
            for field in APPLY_FIELDS:
                self.assertIn(field, apply, f"{case['id']} driver missing {field}")
            self.assertEqual(apply["trust"], run["trust"])
            self.assertEqual(apply["model"], run["model"])
            self.assertEqual(apply["time"], run["time"])
            self.assertEqual(apply["host_limits"], run["host_limits"])
            self.assertEqual(apply["cwd"], run["cwd"])
            self.assertEqual(apply["home"], run["home"])
            self.assertEqual(driver["protocol"], case["preconditions"]["protocol"])
            self.assertEqual(run["expectation_kind"], "source_derived")
            self.assertEqual(run["runtime_evidence"], "unmeasured")
            self.assertTrue(driver["restore_steps"])
            joined = " ".join(driver["preconditions"] + driver["restore_steps"])
            self.assertIn("digest", joined)
            self.assertIn("trust", joined.lower())

    def test_preconditions_name_protocol_homes_and_invocation(self) -> None:
        inventory = load_json(INVENTORY)
        for case in inventory["cases"]:
            pre = case["preconditions"]
            self.assertIn("protocol", pre, case["id"])
            self.assertEqual(pre["home"], "/synthetic/home")
            self.assertTrue(pre["cwd"].startswith("/synthetic/workspace"))
            self.assertIn("invocation", pre)
            self.assertEqual(pre["freehand_home"], "/synthetic/home")
            self.assertEqual(pre["pi_agent_dir"], "/synthetic/home/.pi/agent")
            if case["style"] == "freehand":
                self.assertEqual(pre["protocol"], "openai-responses")
                self.assertEqual(pre["invocation"]["argv"][:2], ["freehand", "-p"])
            else:
                self.assertIn(
                    pre["protocol"], ("openai-responses", "anthropic-messages")
                )
                self.assertEqual(pre["invocation"]["argv"][:2], ["pi", "-p"])
        tokens = next(
            case
            for case in inventory["cases"]
            if case["id"] == "pi.request.tokens-and-cache"
        )
        self.assertEqual(tokens["preconditions"]["protocol"], "anthropic-messages")
        optional = next(
            case for case in inventory["cases"] if case["id"] == "pi.tools.optional"
        )
        self.assertEqual(
            optional["preconditions"]["invocation"]["tools"],
            ["read", "grep", "find", "ls"],
        )
        walk = next(
            case
            for case in inventory["cases"]
            if case["id"] == "fh.opening.user-and-project"
        )
        self.assertTrue(walk["preconditions"]["git_repository"])

    def test_specialized_inputs_are_deterministic_and_restorable(self) -> None:
        image = FIXTURES / "fh.history.image-rejection/tree/workspace/pixel.png"
        png = image.read_bytes()
        self.assertEqual(png[:8], PNG_MAGIC)
        self.assertEqual(png[12:16], b"IHDR")
        self.assertEqual(png[-8:-4], b"IEND")
        self.assertEqual(zlib.decompress(png[41:-16]), bytes([0, 127]))

        for case_id in (
            "fh.history.fallback-compaction",
            "fh.history.overflow-retry",
            "pi.history.compaction-before-call",
            "pi.recovery.overflow-once",
            "pi.history.summary-shape",
        ):
            conversation = FIXTURES / case_id / "tree/workspace/conversation.txt"
            lines = conversation.read_text(encoding="utf-8").splitlines()
            self.assertGreater(len(lines), 200, case_id)
            self.assertTrue(all(line.startswith("turn-") for line in lines), case_id)

        fuzzy = (
            FIXTURES / "pi.edit.atomic-and-fuzzy/tree/workspace/fuzzy.txt"
        ).read_bytes()
        self.assertIn(b"trailing ", fuzzy)
        self.assertIn("\u201cquote\u201d".encode("utf-8"), fuzzy)
        self.assertIn("\u2014".encode("utf-8"), fuzzy)
        self.assertIn("\ufb01".encode("utf-8"), fuzzy)

        previous = (
            FIXTURES / "pi.history.summary-shape/tree/workspace/previous-summary.md"
        ).read_text(encoding="utf-8")
        for heading in (
            "Goal",
            "Constraints & Preferences",
            "Progress",
            "Key Decisions",
            "Next Steps",
            "Critical Context",
        ):
            self.assertIn(heading, previous)

        fallback = load_json(FIXTURES / "fh.history.fallback-compaction/run.json")
        self.assertEqual(fallback["model"]["context_window"], 32000)
        self.assertFalse(fallback["model"]["supports_images"])

    def test_filled_remaining_scripts_match_the_example_exchange(self) -> None:
        schema = load_json(FIXTURES / "fh.bash.schema/run.json")["reply_script"]
        self.assertEqual(schema, [{"type": "message", "text": "Synthetic completion."}])

        transcript = load_json(FIXTURES / "fh.history.transcript-write/run.json")[
            "reply_script"
        ]
        self.assertEqual(transcript[0]["type"], "function_call")
        self.assertEqual(transcript[0]["name"], "bash")
        self.assertIn("sleep", transcript[0]["arguments"]["command"])
        self.assertEqual(transcript[1]["type"], "message")

        edit = load_json(FIXTURES / "pi.edit.atomic-and-fuzzy/run.json")["reply_script"]
        self.assertEqual(edit[0]["name"], "edit")
        self.assertEqual(edit[0]["arguments"]["path"], "crlf-bom.txt")
        self.assertEqual(
            edit[0]["arguments"]["edits"],
            [{"oldText": "beta", "newText": "BETA"}],
        )

        render = load_json(FIXTURES / "pi.bash.render/run.json")["reply_script"]
        self.assertEqual(render[0]["arguments"]["command"], "printf ok")

        read = load_json(FIXTURES / "pi.read.errors-images-empty/run.json")[
            "reply_script"
        ]
        self.assertEqual(read[0]["name"], "read")
        self.assertEqual(read[0]["arguments"]["path"], "pixel.png")

        for case_id in (
            "fh.request.defaults",
            "fh.host.api-key-routing",
            "pi.tools.default-order",
            "pi.request.thinking-medium",
            "pi.session.print-continue",
            "pi.tools.optional",
        ):
            script = load_json(FIXTURES / case_id / "run.json")["reply_script"]
            self.assertEqual(
                script, [{"type": "message", "text": "Synthetic completion."}], case_id
            )

    def test_specialized_drivers_list_recorder_limits_without_claiming_a_run(
        self,
    ) -> None:
        limits = {
            "fh.bash.parallel-serial": "two function calls in one assistant message",
            "fh.history.notes": "transcript edit between turns",
            "fh.history.fallback-compaction": "token estimate around window minus 16384",
            "fh.history.overflow-retry": "overflow error then one compact-and-retry",
            "fh.loop.max-turns": "1000 tool-requesting turns",
            "fh.loop.empty-and-cutoff": "empty completed replies and an incomplete cutoff",
            "fh.recovery.transcript-restore": "fresh rejected edit then a later refusal",
            "fh.loop.tool-pair-repair": "unpaired tool-call 400",
            "fh.history.image-rejection": "image rejection then stripped retry",
            "pi.tools.parallel": "two read calls in one assistant message",
            "pi.history.compaction-before-call": "threshold check before the next assistant response",
            "pi.recovery.overflow-once": "one overflow compact-and-retry",
            "pi.history.summary-shape": "summary request with no tools",
            "pi.request.tokens-and-cache": "anthropic-messages max tokens and cache marks",
        }
        for case_id, needle in limits.items():
            run = load_json(FIXTURES / case_id / "run.json")
            self.assertEqual(run["reply_script"], [], case_id)
            driver = run["driver"]
            blob = json.dumps(driver)
            self.assertIn(needle, blob, case_id)
            self.assertIn("recorder", blob.lower(), case_id)
            self.assertNotIn(
                "measured", blob.lower().replace("unmeasured", ""), case_id
            )


if __name__ == "__main__":
    unittest.main()
