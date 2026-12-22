"""Confirm an exported checks receipt against the current reviewed release."""

from pathlib import Path

import repository_requirements
from repository_project import HEX, Project, encode, read, require


def export(release: dict) -> bytes:
    return encode(release) + b"\n"


def compare(repo: Project, receipt_path: Path, current: dict, *, requirements=False) -> dict:
    require(repo.profile == "checks", "Receipt confirmation requires the checks profile")
    require(
        isinstance(current, dict)
        and current.keys()
        == {
            "stage",
            "scope",
            "project",
            "commit",
            "tree",
            "position",
            "head",
            "incarnation",
            "policy",
            "guarantees",
            "report",
        }
        and current["stage"] == "complete"
        and current["scope"] == "published-guarantees"
        and current["project"] == repo.project
        and current["commit"] == repo.commit
        and current["tree"] == repo.tree,
        "Current release does not cover this project and revision",
    )
    head, position = current["head"], current["position"]
    require(
        type(head) is int
        and type(position) is int
        and 0 < position <= head
        and isinstance(current["incarnation"], str)
        and current["incarnation"].strip()
        and isinstance(current["policy"], str)
        and HEX.fullmatch(current["policy"]),
        "Invalid live journal identity or position",
    )
    guarantees, report = current["guarantees"], current["report"]
    claims = [check["id"] for check in repo.checks]
    require(
        claims
        and isinstance(guarantees, dict)
        and guarantees.keys() == set(claims)
        and all(isinstance(value, str) and HEX.fullmatch(value) for value in guarantees.values()),
        "Missing or invalid published guarantee",
    )
    require(
        isinstance(report, dict)
        and type(report.get("schema")) is int
        and report["schema"] == 1
        and report.get("commit") == repo.commit
        and report.get("tree") == repo.tree
        and report.get("config") == repo.config
        and isinstance(report.get("checks"), list)
        and all(isinstance(row, dict) for row in report["checks"])
        and [row.get("id") for row in report["checks"]] == claims,
        "Current report does not cover this check inventory",
    )
    # Never decode the supplied file. Only the exact canonical export can match,
    # including nested field types, unique keys and one final line feed.
    require(
        read(receipt_path, 4 << 20) == export(current),
        "Receipt differs from the current release. Recheck the commit and journal head",
    )
    result = {
        "stage": "verified",
        "commit": repo.commit,
        "position": position,
        "head": head,
        "guarantees": guarantees,
    }
    if requirements:
        result["trace"] = _trace(repo, report, guarantees)
    return result


def _trace(repo: Project, report: dict, guarantees: dict) -> dict:
    declared = repository_requirements.describe(repo, None, submission=True)
    require(
        declared["source"] == "submit"
        and declared["project"] == repo.name
        and all(declared[key] == report[key] for key in ("commit", "tree", "config")),
        "Requirements belong to a different submission",
    )
    published = {row["id"]: row for row in report["checks"]}
    fields = ("id", "method", "objective", "inventory", "controls", "digest")
    rules = []
    for rule in declared["requirements"]:
        checks = []
        for check in rule["checks"]:
            name = check["id"]
            require(
                check["status"] == "retained"
                and name in guarantees
                and published[name] == {key: check.get(key) for key in fields},
                "Requirement check differs from the published submission",
            )
            checks.append(
                {
                    "id": name,
                    "method": check["method"],
                    "digest": check["digest"],
                    "publication": guarantees[name],
                }
            )
        rules.append({"id": rule["id"], "gaps": rule["gaps"], "status": "unproved", "checks": checks})
    return {
        "source": declared["source"],
        "manifest": declared["manifest"],
        "requirements": rules,
        "guarantee": "unproved",
        "mathematical_verification": False,
        "source_correspondence": "unproved",
    }


def show_trace(trace: dict):
    print("Manifest", trace["manifest"]["path"], trace["manifest"]["sha256"])
    for rule in trace["requirements"]:
        print("Requirement", rule["id"], rule["status"])
        for gap in rule["gaps"]:
            print("  Gap", gap)
        for check in rule["checks"]:
            print("  Check", check["id"], check["method"])
            print("    Evidence", check["digest"])
            print("    Publication", check["publication"])
    print("Source correspondence", trace["source_correspondence"])
    print("Mathematical verification", trace["mathematical_verification"])
