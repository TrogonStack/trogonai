"""Local review log. The caller supplies trusted role keys and a reliable clock."""

import hashlib
import json
import re
import sqlite3
import subprocess
import tempfile
from contextlib import closing
from pathlib import Path

from .atlas import manifest
from .model import generate, label, require, unique


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode() + b"\n"


def digest(value):
    return hashlib.sha256(value).hexdigest()


def verify(trust, role, body, signature):
    require(trust is not None, "Supply a trusted directory of role public keys")
    path = Path(trust) / (role + ".pem")
    key = subprocess.run(
        ["openssl", "pkey", "-pubin", "-in", path, "-outform", "DER"],
        capture_output=True,
        check=True,
        timeout=10,
    ).stdout
    require(
        len(key) == 44 and key.startswith(bytes.fromhex("302a300506032b6570032100")),
        "Expected an Ed25519 role key",
    )
    with tempfile.TemporaryDirectory() as folder:
        packet, sig = Path(folder) / "statement", Path(folder) / "sig"
        packet.write_bytes(canonical(body))
        sig.write_bytes(signature)
        result = subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-verify",
                "-pubin",
                "-keyform",
                "DER",
                "-inkey",
                "/dev/stdin",
                "-rawin",
                "-in",
                packet,
                "-sigfile",
                sig,
            ],
            input=key,
            capture_output=True,
            check=False,
            timeout=10,
        )
        require(result.returncode == 0, "Invalid or stale decision signature")
    return digest(key)


def initial(profile):
    rows = generate(profile)["scenarios"]
    return {
        name: {
            "id": name,
            "role": role,
            "question": question,
            "status": "we don't know",
            "scenarios": [row["id"] for row in rows if row["when"] in scope],
        }
        for name, role, scope, question in profile["questions"]
    }


def advance(queue, body, signature, trust, now, scenarios):
    kind, name = body["action"], body["id"]
    fields = {"profile", "previous", "action", "id", "version"}
    if kind == "flag":
        require(
            body.keys() == fields | {"scenario", "question", "role"}
            and signature is None
            and body["scenario"] in scenarios
            and label(body["question"])
            and body["role"] in ("domain", "administrator")
            and name == "flag-" + digest(canonical({k: body[k] for k in ("scenario", "question", "role")}))
            and name not in queue,
            "Invalid or duplicate scenario flag",
        )
        queue[name] = {
            "id": name,
            "role": body["role"],
            "question": body["question"],
            "scenarios": [body["scenario"]],
            "status": "we don't know",
        }
        return
    if kind == "opt-out":
        case = body["scenario"]
        require(
            body.keys() == fields | {"scenario", "findings", "rationale", "until"}
            and case in scenarios
            and name == "opt-out-" + case
            and label(body["rationale"])
            and type(body["until"]) is int
            and body["until"] > 0
            and re.fullmatch("[a-f0-9]{64}", body["findings"]),
            "Invalid opt-out",
        )
        actor = verify(trust, "administrator", body, signature)
        queue[name] = {
            "id": name,
            "role": "administrator",
            "status": "pending review",
            "scenarios": [case],
            "question": f"Exclude the missing proof for {case} as unproved?",
            "findings": body["findings"],
            "rationale": body["rationale"],
            "until": body["until"],
            "author": actor,
        }
        return
    item = queue[name]
    if kind == "answer":
        require("findings" not in item, "An opt-out cannot be answered as policy")
        require(
            body.keys() == fields | {"answer", "rationale", "until"}
            and label(body["answer"])
            and label(body["rationale"])
            and type(body["until"]) is int
            and body["until"] > 0,
            "Invalid answer",
        )
        actor = verify(trust, item["role"], body, signature)
        item.pop("reviewer", None)
        item.update(
            answer=body["answer"],
            rationale=body["rationale"],
            until=body["until"],
            author=actor,
            status="pending review",
        )
    elif kind == "approve":
        require(body.keys() == fields and item["status"] == "pending review", "Expected pending answer")
        reviewer = verify(trust, "reviewer", body, signature)
        require(reviewer != item["author"], "Independent review required")
        item.update(
            reviewer=reviewer, status="opted-out (unproved)" if "findings" in item else "approved locally"
        )
    else:
        raise ValueError("Invalid action")
    if item["until"] <= now:
        item["status"] = "expired"


