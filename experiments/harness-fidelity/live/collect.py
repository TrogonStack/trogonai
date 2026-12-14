"""Collect one condition of a diagnostic sweep. Keep raw traces out of Git."""

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

from observe import BASE, BUDGET_CASE, FIXTURE_USER, check_script, run, script_for

IMAGE = "local/harness-fidelity:refs-v1"


def selected():
    cases = json.loads((BASE / "cases/openai-responses.json").read_text())["cases"]
    for spec in cases:
        case = spec["case_id"]
        record = json.loads((BASE / "cases/fixtures" / case / "run.json").read_text())
        if script := script_for(case, record):
            check_script(script)
            yield case


def docker_reference(case, image):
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
        "--mount",
        f"type=bind,source={BASE},target=/bench,readonly",
        image,
        "python3",
        "-B",
        "/bench/live/observe.py",
        case,
    ]
    result = subprocess.run(
        command,
        capture_output=True,
        timeout=660 if case == BUDGET_CASE else 110,
        check=True,
    )
    return json.loads(result.stdout)


def collect(side, output, cases, bins, revision):
    if side == "reference":
        image = subprocess.check_output(
            ["docker", "image", "inspect", IMAGE, "--format", "{{.Id}}"], text=True
        ).strip()
    else:
        binaries = {"fh": bins / "trogonai-freehand", "pi": bins / "trogonai-pi"}
        digests = {}
        for style, binary in binaries.items():
            with binary.open("rb") as f:
                digests[style] = hashlib.file_digest(f, "sha256").hexdigest()
    output.mkdir(parents=True, exist_ok=False, mode=0o700)
    for case in cases:
        try:
            if side == "reference":
                row = docker_reference(case, image)
                row["image"] = image
            else:
                style = case.split(".")[0]
                row = run(case, binaries[style].resolve())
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
    parser.add_argument("--case", action="append", choices=list(selected()))
    args = parser.parse_args()
    if args.side == "candidate" and (
        not args.bin_dir or not args.revision or sys.platform != "darwin"
    ):
        parser.error("candidate requires macOS, --bin-dir and --revision")
    os.umask(0o077)
    collect(
        args.side,
        args.directory,
        args.case or list(selected()),
        args.bin_dir,
        args.revision,
    )


if __name__ == "__main__":
    main()
