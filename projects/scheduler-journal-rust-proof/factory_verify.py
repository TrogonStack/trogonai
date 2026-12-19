"""Fail closed until the original-Rust factory proof backend is qualified."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import traceback

from factory_results import PREFIX, FAILURES, validate
from factory_loops import resolve_loops
from setup import HERE, PIN, ASSET, check, digest
from verify import REPO, SOURCE, source_paths, fingerprint, run

PRIVATE = REPO / ".trogonai/analysis/journal-factory-proof"
OUTPUT = HERE / ".evidence/factory.json"
CBMC_ARGS = ["--cbmc-args", "--symex-cache-dereferences", "--unwind", "3"]
MIR_FLAG = "-Zmir-opt-level=2"


class UnqualifiedBackend(ValueError):
    pass


def require_qualified_backend():
    raise UnqualifiedBackend(
        "Factory verification is blocked: the pinned Kani/CBMC backend is unqualified "
        "because copy modeling can report false success and false failure. "
        "Backend qualification requires a reviewed change; there is no override. "
        "See https://github.com/model-checking/kani/issues/5065 "
        "and https://github.com/diffblue/cbmc/issues/9237."
    )


def analysis_environment():
    env = dict(os.environ, RUSTUP_TOOLCHAIN=PIN["rust_toolchain"], CARGO_INCREMENTAL="0",
               CARGO_BUILD_JOBS="4", CARGO_PROFILE_DEV_DEBUG="0", MBX_SCHEDULER="false")
    env["RUSTFLAGS"] = (env.get("RUSTFLAGS", "").strip() + " " + MIR_FLAG).strip()
    if "CARGO_ENCODED_RUSTFLAGS" in env:
        previous = env["CARGO_ENCODED_RUSTFLAGS"]
        env["CARGO_ENCODED_RUSTFLAGS"] = previous + ("\x1f" if previous else "") + MIR_FLAG
    return env


def verify():
    OUTPUT.parent.mkdir(exist_ok=True)
    OUTPUT.unlink(missing_ok=True)
    PRIVATE.mkdir(parents=True, exist_ok=True)
    require_qualified_backend()
    tools = check()
    paths = source_paths()
    identity = fingerprint(paths)
    original = (REPO / SOURCE).read_bytes()
    harness = (HERE / "factory.rs").read_bytes()
    constructor_path = HERE / ".evidence/result.json"
    constructor_bytes = constructor_path.read_bytes()
    constructor = json.loads(constructor_bytes)
    if (constructor.get("status") != "verified"
            or constructor.get("scope") != "bounded-original-rust-constructor"
            or constructor.get("inputs_sha256") != identity
            or constructor.get("source_sha256") != hashlib.sha256(original).hexdigest()):
        raise ValueError("Current successful constructor evidence required before factory verification")
    env = analysis_environment()
    rustflags_hash = hashlib.sha256(env["RUSTFLAGS"].encode()).hexdigest()
    encoded_hash = (hashlib.sha256(env["CARGO_ENCODED_RUSTFLAGS"].encode()).hexdigest()
                    if "CARGO_ENCODED_RUSTFLAGS" in env else None)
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
            print("Preparing managed Cargo target for factory", flush=True)
            status = run(["mbx", "+" + PIN["rust_toolchain"], "check", "--locked", "--lib", "-p", "trogon-scheduler"],
                         workspace, env, PRIVATE / "prepare.internal.trogonai.md")
            if status:
                raise ValueError("Managed Cargo preparation failed")
        source = snapshot / SOURCE
        for control in FAILURES:
            print("Checking direct Rust factory: " + control, flush=True)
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
                           "--harness", PREFIX.rsplit("::", 2)[-2], "--jobs", "1", "-Z", "unstable-options"]
                status = run([*command, "--only-codegen"], workspace, env,
                             PRIVATE / (control + "-codegen.internal.trogonai.md"))
                if status:
                    raise ValueError("Factory code generation failed")
                binding = resolve_loops(workspace, tools, PRIVATE / (control + "-loops.internal.trogonai.md"))
                verification = command
                if control != "baseline":
                    selected = sorted({name for name, _ in FAILURES[control]})
                    verification = command[:command.index("--harness")]
                    verification += [argument for name in selected for argument in ("--harness", PREFIX + name)]
                    verification += ["--exact", "--jobs", "1", "-Z", "unstable-options"]
                code = run([*verification, "--export-json", raw, *CBMC_ARGS, "--unwindset", binding["unwindset"]],
                           workspace, env, PRIVATE / (control + "-verification.internal.trogonai.md"), timeout=3600)
                runs[control] = validate(json.loads(raw.read_text()), code, control)
                runs[control]["analysis_input_sha256"] = analysis_hash
                runs[control]["loop_bindings"] = binding["loops"]
                if control != "baseline":
                    runs[control]["mutation_sha256"] = digest(patch)
            finally:
                source.write_bytes(original)
        if any(digest(snapshot / path) != digest(REPO / path) for path in paths):
            raise ValueError("Verification modified snapshot inputs")
    check()
    if (source_paths() != paths or fingerprint(paths) != identity
            or (REPO / SOURCE).read_bytes() != original
            or constructor_path.read_bytes() != constructor_bytes):
        raise ValueError("Checkout or verification inputs changed")
    receipt = {
        "schema": 1, "status": "verified", "scope": "bounded-original-rust-factory",
        "source": str(SOURCE), "source_sha256": hashlib.sha256(original).hexdigest(),
        "inputs_sha256": identity, "harness_sha256": hashlib.sha256(harness).hexdigest(),
        "constructor_receipt_sha256": hashlib.sha256(constructor_bytes).hexdigest(),
        "kani": PIN["kani"], "rustc": PIN["rustc"], "cbmc": PIN["cbmc"],
        "target": ASSET["target"], "archive_sha256": ASSET["sha256"],
        "analysis": {"rustflags_added": [MIR_FLAG], "kani_user_rustflags_sha256": rustflags_hash,
                     "environment_encoded_rustflags_sha256": encoded_hash,
                     "symex_cache_dereferences": True, "observation": "factory-return-value-prefix",
                     "caller_destruction": False, "resource_cleanup": False, "leak_freedom": False},
        "bounds": {"events": {"min": 0, "max": 2}, "type": "empty or event",
                   "content_bytes_per_event": 1, "header_entries": 0, "uuids": "all u128",
                   "positions": "all nonzero u64", "guards": ["Any", "StreamExists", "NoStream", "At"],
                   "event_id_derivation": "actual CommandId::event_id and UUIDv5/SHA1, unstubbed",
                   "unwind": 3, "memcmp_unwind": 17,
                   "sha1_process_word_loop_unwind": 17, "empty_header_tree_loop_unwind": 1},
        "runs": runs,
    }
    stage = OUTPUT.with_suffix(".tmp")
    stage.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    stage.replace(OUTPUT)
    print("Direct Rust factory verified: bounded classification, preservation and intended source regressions", flush=True)


if __name__ == "__main__":
    try:
        verify()
    except UnqualifiedBackend as error:
        PRIVATE.mkdir(parents=True, exist_ok=True)
        (PRIVATE / "failure.internal.trogonai.md").write_text(traceback.format_exc())
        raise SystemExit(str(error)) from None
    except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError):
        OUTPUT.unlink(missing_ok=True)
        PRIVATE.mkdir(parents=True, exist_ok=True)
        (PRIVATE / "failure.internal.trogonai.md").write_text(traceback.format_exc())
        raise SystemExit("Direct Rust factory verification failed. Inspect private .trogonai/analysis/journal-factory-proof logs.") from None
