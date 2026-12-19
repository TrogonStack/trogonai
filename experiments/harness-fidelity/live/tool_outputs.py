"""Check run-dependent Bash fields without changing the exact output metric."""

import hashlib
import json
import re
import sys
from pathlib import Path

from observations import RECOVERY, recovery_bytes, session_facts
from observe import BASE

sys.path.insert(0, str(BASE / "comparator"))
from diff import first_diff

FOOTER = re.compile(r"(?:^|\n)\[exit -?[0-9]+, ((?:0|[1-9][0-9]*)\.[0-9])s\]\Z")
RECOVERY_CASES = {"fh.bash.output-recovery", "pi.bash.tail-recovery"}
SESSION_CASES = {"fh.bash.login-shell", "pi.bash.session-env"}


def outputs(requests):
    return [
        [
            item
            for item in request["body"].get("input", [])
            if item.get("type") == "function_call_output"
        ]
        for request in requests
    ]


def environment(row, text, evidence):
    lines = text.removesuffix("\n").split("\n")
    if not text.endswith("\n") or "\r" in text or len(lines) != 8:
        raise ValueError
    env = dict(line.split("=", 1) for line in lines)
    if len(env) != len(lines):
        raise ValueError
    evidence["environment_order"] = list(env)
    evidence["session_path"] = env.pop("PI_SESSION_FILE")
    evidence["session_id"] = env.pop("PI_SESSION_ID")
    if row.get("shell_session") != {
        "path": evidence["session_path"],
        "id": evidence["session_id"],
    }:
        raise ValueError
    return env


def bash(row, text, index, evidence):
    case = row["case_id"]
    if case in SESSION_CASES:
        if not all(session_facts(row, text).values()):
            raise ValueError
        if case == "pi.bash.session-env":
            return environment(row, text, evidence)
        path = text.partition("\n")[0]
        if row.get("shell_session") != {"path": path}:
            raise ValueError
        evidence["session_path"] = path
        text = text[len(path) :]

    if case in RECOVERY_CASES:
        # Check the digest of the file independently captured in this run.
        (marker,) = RECOVERY.finditer(text)
        path = Path(marker[1])
        if not path.is_absolute() or ".." in path.parts:
            raise ValueError
        digest = hashlib.sha256(recovery_bytes(case)).hexdigest()
        if row["session_recovery"].get(marker[1]) != digest:
            raise ValueError
        evidence["recovery_path"] = marker[1]
        text = text[: marker.start(1)] + text[marker.end(1) :]

    # Timeouts and argument errors have no exit footer and stay exact.
    if case == "fh.bash.timeout-partial" or (
        case == "fh.bash.timeout.range" and text.startswith("bash: timeout_s ")
    ):
        return text
    if case.startswith("fh."):
        footer = FOOTER.search(text)
        if not footer:
            raise ValueError
        # This interval also includes transport and agent work. It gives
        # an upper bound, never an independent command runtime.
        ticks = int(footer[1].replace(".", ""))
        bound = row["exchange_elapsed_ns"][index]
        minimum = 10 if case == "fh.history.transcript-write" else 0
        if (
            type(bound) is not int
            or bound < 0
            or ticks < minimum
            or ticks * 100_000_000 > bound + 50_000_000
        ):
            raise ValueError
        evidence["elapsed"] = ticks
        return text[: footer.start(1)] + text[footer.end(1) :]
    return text


def checked_outputs(row, script):
    issued, seen, evidence = {}, {}, {}
    groups = outputs([event["payload"] for event in row["events"][::2]])
    if row["case_id"].startswith("fh."):
        bounds = row["exchange_elapsed_ns"]
        if not isinstance(bounds, list) or len(bounds) != len(groups) - 1:
            raise ValueError
    for index, (group, event, step) in enumerate(
        zip(groups, row["events"][1::2], script, strict=True)
    ):
        # Each request precedes its response. An imported historical output
        # has no authority to relax the comparison for a later call.
        ids = set()
        for n, item in enumerate(group):
            key = item["call_id"]
            if not isinstance(key, str) or not key or key in ids:
                raise ValueError
            ids.add(key)
            if key not in issued:
                continue
            if first_diff(seen.setdefault(key, item), item):
                raise ValueError
            name, issued_at = issued[key]
            if name == "bash":
                if not isinstance(item["output"], str):
                    raise ValueError
                fields = evidence.setdefault(key, {})
                value = bash(row, item["output"], issued_at, fields)
                group[n] = {**item, "output": value}

        calls = [
            c
            for c in event["payload"]["body"].get("output", [])
            if c["type"] == "function_call"
        ]
        planned = step.get("calls", [step] if step["type"] == "function_call" else [])
        for call, expected in zip(calls, planned, strict=True):
            key = call["call_id"]
            if (
                not isinstance(key, str)
                or not key
                or key in issued
                or call["name"] != expected["name"]
                or first_diff(json.loads(call["arguments"]), expected["arguments"])
            ):
                raise ValueError
            issued[key] = (call["name"], index)
    if not seen or seen.keys() != issued.keys():
        raise ValueError
    return groups, evidence


def output_diagnostics(reference, candidate, script):
    failed = {"verified": False, "differences": []}
    try:
        left, a = checked_outputs(reference, script)
        right, b = checked_outputs(candidate, script)
        if first_diff(left, right) or a.keys() != b.keys():
            return failed
        differences = set()
        for key, fields in a.items():
            if fields.keys() != b[key].keys():
                return failed
            for name, value in fields.items():
                other = b[key][name]
                if name == "elapsed" and abs(value - other) > 1:
                    return failed
                if value != other:
                    differences.add(name)
        return {"verified": True, "differences": sorted(differences)}
    except (KeyError, IndexError, TypeError, ValueError):
        return failed
