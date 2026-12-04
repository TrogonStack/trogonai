"""Exercise the calendar checker and recompile each recorded final submission."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from experiment import digest, sources
from verify import compile_cases


def validate(rustc, files):
    reference, seeds = sources()
    expected_failures = {"century": (1900, 2, 28), "september": (2024, 9, 30)}
    for fault, (year, month, expected) in expected_failures.items():
        assert compile_cases(seeds[fault].encode(), rustc) == {
            "verdict": "wrong_value", "year": year, "month": month, "expected": expected}
    for cycle in (False, True):
        assert compile_cases(reference.encode(), rustc, full_cycle=cycle)["verdict"] == "passed"
        for seed in seeds.values():
            assert compile_cases(seed.encode(), rustc, full_cycle=cycle)["verdict"] == "wrong_value"
        assert compile_cases(b"pub const fn (", rustc, full_cycle=cycle)["verdict"] == "compile_error"
    # Correcting the disclosed example alone does not repair the full calendar.
    narrow = seeds["century"].replace("    true\n}", "    year != 1900\n}")
    assert compile_cases(narrow.encode(), rustc)["verdict"] == "passed"
    assert compile_cases(narrow.encode(), rustc, full_cycle=True)["verdict"] == "wrong_value"
    checker = Path(__file__).resolve().with_name("verify.py")
    command = [sys.executable, "-I", str(checker), "--rustc", str(rustc), "--print-contract"]
    contract = json.loads(subprocess.check_output(command, text=True))
    assert contract["verify_on_step_limit"] is True
    run = contract["checks"][0]["run"]
    with tempfile.TemporaryDirectory() as tmp:
        for source, message in [(None, "restore"), (seeds["century"], "1900"), (narrow, "whole Gregorian cycle"),
                                (reference, None)]:
            if source is not None:
                (Path(tmp) / "calendar.rs").write_text(source)
            checked = subprocess.run(run, cwd=tmp, capture_output=True, text=True)
            if message is None:
                assert checked.returncode == 0, checked.stderr
            else:
                assert checked.returncode == 1 and message in checked.stderr, checked.stderr
    print("Verified the generated contract, both faults, missing and invalid source, and a single-year repair.")
    for path in files:
        rows = [json.loads(s) for s in path.read_text().splitlines()]
        for row in rows:
            seed = seeds[row["fault"]].encode()
            initial_hash = digest(seed)
            assert initial_hash == row["seed_sha256"]
            source = row["final_source"]
            if source is None:
                gate = {"verdict": "missing_source", "source_sha256": None}
                cycle = "missing_source"
            else:
                data = source.encode()
                gate = {**compile_cases(data, rustc), "source_sha256": digest(data)}
                cycle = compile_cases(data, rustc, full_cycle=True)["verdict"]
            assert cycle == row["full_cycle"]
            if row.get("start") == "ordinary_prompt":
                assert row["exit"] != 0 or (gate["verdict"] == "passed" and cycle == "passed")
                if "final_verification" in row:
                    assert row["exit"] == 6
                    passed = gate["verdict"] == "passed" and cycle == "passed"
                    assert row["final_verification"] == ("passed" if passed else "failed")
                continue
            initial = compile_cases(seed, rustc)
            assert row["checks"][0] == {**initial, "source_sha256": initial_hash}
            assert len(row["checks"]) <= 2
            if len(row["checks"]) == 2 or row["exit"] == 0:
                assert gate == row["checks"][-1]
            outcome = "unresolved"
            if row["exit"] == 0:
                assert gate["verdict"] == "passed"
                outcome = "verified_repair" if cycle == "passed" else "unsupported_acceptance"
            assert outcome == row["outcome"]
        print(f"Recompiled {len(rows)} records from {path.name}.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rustc", type=Path, required=True)
    parser.add_argument("records", type=Path, nargs="*")
    args = parser.parse_args()
    validate(args.rustc.resolve(), args.records)
