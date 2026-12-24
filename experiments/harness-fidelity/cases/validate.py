#!/usr/bin/env python3
"""Validate unique IDs, finding coverage and fixture integrity for harness-fidelity cases."""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
INVENTORY = ROOT / "inventory.json"
FINDINGS = ROOT / "findings.json"
SCOPE = ROOT / "scope.json"
FIXTURES = ROOT / "fixtures"
FREEHAND_SHA = "67a968330f376e5b3791e2778caf27cd908c5781"
PI_SHA = "7cf495dd7a90b837afe3ca5eaf35180f561e4b8f"
REQUIRED_CASES = (
    "fh.bash.description.required",
    "pi.edit.edits-array",
    "pi.prompt.cwd",
    "fh.opening.cwd-named",
    "fh.history.status-line",
    "pi.history.compaction-before-call",
    "fh.recovery.transcript-restore",
    "pi.recovery.overflow-once",
)
REQUIRED_RUN_FIELDS = (
    "case_id",
    "style",
    "reference_sha",
    "invocation",
    "model",
    "effective_settings",
    "host_limits",
    "time",
    "trust",
    "cwd",
    "home",
    "reply_script",
    "initial_filesystem",
    "restore",
    "driver",
)
SPECIALIZED_EMPTY = frozenset(
    {
        "fh.bash.parallel-serial",
        "fh.history.notes",
        "fh.history.fallback-compaction",
        "fh.history.overflow-retry",
        "fh.loop.max-turns",
        "fh.loop.empty-and-cutoff",
        "fh.recovery.transcript-restore",
        "fh.loop.tool-pair-repair",
        "fh.history.image-rejection",
        "pi.tools.parallel",
        "pi.history.compaction-before-call",
        "pi.recovery.overflow-once",
        "pi.history.summary-shape",
        "pi.request.tokens-and-cache",
    }
)
BANNED = ("sk-", "BEGIN PRIVATE KEY", "OPENAI_API_KEY=")


class ValidationError(Exception):
    pass


def load(path: Path) -> object:
    if not path.is_file():
        raise ValidationError(f"missing {path}")
    return json.loads(path.read_text(encoding="utf-8"))


