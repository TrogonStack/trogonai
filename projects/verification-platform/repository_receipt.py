"""Confirm an exported checks receipt against the current reviewed release."""

from pathlib import Path

from repository_project import HEX, Project, encode, read, require


def export(release: dict) -> bytes:
    return encode(release) + b"\n"


def compare(repo: Project, receipt_path: Path, current: dict) -> dict:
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
    return {
        "stage": "verified",
        "commit": repo.commit,
        "position": position,
        "head": head,
        "guarantees": guarantees,
    }
