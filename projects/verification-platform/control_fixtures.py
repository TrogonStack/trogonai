"""Replay public controls locally. Only allowlisted observations leave the runner."""

import argparse
import json
import os
import re
import selectors
import signal
import subprocess
import tempfile
from pathlib import Path

import evidence as ev
from catalog import ROOT, unique_fields

MANIFEST = Path(__file__).with_name("control-fixtures.json")
REVISION = "391152af507f308fbdb254bebe3abfe56773a330"
JOURNAL = "tlaworkspace/decider-journal"
TLC = ".config/mise/tasks/tla/check"
LEAN = ["mise", "exec", ev.TOOLCHAIN, "--", "lean"]
INPUTS = "projects/verification-platform/fixtures/controls"
HYDRO = [
    "mise",
    "run",
    "--skip-tools",
    "verification:hydro",
    "--",
    "--exact",
    "no_such_control_scenario",
]


def controls():
    for kind, config, outcome, meaning in (
        ("success", "Guarded", "pass", "bounded success"),
        (
            "named-violation",
            "RefreshGuard",
            "violation AtMostOnce",
            "expected counterexample",
        ),
        (
            "wrong-violation",
            "RefreshGuard",
            "expected 'violation JournalBeforeSend', TLC found 'violation AtMostOnce'",
            "reject control mismatch",
        ),
    ):
        name = f"{JOURNAL}/{config}.cfg"
        wrong = kind == "wrong-violation"
        yield {
            "kind": kind,
            "command": [TLC, name],
            "provenance": {
                "model": f"{JOURNAL}/JournalRecovery.tla",
                "expectation": "replace first line with violation JournalBeforeSend"
                if wrong
                else "original",
            },
            "exit": int(wrong),
            "output": outcome,
            "interpretation": meaning,
        }
    for kind, source, result in (
        ("missing-theorem", "Missing", "Unknown constant `verificationMissing`"),
        ("failed-compile", "Compile", "Type mismatch"),
        ("interrupted", "Interrupt", "control started"),
    ):
        path = f"{INPUTS}/{source}.lean"
        interrupt = kind == "interrupted"
        options = ["--run"] if interrupt else ["--json", "-DwarningAsError=true"]
        yield {
            "kind": kind,
            "command": [*LEAN, *options, path],
            "provenance": {"sha256": ev.digest((ROOT / path).read_bytes())},
            "exit": -signal.SIGINT if interrupt else 1,
            "output": result,
            "interpretation": "incomplete after SIGINT"
            if interrupt
            else "reject proof",
        }
    yield {
        "kind": "zero-scenarios",
        "command": HYDRO,
        "provenance": {"source": "projects/hydro-verification/tests/decisions.rs"},
        "exit": 0,
        "output": "running 0 tests",
        "interpretation": "inconclusive despite successful process exit",
    }


def document():
    return {"schema": 1, "producer_revision": REVISION, "fixtures": list(controls())}


def validate(path=MANIFEST):
    actual = json.loads(path.read_text(), object_pairs_hook=unique_fields)
    if json.dumps(actual, sort_keys=True) != json.dumps(document(), sort_keys=True):
        raise ValueError(
            "control set differs from the reviewed commands, inputs or outcomes"
        )


def check_output(case, text):
    kind = case["kind"]
    expected = case["output"]
    if case["command"][0] == TLC:
        config = re.escape(case["command"][1])
        if kind == "wrong-violation":
            pattern = rf"^FAIL +{config}: {re.escape(expected)}$"
        else:
            pattern = rf"^ok +{config}: {re.escape(expected)} \([1-9][0-9]*(?:,[0-9]{{3}})* distinct states found\)$"
        ev.single(pattern, text)
        if len(re.findall(r"^(?:FAIL|ok) +.*\.cfg:", text, re.MULTILINE)) != 1:
            raise ValueError("ambiguous TLC result")
    elif kind == "zero-scenarios":
        ev.single(
            r"^running 0 tests\n+"
            r"^test result: ok\. 0 passed; 0 failed; 0 ignored; 0 measured; [1-9]\d* filtered out;.*$",
            text,
        )
        if (
            text.count("test result:") != 1
            or "exhaustive inputs:" in text
            or len(re.findall(r"^running \d+ tests?$", text, re.MULTILINE)) != 1
        ):
            raise ValueError("unexpected Hydro test results")
    elif kind == "interrupted":
        if text.strip() != expected:
            raise ValueError("missing interruption marker")
    else:
        messages = [
            json.loads(line) for line in text.splitlines() if line.startswith("{")
        ]
        errors = [
            msg["data"].splitlines()[0]
            for msg in messages
            if msg["severity"] == "error"
        ]
        if errors != [expected]:
            raise ValueError(f"unexpected Lean diagnostics for {kind}")


def interrupt(case):
    with (
        subprocess.Popen(
            case["command"],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        ) as child,
        selectors.DefaultSelector() as selector,
    ):
        try:
            selector.register(child.stdout, selectors.EVENT_READ)
            if not selector.select(60):
                raise ValueError("Lean did not start the interruption control")
            check_output(case, os.read(child.stdout.fileno(), 256).decode())
            os.killpg(child.pid, signal.SIGINT)
            if child.wait(timeout=10) != case["exit"]:
                raise ValueError("Lean did not terminate on SIGINT")
        except BaseException:
            ev.stop_group(child)
            raise


def replay(case):
    if case["kind"] == "interrupted":
        interrupt(case)
        return
    env = os.environ.copy()
    env.pop("BUILD_WORKSPACE_DIRECTORY", None)
    with tempfile.TemporaryDirectory() as stage:
        if case["command"][0] == TLC:
            env["MISE_PROJECT_ROOT"] = stage
            for path in (case["provenance"]["model"], case["command"][1]):
                data = (ROOT / path).read_bytes()
                if case["kind"] == "wrong-violation" and path.endswith(".cfg"):
                    data = data.replace(
                        b"expect: violation AtMostOnce",
                        b"expect: violation JournalBeforeSend",
                        1,
                    )
                dest = Path(stage) / path
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(data)
        output = ev.run_bounded(case["command"], 1800, env, expected=case["exit"])
        check_output(case, output.decode())


def replay_all():
    hydro = ev.programs()["hydro"]
    if reason := ev.blocked(hydro):
        raise ValueError(reason)
    inputs = [
        TLC,
        JOURNAL,
        ev.RUNNER,
        "projects/verification-platform/catalog.json",
        *hydro.inputs,
    ]
    check_revision(inputs)
    for case in controls():
        replay(case)
        print(f"{case['kind']}: {case['interpretation']}")
    check_revision(inputs)
    validate()


def check_revision(inputs):
    for target in (["HEAD"], []):
        if subprocess.run(
            ["git", "diff", "--quiet", REVISION, *target, "--", *inputs],
            cwd=ROOT,
            check=False,
        ).returncode:
            raise ValueError(
                "producer sources differ from the recorded revision or history is unavailable"
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--replay", action="store_true", help="execute owner commands locally"
    )
    args = parser.parse_args()
    try:
        validate()
        if args.replay:
            replay_all()
        else:
            print("Control fixture manifest matches the reviewed inventory.")
    except OSError:
        raise SystemExit("Control fixtures rejected. Filesystem error.") from None
    except (ValueError, subprocess.TimeoutExpired) as error:
        raise SystemExit(f"Control fixtures rejected. {error}") from None
