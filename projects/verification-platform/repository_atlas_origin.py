"""Associate declared requirements with authenticated supported Atlas scenario origins."""

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

import repository_requirements
from repository_project import Project, digest, read, require, unique

HERE = Path(__file__).resolve().parent
WORKER = HERE / "integrations/inspect_atlas_origin.py"
FILES = {"atlas.json": 4_000_000, "issuer.pem": 4096, "verification.json": 64 << 10}
SCENARIOS = ("removed", "paused")
INSPECTOR_FILES = (
    "repository_atlas_origin.py",
    "integrations/inspect_atlas_origin.py",
    "integrations/design.py",
    "integrations/local.py",
)
SCOPE = (
    "Authenticated origin for the supported Scheduler Resume contract only. "
    "The owner verification record is retained input, not a fresh native Atlas checker run. "
    "Scenario association is declared, not a reviewed decision or an implementation proof. "
    "Inspector source hashes and tool version identify inputs, not checker correctness. "
    "This inspection grants no approval, publication or release authority."
)


def _packet(folder):
    require(folder.is_dir() and folder.resolve() == folder, "Use an original, unlinked Atlas design directory")
    files = {}
    for name, limit in FILES.items():
        path = folder / name
        require(path.resolve() == path, f"Use an original, unlinked {name}")
        raw = read(path, limit)
        require(0 < len(raw) <= limit, f"Missing or invalid {name}")
        if name.endswith(".json"):
            require(isinstance(json.loads(raw, object_pairs_hook=unique), dict), f"Expected an object in {name}")
        else:
            require(
                re.fullmatch(
                    rb"-----BEGIN PUBLIC KEY-----\r?\n(?:[A-Za-z0-9+/=]+\r?\n)+-----END PUBLIC KEY-----\r?\n?",
                    raw,
                ),
                "Supply only the issuer's SPKI public key",
            )
        files[name] = raw
    return files


def _inspector_inputs():
    return {"projects/verification-platform/" + name: digest(read(HERE / name, 128 << 10)) for name in INSPECTOR_FILES}


def _inspect(snapshot, project, expected_issuer):
    env = {name: os.environ[name] for name in ("PATH", "TMPDIR") if name in os.environ}
    env.update(MISE_AUTO_INSTALL="0", MISE_EXEC_AUTO_INSTALL="0", MISE_OFFLINE="1")
    try:
        result = subprocess.run(
            [sys.executable, "-IB", str(WORKER), str(snapshot), project, expected_issuer],
            cwd=HERE,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            check=False,
            timeout=120,
        )
    except subprocess.TimeoutExpired:
        raise ValueError("Atlas design inspection did not complete") from None
    require(result.returncode != 4, "Atlas inspection tool unavailable: openssl")
    require(result.returncode != 3, "Atlas issuer does not match the supplied digest")
    require(result.returncode == 0, "Unsupported or invalid retained Atlas design packet")
    try:
        checked = json.loads(result.stdout, object_pairs_hook=unique)
    except (ValueError, UnicodeError):
        raise ValueError("Invalid Atlas inspection response") from None
    require(
        isinstance(checked, dict)
        and checked.keys() == {"design_ref", "issuer_digest", "openssl_version"}
        and checked["issuer_digest"] == expected_issuer
        and isinstance(checked["openssl_version"], str)
        and checked["openssl_version"].isprintable()
        and 1 <= len(checked["openssl_version"].encode()) <= 512
        and isinstance(checked["design_ref"], str)
        and re.fullmatch(r"sha256:[0-9a-f]{64}", checked["design_ref"]),
        "Invalid Atlas inspection response",
    )
    return checked


def describe(repo: Project, directory: Path, expected_issuer: str, requirement: str, scenario: str) -> dict:
    require(
        isinstance(expected_issuer, str) and re.fullmatch(r"[0-9a-f]{64}", expected_issuer),
        "Supply the independently obtained lowercase issuer digest",
    )
    require(scenario in SCENARIOS, "Select the supported removed or paused Scheduler scenario")
    requirements = repository_requirements.describe(repo, requirement)
    (rule,) = requirements["requirements"]
    originals = _packet(directory)
    inspector = _inspector_inputs()
    with tempfile.TemporaryDirectory(prefix="atlas-origin-") as temporary:
        snapshot = Path(temporary).resolve()
        for name, raw in originals.items():
            (snapshot / name).write_bytes(raw)
        checked = _inspect(snapshot, repo.name, expected_issuer)
        require(_packet(snapshot) == originals, "Atlas inspection snapshot changed")
    require(_packet(directory) == originals, "Atlas design packet changed during inspection")
    require(_inspector_inputs() == inspector, "Atlas inspector inputs changed during inspection")
    repo.clean()
    return {
        "schema": 1,
        "stage": "atlas-origin",
        "project": repo.name,
        "commit": repo.commit,
        "tree": repo.tree,
        "config": repo.config,
        "manifest": requirements["manifest"],
        "requirement": {"id": rule["id"], "status": "unproved"},
        "inspector": {
            "inputs": inspector,
            "openssl_version": checked["openssl_version"],
            "correctness": "trusted-not-proved",
        },
        "origin": {
            **{key: checked[key] for key in ("design_ref", "issuer_digest")},
            "format": "trogonatlas.attested-model.v2",
            "artifacts": {name: digest(raw) for name, raw in originals.items()},
            "event_model": {"namespace": "scheduler", "slug": "resume-schedule-model", "version": "1"},
            "command_slice": {"namespace": "scheduler", "slug": "resume", "version": "1"},
            "scenario": scenario,
            "authenticity": "authenticated",
            "trust": "provided-issuer-pin",
            "owner_verification": "retained-record",
            "native_checker_execution": "not-executed",
        },
        "approval": "not-established",
        "requirement_binding": "declared-only",
        "source_correspondence": "unproved",
        "mathematical_verification": False,
        "scope": SCOPE,
    }


def show(report):
    origin = report["origin"]
    print("Requirement", report["requirement"]["id"], report["requirement"]["status"])
    print("Tree", report["tree"])
    print("Configuration", report["config"])
    print("Manifest", report["manifest"]["path"], report["manifest"]["sha256"])
    print("Design", origin["design_ref"])
    print("Issuer", origin["issuer_digest"], "(provided independent pin)")
    print("Authenticity", origin["authenticity"])
    for name in ("event_model", "command_slice"):
        value = origin[name]
        print(name.replace("_", " ").capitalize(), f"{value['namespace']}/{value['slug']}@{value['version']}")
    print("Scenario", origin["scenario"])
    for name, key in origin["artifacts"].items():
        print("Artifact", name, key)
    for name, key in report["inspector"]["inputs"].items():
        print("Inspector input", name, key)
    print("OpenSSL", report["inspector"]["openssl_version"])
    print("Inspector correctness", report["inspector"]["correctness"])
    print("Owner verification", origin["owner_verification"])
    print("Native checker execution", origin["native_checker_execution"])
    print("Approval", report["approval"])
    print("Requirement binding", report["requirement_binding"])
    print("Source correspondence", report["source_correspondence"])
    print("Mathematical verification", report["mathematical_verification"])
