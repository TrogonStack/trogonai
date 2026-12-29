"""Exercise the actual CI provenance task without compiling components.

Run as `python3 component_provenance.py <task>`, where <task> is
.config/mise/tasks/github/workflows/ci-cargo/verify-component-provenance.
Each case builds a scratch checkout with the repository's layout, runs the
real task against it, and expects only the valid cases to pass.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

TASK = Path(sys.argv[1]).resolve()
NAMES = [
    "core", "core-builtin", "definitions-builtin", "term", "embed", "durable-embed", "durable-bound-embed", "hosted-acp", "skills-embed",
    "workspace-read-tool", "list-files-tool", "grep-tool", "glob-tool", "candidates-tool",
    "write-tool", "edit-tool", "create-folder-tool", "delete-tool", "rename-tool", "copy-tool", "check-tool", "process-tool", "pty-tool",
    "http-tool", "desktop-tool", "lsp", "contract-checker", "contract-approver", "reference-provider", "reference-hook",
    "reference-mcp-server", "herdr-hook", "otlp-exporter", "wasi-p3-proof", "script-sandbox",
]
# TASK is .config/mise/tasks/github/workflows/ci-cargo/<task>; the product
# list must match what the build task (harness:components-build) ships.
built_names = set(re.findall(
    r"target/components/(trogonai-[a-z0-9-]+\.wasm)",
    (TASK.parents[3] / "harness/components-build").read_text(),
))
expected_names = {"trogonai-" + name + ".wasm" for name in NAMES}
assert built_names == expected_names, (
    f"harness:components ships {sorted(built_names ^ expected_names)} differently from this fixture"
)

VALID = ("valid", "valid-nested-fixture", "valid-task-source", "valid-binary")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def run(args, cwd):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True, check=True).stdout.strip()


with tempfile.TemporaryDirectory(prefix="trogonai-provenance-proof-") as tmp:
    tmp = Path(tmp)
    root = tmp / "checkout"
    workspace = root / "rsworkspace"
    tasks = root / ".config/mise/tasks/harness"
    (workspace / "wit").mkdir(parents=True)
    tasks.mkdir(parents=True)
    (root / ".gitignore").write_text("/rsworkspace/target/\n")
    (workspace / "wit/world.wit").write_bytes(b"package fixture:provenance; world tool {}\n")
    (workspace / "source.rs").write_bytes(b"fn source() {}\n")
    (tasks / "component-fixture").write_bytes(b"#!/bin/sh\n")
    run(["git", "init", "-q"], root)
    run(["git", "add", "."], root)
    run([
        "git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
        "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null",
        "commit", "-qm", "fixture",
    ], root)
    revision = run(["git", "rev-parse", "HEAD"], root)
    binary = tmp / "trogonai-agent"
    (tmp / "outside.rs").write_bytes(b"fn outside() {}\n")
    artifacts = workspace / "target/components"
    artifacts.mkdir(parents=True)
    source = workspace / "source.rs"
    task_source = tasks / "component-fixture"
    wit = workspace / "wit/world.wit"
    baseline_source, baseline_task, baseline_wit = source.read_bytes(), task_source.read_bytes(), wit.read_bytes()
    names = sorted(expected_names)
    original = {name: ("fixture " + name).encode() for name in names}
    record = {
        "commit": revision,
        "dirty": False,
        "wit_sha256": digest((digest(baseline_wit) + "  wit/world.wit\n").encode()),
        "artifacts": {name: digest(data) for name, data in original.items()},
        "source_inputs": {
            "trogonai-workspace-read-tool.wasm": {"source.rs": digest(baseline_source)},
            "trogonai-durable-embed.wasm": {"source.rs": digest(baseline_source)},
            "trogonai-durable-bound-embed.wasm": {"source.rs": digest(baseline_source)},
            "trogonai-skills-embed.wasm": {"source.rs": digest(baseline_source)},
            "trogonai-hosted-acp.wasm": {"source.rs": digest(baseline_source)},
        },
    }
    cases = [
        *VALID, "symlink-product", "symlink-record",
        "replaced-artifact", "missing-artifact", "unexpected-product",
        "unexpected-test-fixture", "wit-digest-mismatch", "dirty-record",
        "revision-mismatch", "dirty-source", "untracked-source", "dirty-task-source",
        "source-input-mismatch", "source-input-outside-checkout", "absolute-source-input",
        "missing-manifest-entry", "unexpected-manifest-entry", "version-failure",
        "missing-durable-source-record", "missing-bound-source-record",
        "empty-bound-source-record", "bound-source-input-mismatch",
        "missing-skills-source-record", "skills-source-input-mismatch",
        "missing-hosted-source-record", "hosted-source-input-mismatch",
    ]
    outcomes = []
    for case in cases:
        binary.write_text('#!/bin/sh\n[ "$1" = --version ] || exit 2\nprintf "trogonai-agent fixture\\n"\n')
        binary.chmod(0o755)
        if case == "version-failure":
            binary.write_text("#!/bin/sh\nexit 7\n")
        (workspace / "untracked.rs").unlink(missing_ok=True)
        source.write_bytes(baseline_source)
        task_source.write_bytes(baseline_task)
        wit.write_bytes(baseline_wit)
        for path in artifacts.rglob("*.wasm"):
            path.unlink()
        for name, data in original.items():
            (artifacts / name).write_bytes(data)
        record_path = artifacts / "provenance.json"
        if record_path.is_symlink():
            record_path.unlink()
        changed = json.loads(json.dumps(record))
        if case == "valid-nested-fixture":
            (artifacts / "test-fixtures").mkdir(exist_ok=True)
            (artifacts / "test-fixtures/trogonai-tool-trap-fixture.wasm").write_bytes(b"test-only nested")
        if case == "valid-task-source":
            changed["source_inputs"]["trogonai-workspace-read-tool.wasm"][
                "../.config/mise/tasks/harness/component-fixture"
            ] = digest(baseline_task)
        if case == "symlink-product":
            outside = tmp / "outside.wasm"
            outside.write_bytes(original[names[0]])
            (artifacts / names[0]).unlink()
            (artifacts / names[0]).symlink_to(outside)
        if case == "replaced-artifact":
            (artifacts / names[0]).write_bytes(b"replacement")
        if case == "missing-artifact":
            (artifacts / names[0]).unlink()
        if case == "unexpected-product":
            (artifacts / "unexpected.wasm").write_bytes(b"unexpected")
        if case == "unexpected-test-fixture":
            (artifacts / "trogonai-tool-trap-fixture.wasm").write_bytes(b"test-only")
        if case == "wit-digest-mismatch":
            changed["wit_sha256"] = "0" * 64
        if case == "dirty-record":
            changed["dirty"] = True
        if case == "revision-mismatch":
            changed["commit"] = "0" * 40
        if case == "dirty-source":
            source.write_bytes(b"changed source\n")
        if case == "untracked-source":
            (workspace / "untracked.rs").write_bytes(b"new source\n")
        if case == "dirty-task-source":
            task_source.write_bytes(b"#!/bin/sh\nexit 0\n")
        if case == "source-input-mismatch":
            changed["source_inputs"]["trogonai-workspace-read-tool.wasm"]["source.rs"] = "0" * 64
        if case == "source-input-outside-checkout":
            changed["source_inputs"]["trogonai-workspace-read-tool.wasm"]["../../outside.rs"] = digest(
                (tmp / "outside.rs").read_bytes()
            )
        if case == "absolute-source-input":
            changed["source_inputs"]["trogonai-workspace-read-tool.wasm"][str(source)] = digest(baseline_source)
        if case == "missing-durable-source-record":
            del changed["source_inputs"]["trogonai-durable-embed.wasm"]
        if case == "missing-bound-source-record":
            del changed["source_inputs"]["trogonai-durable-bound-embed.wasm"]
        if case == "missing-skills-source-record":
            del changed["source_inputs"]["trogonai-skills-embed.wasm"]
        if case == "skills-source-input-mismatch":
            changed["source_inputs"]["trogonai-skills-embed.wasm"]["source.rs"] = "0" * 64
        if case == "missing-hosted-source-record":
            del changed["source_inputs"]["trogonai-hosted-acp.wasm"]
        if case == "hosted-source-input-mismatch":
            changed["source_inputs"]["trogonai-hosted-acp.wasm"]["source.rs"] = "0" * 64
        if case == "empty-bound-source-record":
            changed["source_inputs"]["trogonai-durable-bound-embed.wasm"] = {}
        if case == "bound-source-input-mismatch":
            changed["source_inputs"]["trogonai-durable-bound-embed.wasm"]["source.rs"] = "0" * 64
        if case == "missing-manifest-entry":
            del changed["artifacts"][names[0]]
        if case == "unexpected-manifest-entry":
            changed["artifacts"]["extra.wasm"] = "0" * 64
        record_path.write_text(json.dumps(changed))
        if case == "symlink-record":
            outside_record = tmp / "outside-record.json"
            outside_record.write_text(record_path.read_text())
            record_path.unlink()
            record_path.symlink_to(outside_record)
        # The task finds the checkout from git, not from a surrounding mise
        # run or Actions job.
        env = {
            key: value for key, value in os.environ.items()
            if key not in ("MISE_PROJECT_ROOT", "GITHUB_WORKSPACE", "TROGONAI_AGENT_VERIFIED_BINARY")
        }
        env["TROGONAI_AGENT_VERIFIED_PLATFORM"] = "fixture-native"
        if case in ("valid-binary", "version-failure"):
            env["TROGONAI_AGENT_VERIFIED_BINARY"] = str(binary)
        result = subprocess.run(["bash", str(TASK)], cwd=workspace, env=env, capture_output=True, text=True)
        if case in VALID and result.returncode == 0:
            lines = result.stdout.splitlines()
            receipt = json.loads(lines[-1])
            assert receipt["platform"] == "fixture-native"
            assert receipt["revision"] == revision
            assert receipt["verified"] is True
            expected = dict(record["artifacts"])
            if case == "valid-binary":
                assert lines[0] == "trogonai-agent fixture", "the binary's version check must execute"
                expected["trogonai-agent"] = digest(binary.read_bytes())
            assert receipt["artifacts"] == expected, receipt["artifacts"]
        outcomes.append({
            "case": case,
            "exit": result.returncode,
            "expected_exit_zero": case in VALID,
            "stdout": result.stdout,
            "stderr": result.stderr,
        })
    print(json.dumps({"actual_task": str(TASK), "outcomes": outcomes}, indent=2))
    passed = all((item["exit"] == 0) == item["expected_exit_zero"] for item in outcomes)
    raise SystemExit(0 if passed else 1)