def eligible(findings, revision, scenarios):
    if findings is None:
        return {}, None
    require(
        isinstance(findings, dict)
        and findings.keys() == {"profile", "receipt", "scenarios"}
        and findings["profile"] == revision
        and re.fullmatch("[a-f0-9]{64}", findings["receipt"])
        and isinstance(findings["scenarios"], dict)
        and findings["scenarios"].keys() == scenarios
        and set(findings["scenarios"].values())
        <= {"missing-proof", "violation", "verified", "unknown", "evidenced"},
        "Invalid current findings",
    )
    return findings["scenarios"], digest(canonical(findings))


def review(path, profile, now, *, trust=None, action=None, signature=None, findings=None):
    """Return the current queue or the exact statement to sign before a guarded write."""
    scenarios = {row["id"] for row in generate(profile)["scenarios"]}
    revision = digest(canonical(profile) + manifest(profile))
    statuses, report_digest = eligible(findings, revision, scenarios)
    queue = initial(profile)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        db.execute(
            "CREATE TABLE IF NOT EXISTS history (seq INTEGER PRIMARY KEY, "
            "revision TEXT NOT NULL, statement BLOB NOT NULL, signature BLOB)"
        )
        previous = revision
        for raw, sig in db.execute(
            "SELECT statement, signature FROM history WHERE revision=? ORDER BY seq", (revision,)
        ):
            body = json.loads(raw, object_pairs_hook=unique)
            require(
                body["version"] == 1
                and canonical(body) == raw
                and body["profile"] == revision
                and body["previous"] == previous,
                "Invalid decision chain",
            )
            advance(queue, body, sig, trust, 0, scenarios)
            previous = digest(raw + (sig or b""))
        for item in queue.values():
            if "findings" in item and (
                item["findings"] != report_digest or statuses.get(item["scenarios"][0]) != "missing-proof"
            ):
                item["status"] = "recheck required"
            elif "until" in item and item["until"] <= now:
                item["status"] = "expired"
        if action:
            body = dict(action, previous=previous, profile=revision, version=1)
            if action["action"] == "flag":
                body["id"] = "flag-" + digest(
                    canonical({k: body[k] for k in ("scenario", "question", "role")})
                )
            else:
                if body["action"] in ("answer", "opt-out"):
                    require(type(body["until"]) is int and body["until"] > now, "Decision has expired")
                    require(label(body["rationale"]), "Provide a rationale")
                    if body["action"] == "opt-out":
                        require(
                            statuses.get(body["scenario"]) == "missing-proof",
                            "Only an explicitly missing proof is eligible",
                        )
                        body.update(id="opt-out-" + body["scenario"], findings=report_digest)
                    else:
                        require(
                            label(body["answer"]) and "findings" not in queue[body["id"]],
                            "Provide an answer for a policy question",
                        )
                else:
                    require(
                        action["action"] == "approve" and queue[body["id"]]["status"] == "pending review",
                        "A current answer is required",
                    )
                if signature is None:
                    return canonical(body)
            advance(queue, body, signature, trust, now, scenarios)
            raw = canonical(body)
            db.execute(
                "INSERT INTO history (revision, statement, signature) VALUES (?, ?, ?)",
                (revision, raw, signature),
            )
            previous = digest(raw + (signature or b""))
    held = {
        case
        for issue in queue.values()
        if issue["status"] not in ("approved locally", "opted-out (unproved)")
        for case in issue["scenarios"]
    }
    held.update(case for case, value in statuses.items() if value == "violation")
    return {
        "profile": revision,
        "head": previous,
        "issues": list(queue.values()),
        "held": sorted(held),
        "scope": "Local policy decisions only. Recheck the model and implementation after every change.",
        "atlas_approval": "none",
        "release_authorized": False,
    }
