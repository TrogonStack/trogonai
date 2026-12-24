"""Compile the submitted Rust date function against independent calendar cases."""

import argparse
import calendar
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

GATE = [(2023, 1), (1900, 2), (2000, 2), (2024, 2), (2023, 2), (2024, 4),
        (2024, 7), (2024, 8), (2024, 9), (2024, 10), (2024, 11), (2024, 12)]


def compile_cases(source, rustc, *, full_cycle=False):
    # Constant evaluation exercises the function without executing a submitted native binary.
    if full_cycle:
        expected = [calendar.monthrange(y, m)[1] for y in range(2000, 2400) for m in range(1, 13)]
        body = ("const _: () = { let days: &[u8] = &" + str(expected) + "; let mut i = 0; "
                "while i < days.len() { assert!(candidate::days_in_month(2000 + (i / 12) as u32, "
                "1 + (i % 12) as u32) == days[i] as u32); i += 1; } };")
    else:
        body = "\n".join(f"const _: () = assert!(candidate::days_in_month({y}, {m}) == "
                         f"{calendar.monthrange(y, m)[1]});" for y, m in GATE)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "candidate.rs").write_bytes(source)
        (root / "checks.rs").write_text("#![forbid(unsafe_code)]\nmod candidate;\n" + body)
        proc = subprocess.run([rustc, "--edition=2024", "--crate-type=lib", "--emit=metadata",
                               "--target=wasm32-unknown-unknown", "--error-format=json", "checks.rs"],
                              cwd=root, env={"PATH": "/usr/bin:/bin"}, capture_output=True, text=True, timeout=25)
    if proc.returncode == 0:
        return {"verdict": "passed"}
    diagnostics = [json.loads(line) for line in proc.stderr.splitlines() if line.startswith("{")]
    if not diagnostics:
        raise RuntimeError(f"rustc failed without a diagnostic (exit {proc.returncode})")
    failures = []
    for diag in diagnostics:
        if (diag.get("code") or {}).get("code") == "E0080":
            # Bind the failure to a generated assertion, rather than a string in candidate code.
            for span in diag.get("spans", []):
                if not span["is_primary"]:
                    continue
                while span.get("expansion"):
                    span = span["expansion"]["span"]
                if span["file_name"] == "checks.rs":
                    i = span["line_start"] - 3
                    if not full_cycle and 0 <= i < len(GATE):
                        failures.append(i)
    if failures:
        y, m = GATE[min(failures)]
        return {"verdict": "wrong_value", "year": y, "month": m, "expected": calendar.monthrange(y, m)[1]}
    if full_cycle and any((d.get("code") or {}).get("code") == "E0080" for d in diagnostics):
        return {"verdict": "wrong_value"}
    message = next((d["message"] for d in diagnostics if d.get("level") == "error"), "compilation failed")
    return {"verdict": "compile_error", "diagnostic": message[:250]}


def completion_contract(arguments):
    return {"goal": "calendar.rs implements Gregorian month lengths for all valid months.",
            "checks": [{"id": "calendar", "run": [sys.executable, "-I", str(Path(__file__).resolve()), *arguments]}],
            "max_attempts": 2}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("settings", type=Path, nargs="?", help="host settings for the paired experiment")
    mode.add_argument("--rustc", type=Path, help="check the sample cases and require a full-cycle pass")
    parser.add_argument("--print-contract", action="store_true", help="emit a native CLI task contract")
    args = parser.parse_args()
    if args.print_contract:
        if not args.rustc:
            parser.error("--print-contract requires --rustc")
        contract = completion_contract(["--rustc", str(args.rustc.resolve())])
        contract["verify_on_step_limit"] = True
        print(json.dumps(contract))
        return
    config = json.loads(args.settings.read_text()) if args.settings else {"rustc": str(args.rustc.resolve())}
    path = Path("calendar.rs")
    if path.is_file():
        source = path.read_bytes()
        result = compile_cases(source, config["rustc"])
        if args.rustc and result["verdict"] == "passed":
            result = compile_cases(source, config["rustc"], full_cycle=True)
        result["source_sha256"] = hashlib.sha256(source).hexdigest()
    else:
        result = {"verdict": "missing_source", "source_sha256": None}
    if "log" in config:
        with Path(config["log"]).open("a") as stream:
            print(json.dumps(result), file=stream)
    if result["verdict"] == "passed":
        return
    if config.get("feedback") == "notice":
        sys.exit("Calendar verification failed.")
    if result["verdict"] == "wrong_value":
        if "year" not in result:
            sys.exit("Edit calendar.rs to handle the whole Gregorian cycle. The sample cases passed, "
                     "but at least one month from 2000 through 2399 has the wrong length.")
        sys.exit(f'Edit calendar.rs now. For year {result["year"]}, month {result["month"]}, '
                 f'days_in_month must return {result["expected"]}. Correct the general rule and finish.')
    sys.exit("Edit calendar.rs to restore the requested const function. " + result.get("diagnostic", ""))


if __name__ == "__main__":
    main()
