"""Reproduce a verifier's support request in a separate checkout without signing."""

import json
import re
from pathlib import Path
from tempfile import TemporaryDirectory

from repository_project import HEX, Project, digest, encode, read, require, unique


def _support_identity(project, claim):
    return {
        "project": project,
        "id": f"repo-support-{claim}",
        "kind": "check",
        "key": f"{claim}-check",
        "expected_version": 1,
        "correlation": claim,
        "cause": "support",
    }


def _request(repo, raw):
    request = json.loads(raw, object_pairs_hook=unique)
    require(
        isinstance(request, dict)
        and json.dumps(request, ensure_ascii=False, indent=2).encode() == raw
        and request.keys() == {"incarnation", "policy", "head", "actor", "role", "command"}
        and request["role"] == "verifier"
        and request["actor"] == "workflow-verifier"
        and type(request["head"]) is int
        and 0 < request["head"] < 2**64
        and isinstance(request["policy"], str)
        and HEX.fullmatch(request["policy"])
        and isinstance(request["incarnation"], str)
        and request["incarnation"].isprintable()
        and 0 < len(request["incarnation"].strip()) <= 128,
        "Expected an independent verifier request",
    )
    command = request["command"]
    require(isinstance(command, dict), "Expected a support command")
    claim = command.get("correlation")
    identity = {key: value for key, value in command.items() if key not in ("pins", "action")}
    require(
        isinstance(claim, str)
        and claim in repo.graph.checks
        and encode(identity) == encode(_support_identity(repo.project, claim)),
        "Expected a support decision for this Git revision",
    )
    pins = command.get("pins")
    require(
        isinstance(pins, list)
        and len(pins) == 1
        and isinstance(pins[0], dict)
        and isinstance(pins[0].get("generation"), str)
        and re.fullmatch("[a-f0-9]{32}", pins[0]["generation"]),
        "Expected a single submitted evidence pin",
    )
    require(isinstance(command.get("action"), dict), "Missing support action")
    return request


def recheck(repo: Project, path: Path, expected: str) -> dict:
    require(repo.profile == "checks", "Use the checks profile to reproduce support")
    raw = read(path, 256 << 10)
    require(digest(raw) == expected, "Review request differs from the supplied digest")
    try:
        request = _request(repo, raw)
    except RecursionError:
        raise ValueError("Invalid review request structure") from None
    command = request["command"]
    claim = command["correlation"]
    # Even a single support decision binds the report for the entire commit.
    with TemporaryDirectory(dir=repo.state) as folder:
        report = repo.collect(Path(folder))
        manifest = digest(encode(report))
        row = next(item for item in report["checks"] if item["id"] == claim)
        packet = read(Path(folder) / "evidence" / row["digest"])
    support = {
        "receipt": row["digest"],
        "artifact": manifest,
        "manifest": manifest,
        "method": row["method"],
        "inventory": row["inventory"],
        "controls": row["controls"],
    }
    pin = {"generation": command["pins"][0]["generation"], "digest": digest(packet), "length": len(packet)}
    reproduced = {
        **_support_identity(repo.project, claim),
        "pins": [pin],
        "action": {"proof": {"revision": 1, "action": {"record_support": support}}},
    }
    require(
        encode(command) == encode(reproduced),
        "Fresh evidence does not match this support request. Check the revision, tools and controls",
    )
    require(read(path, 256 << 10) == raw, "The review request changed during verification")
    repo.clean()
    return {
        "stage": "reproduced",
        "commit": repo.commit,
        "tree": repo.tree,
        "project": repo.project,
        "claim": claim,
        "request_digest": expected,
        "report_digest": manifest,
        "checks": report["checks"],
        "scope": "Evidence only. Confirm the policy and live journal separately before signing.",
    }