def tree_digest(root: Path) -> str:
    hasher = hashlib.sha256()
    files = sorted(path for path in root.rglob("*") if path.is_file())
    for path in files:
        rel = path.relative_to(root).as_posix()
        hasher.update(rel.encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(hashlib.sha256(path.read_bytes()).hexdigest().encode("ascii"))
        hasher.update(b"\n")
    return hasher.hexdigest()


def unique(ids: list[str], label: str) -> None:
    if len(ids) != len(set(ids)):
        raise ValidationError(f"duplicate {label} ids")


def validate() -> None:
    inventory = load(INVENTORY)
    findings = load(FINDINGS)
    scope = load(SCOPE)
    index = load(FIXTURES / "index.json")
    if inventory.get("schema_id") != "harness-fidelity.cases.v1":
        raise ValidationError("inventory schema_id mismatch")
    pins = inventory["pins"]
    if pins["freehand"]["sha"] != FREEHAND_SHA or pins["pi"]["sha"] != PI_SHA:
        raise ValidationError("pinned source SHA mismatch")
    cases = inventory["cases"]
    finding_rows = findings["findings"]
    unique([case["id"] for case in cases], "case")
    unique([finding["id"] for finding in finding_rows], "finding")
    unique([row["id"] for row in scope["decisions"]], "scope")
    case_ids = {case["id"] for case in cases}
    finding_ids = {finding["id"] for finding in finding_rows}
    scope_ids = {row["id"] for row in scope["decisions"]}
    missing_required = [
        case_id for case_id in REQUIRED_CASES if case_id not in case_ids
    ]
    if missing_required:
        raise ValidationError(f"missing required cases: {missing_required}")
    mapped = {row["finding_id"]: row for row in inventory["finding_map"]}
    if set(mapped) != finding_ids:
        raise ValidationError("finding_map does not cover every finding exactly")
    for finding_id, row in mapped.items():
        case_refs = row.get("case_ids") or []
        scope_ref = row.get("scope_decision")
        if not case_refs and not scope_ref:
            raise ValidationError(f"{finding_id} has no case or scope decision")
        for case_id in case_refs:
            if case_id not in case_ids:
                raise ValidationError(f"{finding_id} maps to unknown case {case_id}")
        if scope_ref and scope_ref not in scope_ids:
            raise ValidationError(f"{finding_id} maps to unknown scope {scope_ref}")
    fixtures = index["fixtures"]
    for case in cases:
        if case.get("expectation_kind") != "source_derived":
            raise ValidationError(f"{case['id']} is not source-derived")
        if case.get("runtime_evidence") != "unmeasured":
            raise ValidationError(f"{case['id']} claims runtime evidence")
        if case.get("wording_policy") != "structural_only_until_TODO-023":
            raise ValidationError(f"{case['id']} missing wording policy")
        for field in (
            "preconditions",
            "expected",
            "sources",
            "example",
            "finding_ids",
            "criticality",
        ):
            if not case.get(field):
                raise ValidationError(f"{case['id']} missing {field}")
        pre = case["preconditions"]
        for field in ("protocol", "invocation", "freehand_home", "pi_agent_dir"):
            if field not in pre:
                raise ValidationError(f"{case['id']} missing precondition {field}")
        for finding_id in case["finding_ids"]:
            if finding_id not in finding_ids:
                raise ValidationError(
                    f"{case['id']} references unknown finding {finding_id}"
                )
        fixture_id = case["fixture_id"]
        if fixture_id not in fixtures:
            raise ValidationError(f"{case['id']} missing fixture {fixture_id}")
        fixture_dir = FIXTURES / fixture_id
        run = load(fixture_dir / "run.json")
        digest = load(fixture_dir / "digest.json")
        for field in REQUIRED_RUN_FIELDS:
            if field not in run:
                raise ValidationError(f"{fixture_id} run record missing {field}")
        driver = run["driver"]
        if (
            driver.get("runtime_evidence") != "unmeasured"
            or driver.get("missing_evidence") != "unmeasured"
        ):
            raise ValidationError(f"{fixture_id} driver claims runtime evidence")
        if (
            not driver.get("preconditions")
            or not driver.get("restore_steps")
            or not driver.get("apply")
        ):
            raise ValidationError(f"{fixture_id} driver is incomplete")
        if bool(run["reply_script"]) != bool(driver.get("synthetic_client")):
            raise ValidationError(f"{fixture_id} script and synthetic_client disagree")
        if not run["reply_script"]:
            if (
                case["id"] not in SPECIALIZED_EMPTY
                or driver.get("kind") != "specialized"
            ):
                raise ValidationError(
                    f"{fixture_id} empty script is not a specialized driver"
                )
        elif driver.get("kind") != "synthetic_replay":
            raise ValidationError(
                f"{fixture_id} nonempty script is not a synthetic replay"
            )
        if run["case_id"] != case["id"]:
            raise ValidationError(f"{fixture_id} run case_id mismatch")
        if run["restore"] != "replace workspace and home from tree/":
            raise ValidationError(f"{fixture_id} restore rule mismatch")
        tree = fixture_dir / "tree"
        if not tree.is_dir():
            raise ValidationError(f"{fixture_id} missing tree/")
        actual = tree_digest(tree)
        if (
            actual != digest["tree_sha256"]
            or actual != run["initial_filesystem"]["digest"]
        ):
            raise ValidationError(f"{fixture_id} digest mismatch")
        if fixtures[fixture_id]["digest"] != actual:
            raise ValidationError(f"{fixture_id} index digest mismatch")
        expected_sha = FREEHAND_SHA if case["style"] == "freehand" else PI_SHA
        if run["reference_sha"] != expected_sha:
            raise ValidationError(f"{fixture_id} reference SHA mismatch")
    scan_roots = [INVENTORY, FINDINGS, SCOPE, FIXTURES]
    for root in scan_roots:
        paths = (
            [root]
            if root.is_file()
            else [path for path in root.rglob("*") if path.is_file()]
        )
        for path in paths:
            text = path.read_text(encoding="utf-8", errors="replace")
            for token in BANNED:
                if token in text:
                    raise ValidationError(f"{path} contains banned token")


def main() -> int:
    try:
        validate()
    except ValidationError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
