"""Verify the unchanged Rust constructor in a disposable copy of repository inputs."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import traceback

from results import PREFIX, validate
from setup import HERE, PIN, ASSET, check, digest

REPO = HERE.parents[1]
SOURCE = Path("rsworkspace/crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs")
PRIVATE = REPO / ".trogonai/analysis/journal-rust-proof"
OUTPUT = HERE / ".evidence/result.json"
CBMC_ARGS = ["--cbmc-args", "--unwind", "2", "--unwindset", "memcmp.0:6"]


def source_paths():
    output = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "rsworkspace", "proto", ".cargo"],
        cwd=REPO)
    paths = sorted({Path(os.fsdecode(path)) for path in output.split(b"\0") if path})
    if SOURCE not in paths:
        raise ValueError("Original constructor missing from source inventory")
    for path in paths:
        if not (REPO / path).is_file() or not (REPO / path).resolve().is_relative_to(REPO):
            raise ValueError("Unsupported missing source or external symlink")
    return paths


def fingerprint(paths):
    lane = [p.relative_to(REPO) for p in HERE.rglob("*")
            if p.is_file() and not {".tools", ".evidence", "__pycache__"}.intersection(p.relative_to(HERE).parts)]
    automation = [Path(".config/mise/tasks/verification/journal-rust-proof"),
                  Path(".github/workflows/ci-journal-source-proof.yml")]
    files = {str(path): digest(REPO / path) for path in sorted(set(paths + lane + automation))}
    environment = {name: hashlib.sha256(value.encode()).hexdigest() for name, value in os.environ.items()
                   if name.startswith(("CARGO_", "RUST", "CC_", "CXX_")) or name in {"CC", "CXX", "SDKROOT"}}
    links = {str(path): hashlib.sha256(os.readlink(REPO / path).encode()).hexdigest()
             for path in paths if (REPO / path).is_symlink()}
    return hashlib.sha256(json.dumps({"files": files, "links": links, "environment": environment}, sort_keys=True).encode()).hexdigest()


def run(command, cwd, env, log, timeout=900):
    with log.open("w") as stream:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stream,
                                   stderr=subprocess.STDOUT, start_new_session=True)
        try:
            return process.wait(timeout=timeout)
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
            finally:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
            raise


def verify():
    OUTPUT.parent.mkdir(exist_ok=True)
    OUTPUT.unlink(missing_ok=True)
    PRIVATE.mkdir(parents=True, exist_ok=True)
    tools = check()
    paths = source_paths()
    identity = fingerprint(paths)
    original = (REPO / SOURCE).read_bytes()
    harness = (HERE / "constructor.rs").read_bytes()
    env = dict(os.environ, RUSTUP_TOOLCHAIN=PIN["rust_toolchain"], CARGO_INCREMENTAL="0",
               CARGO_BUILD_JOBS="4", CARGO_PROFILE_DEV_DEBUG="0", MBX_SCHEDULER="false")
    env["PATH"] = str(tools / "bin") + os.pathsep + env.get("PATH", "")
    runs = {}
    with tempfile.TemporaryDirectory(prefix="snapshot-", dir=PRIVATE) as temporary:
        snapshot = Path(temporary)
        for relative in paths:
            destination = snapshot / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(REPO / relative, destination)
        subprocess.run(["git", "init", "--quiet", str(snapshot)], check=True)
        if any(digest(snapshot / path) != digest(REPO / path) for path in paths):
            raise ValueError("Snapshot differs from checkout")
        workspace = snapshot / "rsworkspace"
        if shutil.which("mbx"):
            print("Preparing managed Cargo target", flush=True)
            status = run(["mbx", "+" + PIN["rust_toolchain"], "check", "--locked", "--lib", "-p", "trogon-scheduler"],
                         workspace, env, PRIVATE / "prepare.internal.trogonai.md")
            if status:
                raise ValueError("Managed Cargo preparation failed")
        source = snapshot / SOURCE
        for control in ("baseline", "revision", "payload"):
            print("Checking direct Rust constructor: " + control, flush=True)
            source.write_bytes(original)
            try:
                if control != "baseline":
                    patch = HERE / "mutations" / (control + ".patch")
                    for args in (["--check"], []):
                        subprocess.run(["git", "apply", *args, str(patch)], cwd=snapshot,
                                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                source.write_bytes(source.read_bytes() + harness)
                analysis_hash = digest(source)
                raw = PRIVATE / (control + "-results.internal.trogonai.md")
                raw.unlink(missing_ok=True)
                command = [tools / "bin/kani-driver", "kani", "--package", "trogon-scheduler", "--lib",
                           "--harness", PREFIX.rsplit("::", 2)[-2], "--jobs", "1", "-Z", "unstable-options",
                           "--export-json", raw, *CBMC_ARGS]
                code = run(command, workspace, env, PRIVATE / (control + "-verification.internal.trogonai.md"))
                runs[control] = validate(json.loads(raw.read_text()), code, control)
                runs[control]["analysis_input_sha256"] = analysis_hash
                if control != "baseline":
                    runs[control]["mutation_sha256"] = digest(patch)
            finally:
                source.write_bytes(original)
        if any(digest(snapshot / path) != digest(REPO / path) for path in paths):
            raise ValueError("Verification modified snapshot inputs")
    check()
    if source_paths() != paths or fingerprint(paths) != identity or (REPO / SOURCE).read_bytes() != original:
        raise ValueError("Checkout or verification inputs changed")
    receipt = {"schema": 1, "status": "verified", "scope": "bounded-original-rust-constructor",
               "source": str(SOURCE), "source_sha256": hashlib.sha256(original).hexdigest(),
               "inputs_sha256": identity, "harness_sha256": hashlib.sha256(harness).hexdigest(),
               "kani": PIN["kani"], "rustc": PIN["rustc"], "cbmc": PIN["cbmc"],
               "target": ASSET["target"], "archive_sha256": ASSET["sha256"],
               "bounds": {"events": 1, "type": "event", "content_bytes": 1, "header_entries": 0,
                          "uuids": "all u128", "revision": "all u64 under harness preconditions",
                          "positions": "all nonzero u64", "guard": "NoStream or At", "receipt": "None or Some",
                          "unwind": 2, "unwindset": "memcmp.0:6"},
               "runs": runs}
    stage = OUTPUT.with_suffix(".tmp")
    stage.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    stage.replace(OUTPUT)
    print("Direct Rust constructor verified: baseline, covers and intended source regressions", flush=True)


if __name__ == "__main__":
    try:
        verify()
    except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError):
        OUTPUT.unlink(missing_ok=True)
        PRIVATE.mkdir(parents=True, exist_ok=True)
        (PRIVATE / "failure.internal.trogonai.md").write_text(traceback.format_exc())
        raise SystemExit("Direct Rust verification failed. Inspect private .trogonai/analysis/journal-rust-proof logs.") from None
