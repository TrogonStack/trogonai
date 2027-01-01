"""Supply frozen fixture inputs without running an agent or opening a server.

Immutable cases and launch inputs enter the guest. Reference events stay
with the observer for post-run comparison.
"""

import base64
import hashlib
import json
import sys
from pathlib import Path

BASE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BASE / "live"))
from candidate import model_output_limit
from compare_runs import requests
from controls import MODE, Controls, validate_controls
from observe import BUDGET_CASE, FIXTURE_USER, PINS, TASK, check_script, script_for
from variants import CONTINUE_TASK, RESUMES

REFERENCE_IMAGE = (
    "sha256:37b1a0d20113db206ce2d987cffb1a24b17711d581e326f7080d400335885db6"
)


def cases():
    specs = json.loads((BASE / "cases/openai-responses.json").read_bytes())["cases"]
    names = [s["case_id"] for s in specs if s["protocol"] == "openai-responses"]
    if len(names) != 51 or len(set(names)) != len(names):
        raise ValueError("expected the frozen 51-case inventory")
    return names


def reference(trial, case_id, root=None):
    """Read and audit one recorded upstream run, independent of preparation."""
    if trial not in range(1, 5) or case_id not in cases():
        raise ValueError("unknown trial or case")
    if root is None:
        roots = list((BASE.parents[1] / ".trogonai/misc").glob("fidelity.*/full"))
        if len(roots) != 1:
            raise ValueError(
                "supply the paired reference directory containing ref-1 to ref-4"
            )
        root = roots[0]
    path = Path(root) / f"ref-{trial}" / f"{case_id}.json"
    row = json.loads(path.read_bytes())
    if row.get("image") != REFERENCE_IMAGE or row.get("control_mode") != MODE:
        raise ValueError(f"{case_id}: unrecognized reference image or pairing")
    requests(case_id, row, "reference")
    return row


def _snapshot(source, tree, record):
    """Same tree digest as recorder.runner._restore_inputs, without disk writes."""
    if source.resolve() != source or not source.is_dir():
        raise ValueError("invalid fixture source")
    digest = hashlib.sha256()
    files, dirs = {}, {tree}
    for path in sorted(source.rglob("*")):
        rel = path.relative_to(source)
        if path.is_symlink() or rel.parts[0] not in ("home", "workspace"):
            raise ValueError("unexpected fixture entry")
        if path.is_dir():
            continue
        if not path.is_file() or path.stat().st_nlink != 1:
            raise ValueError("expected independent regular fixture files")
        raw = path.read_bytes()
        digest.update(rel.as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(raw).hexdigest().encode() + b"\n")
        files[str(tree / rel)] = base64.b64encode(raw).decode("ascii")
        dirs.update(tree / parent for parent in rel.parents)
    if record["initial_filesystem"] != {"root": "tree", "digest": digest.hexdigest()}:
        raise ValueError("fixture snapshot digest mismatch")
    return files, dirs


def prepare(case_id, reference_row):
    """Pack data for one guest. Never derive inputs from observed requests."""
    if case_id not in cases() or reference_row.get("case_id") != case_id:
        raise ValueError("case identity mismatch")
    if reference_row.get("control_mode") != MODE:
        raise ValueError(f"{case_id}: expected paired controls")
    validate_controls(reference_row)
    controls = Controls(reference_row["pair"], case_id)
    fixture, expected = pack(
        case_id,
        controls.root,
        controls.session_id,
        controls.recovery_name,
        controlled_shell=True,
    )
    if any(reference_row.get(k) != v for k, v in expected.items()):
        raise ValueError(f"{case_id}: reference and fixture inputs differ")
    return fixture


def pack(case_id, root, session_id, recovery_name, *, controlled_shell=False):
    """Build guest inputs and reference assertions solely from launch facts."""
    if case_id not in cases():
        raise ValueError("unknown case")
    fixture = BASE / "cases/fixtures" / case_id
    raw = (fixture / "run.json").read_bytes()
    record = json.loads(raw)
    if (
        record["case_id"] != case_id
        or record["reference_sha"] != PINS[case_id.split(".")[0]]
        or record["time"] != {"clock": "frozen", "fixed_utc": "2026-12-13T15:00:00Z"}
        or record["home"] != "/synthetic/home"
        or record["trust"] not in ("trusted", "untrusted")
    ):
        raise ValueError(f"{case_id}: inconsistent fixture inputs")
    tree = root / "tree"
    home, project = tree / "home", tree / "workspace"
    cwd = project / Path(record["cwd"]).relative_to("/synthetic/workspace")
    private = home / ".trogonai-agent/sessions" / session_id
    files, dirs = _snapshot(fixture / "tree", tree, record)
    if cwd not in dirs or home not in dirs:
        raise ValueError(f"{case_id}: invalid fixture directories")
    dirs.update([root, home / ".trogonai-agent", private.parent, private])

    replies = script_for(case_id, record)
    check_script(replies)
    expected = {
        "record_sha256": hashlib.sha256(raw).hexdigest(),
        "script_sha256": hashlib.sha256(
            json.dumps(replies, sort_keys=True).encode()
        ).hexdigest(),
        "fixture": record["initial_filesystem"]["digest"],
        "task": TASK,
        "fixture_user": FIXTURE_USER,
        "model": record["model"]["id"],
        "trust_input": record["trust"],
        "pin": record["reference_sha"],
        "cwd": str(cwd),
    }
    prompts, scripts, repeat = [TASK], [replies], 1
    if case_id in RESUMES:
        prompts.append(CONTINUE_TASK)
        scripts = [replies[:-1], replies[-1:]]
    elif case_id == BUDGET_CASE:
        # check_script verifies that all 1,000 calls are exactly the same.
        scripts, repeat = [replies[:1]], len(replies)
    model = record["model"]
    return {
        "case": case_id,
        "cwd": str(cwd),
        "project": str(project),
        "home": str(home),
        "private": str(private),
        "session_id": session_id,
        "recovery_name": recovery_name,
        "controlled_shell": controlled_shell,
        "date": record["time"]["fixed_utc"][:10],
        "os": "Linux 6.12.0",
        "arch": "aarch64",
        "trust": record["trust"],
        "files": files,
        "dirs": sorted(map(str, dirs)),
        "scripts": scripts,
        "repeat": repeat,
        "prompts": prompts,
        "model": {
            **model,
            "max_output_tokens": model_output_limit(model["context_window"]),
        },
    }, expected
