"""Collect one condition of a diagnostic sweep. Keep raw traces out of Git."""

import argparse
import hashlib
import io
import json
import os
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

from observe import BASE, BUDGET_CASE, FIXTURE_USER, check_script, run, script_for
from runner import _restore_inputs

IMAGE = "local/harness-fidelity:refs-v1"


def has_follow_up(case, script):
    # The budget driver retains only a digest of each input array.
    return case != BUDGET_CASE and any(
        reply["type"] in {"function_call", "function_calls"} for reply in script[:-1]
    )


def selected(*, tool_outputs=False):
    cases = json.loads((BASE / "cases/openai-responses.json").read_text())["cases"]
    for spec in cases:
        case = spec["case_id"]
        record = json.loads((BASE / "cases/fixtures" / case / "run.json").read_text())
        if script := script_for(case, record):
            check_script(script)
            if not tool_outputs or has_follow_up(case, script):
                yield case


RUNNER = (
    "live/observe.py",
    "live/history.py",
    "live/transcript.py",
    "live/variants.py",
    "recorder/provider.py",
    "recorder/privacy.py",
    "recorder/runner.py",
)
CONTROL_RUNNER = (
    "live/controls.py",
    "live/freehand_controls.py",
    "live/pi_controls.py",
    "live/pi_shell.py",
)
BOOTSTRAP = """
import io, json, sys, tempfile, zipfile
from pathlib import Path

stage = tempfile.TemporaryDirectory()
with stage as folder:
    root = Path(folder)
    with zipfile.ZipFile(io.BytesIO(sys.stdin.buffer.read())) as archive:
        archive.extractall(root)
    sys.path.insert(0, str(root / "live"))
    import observe
    case = (root / "scenario").read_text()
    pair = (root / "pair").read_text() if (root / "pair").is_file() else None
    row = observe.run(case, staging=stage, pair=pair)
    print(json.dumps(row))
"""


def reference_bundle(case, pair=None):
    """Send verified fixture bytes, never a checkout or a directory archive."""
    if Path(case).name != case or not case.startswith(("fh.", "pi.")):
        raise ValueError("invalid fixture name")
    fixture = Path("cases/fixtures") / case
    source = BASE / fixture
    data = io.BytesIO()
    with tempfile.TemporaryDirectory() as tmp, zipfile.ZipFile(data, "w") as archive:

        def add_file(name):
            path = BASE / name
            if (
                path.resolve() != path
                or not path.is_file()
                or path.stat().st_nlink != 1
            ):
                raise ValueError("unexpected runner or fixture source")
            raw = path.read_bytes()
            archive.writestr(str(name), raw)
            return raw

        for module in RUNNER:
            add_file(module)
        if pair is not None:
            for module in CONTROL_RUNNER:
                add_file(module)
            archive.writestr("pair", pair)
        record = json.loads(add_file(fixture / "run.json"))
        if record["case_id"] != case:
            raise ValueError("inconsistent fixture")
        root = Path(tmp)
        _restore_inputs(root, source / "tree", record)
        for path in (root / "tree").rglob("*"):
            if path.is_file():
                archive.writestr(
                    str(fixture / path.relative_to(root)), path.read_bytes()
                )
        archive.writestr("scenario", case)
    return data.getvalue()


def docker_reference(case, image, pair=None):
    command = [
        "docker",
        "run",
        "--rm",
        "--network=none",
        "--read-only",
        "--user",
        FIXTURE_USER,
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pids-limit=120",
        "--memory=1024m",
        "--tmpfs",
        "/tmp:rw,size=192m",
        *(["--tmpfs", "/private/tmp:rw,size=192m,mode=1777"] if pair else []),
        "--interactive",
        image,
        "python3",
        "-I",
        "-B",
        "-c",
        BOOTSTRAP,
    ]
    result = subprocess.run(
        command,
        input=reference_bundle(case, pair),
        capture_output=True,
        timeout=660 if case == BUDGET_CASE else 110,
        check=True,
    )
    return json.loads(result.stdout)


def collect(side, output, cases, bins, revision, *, pair=None):
    if pair is not None:
        from controls import Controls

        eligible = set(selected(tool_outputs=True))
        for case in cases:
            if case not in eligible:
                raise ValueError("control inputs require an observable tool script")
            Controls(pair, case)
    if side == "reference":
        image = subprocess.check_output(
            ["docker", "image", "inspect", IMAGE, "--format", "{{.Id}}"], text=True
        ).strip()
    else:
        prefix = "controlled" if pair else "trogonai"
        binaries = {"fh": bins / f"{prefix}-freehand", "pi": bins / f"{prefix}-pi"}
        digests = {}
        for style, binary in binaries.items():
            with binary.open("rb") as f:
                digests[style] = hashlib.file_digest(f, "sha256").hexdigest()
    output.mkdir(parents=True, exist_ok=False, mode=0o700)
    for case in cases:
        try:
            if side == "reference":
                row = docker_reference(case, image, pair)
                row["image"] = image
            else:
                style = case.split(".")[0]
                row = run(case, binaries[style].resolve(), pair=pair)
                row["candidate_revision"] = revision
                row["binary_sha256"] = digests[style]
            if (
                row["case_id"] != case
                or row["side"] != side
                or row.get("fixture_user") != FIXTURE_USER
            ):
                raise ValueError("inconsistent capture identity")
        except (subprocess.SubprocessError, ValueError, OSError) as error:
            row = {
                "case_id": case,
                "side": side,
                "collection_error": type(error).__name__,
            }
        (output / (case + ".json")).write_text(json.dumps(row, sort_keys=True) + "\n")
        print(
            case,
            row.get("returncode", row.get("collection_error")),
            len(row.get("events", [])),
            flush=True,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("side", choices=["reference", "candidate"])
    parser.add_argument("directory", type=Path)
    parser.add_argument("--bin-dir", type=Path)
    parser.add_argument("--revision")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--tool-outputs", action="store_true")
    scope.add_argument("--case", action="append", choices=list(selected()))
    parser.add_argument(
        "--pair",
        help="opt into controlled host inputs with a fresh 32-hex label shared by one pair",
    )
    args = parser.parse_args()
    if args.pair is not None and not (args.tool_outputs or args.case):
        parser.error("--pair requires --tool-outputs or an explicit --case")
    if args.side == "candidate" and (
        not args.bin_dir or not args.revision or sys.platform != "darwin"
    ):
        parser.error("candidate requires macOS, --bin-dir and --revision")
    os.umask(0o077)
    collect(
        args.side,
        args.directory,
        args.case or list(selected(tool_outputs=args.tool_outputs)),
        args.bin_dir,
        args.revision,
        pair=args.pair,
    )


if __name__ == "__main__":
    main()
