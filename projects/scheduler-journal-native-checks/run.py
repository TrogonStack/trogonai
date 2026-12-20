"""Run actual Rust codec tests and source mutations in a disposable managed snapshot."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import traceback

from results import CONTROLS, PREFIX, Outcome, validate

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
SOURCE = Path("rsworkspace/crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs")
TEST_SOURCE = SOURCE.parent / "tests/codec_properties_tests.rs"
PRIVATE = REPO / ".trogonai/analysis/journal-native-checks"
OUTPUT = HERE / ".evidence/native-tests.json"
TASK = Path(".config/mise/tasks/check/journal-native")
CARGO = ["cargo", "test", "--locked", "-p", "trogon-scheduler", "--lib"]


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inventory() -> list[Path]:
    raw = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "rsworkspace", "proto", ".cargo"],
        cwd=REPO,
    )
    paths = sorted({Path(os.fsdecode(item)) for item in raw.split(b"\0") if item})
    if SOURCE not in paths:
        raise ValueError("Missing production source")
    for path in paths:
        source = REPO / path
        if (not source.is_file() or not source.resolve().is_relative_to(REPO)
                or source.is_symlink() and Path(os.readlink(source)).is_absolute()):
            raise ValueError("Missing source or unsupported symlink")
    return paths


def hashes(base: Path, paths: list[Path]) -> dict[str, str]:
    for path in paths:
        candidate = base / path
        if (not candidate.resolve().is_relative_to(base)
                or candidate.is_symlink() and Path(os.readlink(candidate)).is_absolute()):
            raise ValueError("Snapshot input escapes its own root or uses an absolute symlink")
    return {str(path): digest(base / path) for path in paths}


def identity(paths: list[Path]) -> str:
    lane = [p.relative_to(REPO) for p in HERE.rglob("*")
            if p.is_file() and (p.suffix == ".py" or p.parent.name == "mutations")
            and not {".evidence", "__pycache__"}.intersection(p.relative_to(HERE).parts)]
    environment = {name: hashlib.sha256(value.encode()).hexdigest() for name, value in os.environ.items()
                   if name.startswith(("CARGO_", "RUST", "CC_", "CXX_", "PROPTEST_"))
                   or name in {"CC", "CXX", "SDKROOT", "PATH"}}
    links = {str(path): hashlib.sha256(os.readlink(REPO / path).encode()).hexdigest()
             for path in paths if (REPO / path).is_symlink()}
    inputs = {"files": hashes(REPO, sorted(set(paths + lane + [TASK]))), "environment": environment, "links": links}
    return hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()


def tool_identity() -> dict:
    result = {}
    for name, arguments in (("cargo", ["--version"]), ("rustc", ["-vV"]), ("git", ["--version"]), ("python3", ["--version"])):
        executable = shutil.which(name)
        if executable is None:
            raise ValueError("Missing required native tool")
        version = subprocess.check_output([name, *arguments], cwd=REPO, stderr=subprocess.STDOUT, timeout=60).decode().strip()
        result[name] = {"version": version, "executable_sha256": digest(Path(executable).resolve())}
    return result


def run(command: list[str], cwd: Path, log: Path, timeout: int) -> Outcome:
    env = dict(os.environ, CARGO_TERM_COLOR="never", RUST_BACKTRACE="0")
    with log.open("w") as stream:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = process.wait(timeout=timeout)
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            raise
    return Outcome(code, log.read_bytes().decode(errors="replace"))


def record_run(control: str, build: Outcome, test: Outcome, build_log: Path, test_log: Path) -> dict:
    if build.code != 0:
        raise ValueError("Native mutation must compile with unchanged lint settings")
    result = validate(test, control)
    for name, outcome, path in (("build", build, build_log), ("test", test, test_log)):
        raw = path.read_bytes()
        if raw.decode(errors="replace") != outcome.output:
            raise ValueError("Raw log differs from captured process output")
        result[name + "_exit_code"] = outcome.code
        result[name + "_log_sha256"] = hashlib.sha256(raw).hexdigest()
    return result


def assert_unchanged(snapshot: Path, paths: list[Path], originals: dict[str, str]) -> None:
    if hashes(snapshot, paths) != originals:
        raise ValueError("Snapshot inputs changed outside the intended source mutation")


def check(timeout: int) -> None:
    OUTPUT.parent.mkdir(exist_ok=True)
    OUTPUT.unlink(missing_ok=True)
    PRIVATE.mkdir(parents=True, exist_ok=True)
    paths = inventory()
    before = identity(paths)
    original_hashes = hashes(REPO, paths)
    original_source = (REPO / SOURCE).read_bytes()
    tools = tool_identity()
    runs = {}
    with tempfile.TemporaryDirectory(prefix="snapshot-", dir=PRIVATE) as temporary:
        snapshot = Path(temporary)
        for relative in paths:
            destination = snapshot / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(REPO / relative, destination, follow_symlinks=False)
        subprocess.run(["git", "init", "--quiet", str(snapshot)], check=True)
        assert_unchanged(snapshot, paths, original_hashes)
        source = snapshot / SOURCE
        for control in ("baseline", *CONTROLS):
            print("Native journal check: " + control, flush=True)
            source.write_bytes(original_source)
            try:
                if control != "baseline":
                    patch = HERE / "mutations" / (control + ".patch")
                    for options in (["--check"], []):
                        subprocess.run(["git", "apply", *options, str(patch)], cwd=snapshot,
                                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                mutated_hash = digest(source)
                if control != "baseline" and mutated_hash == original_hashes[str(SOURCE)]:
                    raise ValueError("Mutation did not change source")
                mutated_inputs = dict(original_hashes, **{str(SOURCE): mutated_hash})
                assert_unchanged(snapshot, paths, mutated_inputs)
                build_log = PRIVATE / (control + "-build.internal.trogonai.md")
                test_log = PRIVATE / (control + "-test.internal.trogonai.md")
                build = run([*CARGO, "--no-run"], snapshot / "rsworkspace", build_log, timeout)
                if build.code != 0:
                    raise ValueError("Native mutation must compile with unchanged lint settings")
                selection = [PREFIX] if control == "baseline" else [CONTROLS[control][0], "--exact"]
                outcome = run([*CARGO, "--", *selection, "--format=pretty", "--test-threads=1"], snapshot / "rsworkspace",
                              test_log, timeout)
                assert_unchanged(snapshot, paths, mutated_inputs)
                runs[control] = record_run(control, build, outcome, build_log, test_log)
                runs[control]["source_sha256"] = mutated_hash
                if control != "baseline":
                    runs[control]["mutation_sha256"] = digest(patch)
            finally:
                source.write_bytes(original_source)
                assert_unchanged(snapshot, paths, original_hashes)
    if inventory() != paths or identity(paths) != before or tool_identity() != tools:
        raise ValueError("Checkout, tool or environment identity changed")
    receipt = {
        "schema": 1, "status": "native-tests-passed", "scope": "finite-generated-rust-codec-tests-and-compiled-controls",
        "mathematical_verification": False, "source": str(SOURCE), "source_sha256": digest(REPO / SOURCE),
        "test_source": str(TEST_SOURCE), "test_source_sha256": digest(REPO / TEST_SOURCE),
        "inputs_sha256": before, "tools": tools, "cargo_arguments": CARGO[1:], "runs": runs,
    }
    stage = OUTPUT.with_suffix(".tmp")
    stage.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    stage.replace(OUTPUT)
    print("Native codec baseline and eight compiled mutation controls passed; finite functional evidence only.", flush=True)


def interrupted(_signum: int, _frame: object) -> None:
    raise InterruptedError("Native checks interrupted")


def main() -> None:
    OUTPUT.unlink(missing_ok=True)
    OUTPUT.with_suffix(".tmp").unlink(missing_ok=True)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=int, default=1800, help="Maximum seconds for each compile or test process")
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    for stop in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(stop, interrupted)
    try:
        check(args.timeout)
    except (Exception, KeyboardInterrupt):
        OUTPUT.unlink(missing_ok=True)
        OUTPUT.with_suffix(".tmp").unlink(missing_ok=True)
        PRIVATE.mkdir(parents=True, exist_ok=True)
        (PRIVATE / "failure.internal.trogonai.md").write_text(traceback.format_exc())
        raise SystemExit("Native journal checks failed. Inspect private .trogonai/analysis/journal-native-checks logs.") from None


if __name__ == "__main__":
    main()
