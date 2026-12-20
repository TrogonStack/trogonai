"""Associate requirements with native identities in an authenticated Atlas bundle."""

import hashlib
import json
import os
import re
import stat
import subprocess
import tempfile
from pathlib import Path

import evidence
import repository_requirements
from repository_project import Project, digest, require, unique

OWNER_REVISION = "1b65d3f694d4d68b4152a72921da60752d1e6aed"
MAX_BUNDLE = 4 << 20
MAX_INSPECTOR = 512 << 20
SCOPE = (
    "The native Decision and scenario occur in issuer-authenticated manifest text. "
    "Their requirement association is declared only. Snapshot entry correspondence "
    "is not independently checked. No native model analysis or implementation proof "
    "was executed. This inspection grants no approval or release authority."
)


def identity(value):
    match = re.fullmatch(
        r"([A-Za-z0-9][A-Za-z0-9._-]{0,127})/([A-Za-z0-9][A-Za-z0-9._-]{0,127})@([1-9][0-9]{0,19})",
        value,
    )
    require(match is not None, "Supply an exact native identity as namespace/slug@positive-version")
    namespace, slug, version = match.groups()
    require(int(version) <= (1 << 64) - 1, "Native identity version exceeds uint64")
    return {"namespace": namespace, "slug": slug, "version": version}


def _file(path, limit, label, *, executable=False):
    try:
        require(not path.is_symlink(), f"Use a regular {label} file")
        resolved = path.resolve(strict=True)
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open(resolved, flags), "rb") as stream:
            before = os.fstat(stream.fileno())
            require(stat.S_ISREG(before.st_mode) and 0 < before.st_size <= limit, f"Invalid or oversized {label}")
            require(not executable or os.access(resolved, os.X_OK), "Native inspector is not executable")
            result = hashlib.sha256() if executable else bytearray()
            count = 0
            while chunk := stream.read(min(1 << 20, limit + 1 - count)):
                count += len(chunk)
                require(count <= limit, f"Invalid or oversized {label}")
                if executable:
                    result.update(chunk)
                else:
                    result.extend(chunk)
            after = os.fstat(stream.fileno())
            require(
                count == before.st_size
                and (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns)
                == (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns),
                f"The {label} changed during inspection",
            )
            require(
                not path.is_symlink() and path.resolve(strict=True) == resolved
                and os.path.samestat(before, resolved.stat()),
                f"The {label} changed during inspection",
            )
        return resolved, result.hexdigest() if executable else bytes(result)
    except OSError:
        raise ValueError(f"Missing or invalid {label}") from None


def _environment():
    env = {name: os.environ[name] for name in ("PATH", "TMPDIR") if name in os.environ}
    env.update(MISE_AUTO_INSTALL="0", MISE_EXEC_AUTO_INSTALL="0", MISE_TASK_RUN_AUTO_INSTALL="0", MISE_OFFLINE="1")
    return env


def _run(argv, timeout=120):
    try:
        return evidence.run_bounded(argv, timeout, _environment())
    except (OSError, ValueError, subprocess.SubprocessError):
        raise ValueError("Native Atlas inspection failed or exceeded its execution bounds") from None


def _inspect(inspector, bundle, issuer):
    try:
        result = json.loads(
            _run([str(inspector), "--bundle", str(bundle), "--trusted-key", str(issuer)]),
            object_pairs_hook=unique,
        )
    except (ValueError, UnicodeError):
        raise ValueError("Invalid or unsuccessful native Atlas inspection response") from None
    expected = {
        "schema": 1, "owner_revision": OWNER_REVISION, "input_kind": "trusted-native-bundle",
        "authenticity": "authenticated", "approval": "none", "source_correspondence": "unproved",
        "mathematical_verification": False, "snapshot_entry_correspondence": "not-checked",
    }
    require(
        isinstance(result, dict)
        and result.keys() == {*expected, "owner_verification", "scope", "state", "sources"},
        "Invalid native Atlas inspection response",
    )
    require(
        all(type(result[key]) is type(value) and result[key] == value for key, value in expected.items()),
        "Invalid native Atlas inspection response",
    )
    require(
        all(isinstance(result[key], dict) for key in ("owner_verification", "scope", "state")),
        "Invalid native Atlas owner verification response",
    )
    verification = result["owner_verification"]
    require(
        verification.keys() == {
            "bundle_digest", "complete", "incomplete_reasons", "unresolved", "authenticity", "signing_key_id",
        }
        and verification["authenticity"] == "authenticated"
        and verification["complete"] is True
        and verification["incomplete_reasons"] == [] and verification["unresolved"] == []
        and all(isinstance(verification[key], str) and re.fullmatch(r"[0-9a-f]{64}", verification[key])
                for key in ("bundle_digest", "signing_key_id")),
        "Incomplete or invalid native Atlas owner verification",
    )
    sources = result["sources"]
    require(isinstance(sources, list) and len(sources) == 2, "Invalid native Atlas signed sources")
    for source, role in zip(sources, ("primary", "external")):
        require(
            isinstance(source, dict) and source.keys() == {"role", "sha256", "entities"}
            and source["role"] == role,
            "Invalid native Atlas signed source role",
        )
        require(
            isinstance(source["sha256"], str) and re.fullmatch(r"[0-9a-f]{64}", source["sha256"]),
            "Invalid native Atlas signed source digest",
        )
        require(
            isinstance(source["entities"], list)
            and all(isinstance(entity, dict) and len(entity) == 1 for entity in source["entities"]),
            "Invalid native Atlas typed entities",
        )
    return result


def _select(sources, kind, expected):
    found = []
    for source in sources:
        for entity in source["entities"]:
            if kind in entity:
                value = entity[kind]
                require(isinstance(value, dict), "Invalid selected native Atlas entity")
                if value.get("id") == expected:
                    found.append((value, {key: source[key] for key in ("role", "sha256")}))
    require(len(found) == 1, "Select exactly one native " + kind + " identity across the signed sources")
    return found[0]


def _names_slice(subject, slice_id):
    if not isinstance(subject, dict) or not isinstance(subject.get("subject"), dict):
        return False
    return subject["subject"].get("entity") == {"kind": "ENTITY_KIND_COMMAND_SLICE", "id": slice_id}


def describe(repo: Project, inspector: Path, bundle: Path, issuer: Path, issuer_digest: str,
             requirement: str, model: str, decision: str, command_slice: str, scenario: str) -> dict:
    require(
        isinstance(issuer_digest, str) and re.fullmatch(r"[0-9a-f]{64}", issuer_digest),
        "Supply the independently obtained lowercase issuer digest",
    )
    model_id, decision_id, slice_id = map(identity, (model, decision, command_slice))
    require(
        isinstance(scenario, str) and 0 < len(scenario.encode()) <= 256 and scenario.isprintable(),
        "Supply an exact local scenario ID",
    )
    requirements = repository_requirements.describe(repo, requirement)
    (rule,) = requirements["requirements"]
    executable, executable_digest = _file(inspector, MAX_INSPECTOR, "native inspector", executable=True)
    _, bundle_bytes = _file(bundle, MAX_BUNDLE, "native bundle")
    _, issuer_bytes = _file(issuer, 4096, "issuer public key")
    require(
        re.fullmatch(
            rb"-----BEGIN PUBLIC KEY-----\r?\n(?:[A-Za-z0-9+/=]+\r?\n)+-----END PUBLIC KEY-----\r?\n?",
            issuer_bytes,
        ),
        "Supply only the issuer's SPKI public key",
    )
    with tempfile.TemporaryDirectory(prefix="atlas-native-origin-") as temporary:
        snapshot = Path(temporary).resolve()
        retained_bundle, retained_issuer = snapshot / "bundle.json", snapshot / "issuer.pem"
        retained_bundle.write_bytes(bundle_bytes)
        retained_issuer.write_bytes(issuer_bytes)
        public_der = _run(["openssl", "pkey", "-pubin", "-in", str(retained_issuer), "-outform", "DER"], 10)
        require(digest(public_der) == issuer_digest, "Atlas issuer does not match the supplied digest")
        openssl_version = _run(["openssl", "version"], 10).decode().strip()
        require(
            0 < len(openssl_version.encode()) <= 512 and openssl_version.isprintable(),
            "Invalid OpenSSL version response",
        )
        checked = _inspect(executable, retained_bundle, retained_issuer)
        require(
            _file(retained_bundle, MAX_BUNDLE, "native bundle")[1] == bundle_bytes
            and _file(retained_issuer, 4096, "issuer public key")[1] == issuer_bytes,
            "Native Atlas inspection snapshot changed",
        )
    require(
        _file(inspector, MAX_INSPECTOR, "native inspector", executable=True) == (executable, executable_digest),
        "Native Atlas inspector changed during inspection",
    )
    require(
        _file(bundle, MAX_BUNDLE, "native bundle")[1] == bundle_bytes
        and _file(issuer, 4096, "issuer public key")[1] == issuer_bytes,
        "Native Atlas input changed during inspection",
    )
    require(
        checked["scope"].get("eventModelId") == model_id,
        "Expected model does not match the authenticated native scope",
    )
    selected_decision, decision_source = _select(checked["sources"], "decision", decision_id)
    selected_slice, slice_source = _select(checked["sources"], "commandSlice", slice_id)
    subjects = selected_decision.get("subjects", [])
    require(isinstance(subjects, list), "Invalid native Decision subjects")
    require(
        any(_names_slice(subject, slice_id) for subject in subjects),
        "Native Decision does not name the selected CommandSlice subject",
    )
    scenarios = selected_slice.get("scenarios", [])
    require(
        isinstance(scenarios, list) and all(isinstance(value, dict) for value in scenarios),
        "Invalid native CommandSlice scenarios",
    )
    matches = [value for value in scenarios if value.get("id") == scenario]
    require(len(matches) == 1, "Select exactly one local scenario within the selected native CommandSlice")
    repo.clean()
    return {
        "schema": 1, "stage": "atlas-native-origin", "project": repo.name,
        "commit": repo.commit, "tree": repo.tree, "config": repo.config, "manifest": requirements["manifest"],
        "requirement": {"id": rule["id"], "status": "unproved"},
        "inspector": {
            "sha256": executable_digest, "owner_revision": OWNER_REVISION,
            "openssl_version": openssl_version, "correctness": "trusted-not-proved",
        },
        "origin": {
            "bundle_sha256": digest(bundle_bytes), "issuer_digest": issuer_digest,
            "authenticity": "authenticated", "trust": "provided-issuer-pin",
            "owner_verification": checked["owner_verification"], "scope": checked["scope"], "state": checked["state"],
            "event_model": model_id, "command_slice": slice_id, "decision": selected_decision,
            "scenario": matches[0], "decision_source": decision_source, "scenario_source": slice_source,
            "sources": [{key: source[key] for key in ("role", "sha256")} for source in checked["sources"]],
            "text_membership": "issuer-attested", "snapshot_entry_correspondence": "not-checked",
            "native_verification_execution": "executed", "native_model_analysis": "not-executed",
        },
        "approval": "not-established", "requirement_binding": "declared-only",
        "source_correspondence": "unproved", "mathematical_verification": False, "scope": SCOPE,
    }


def show(report):
    print("Requirement", report["requirement"]["id"], report["requirement"]["status"])
    print("Native origin", json.dumps(report["origin"], sort_keys=True))
    print("Inspector", json.dumps(report["inspector"], sort_keys=True))
    for key in ("approval", "requirement_binding", "source_correspondence", "mathematical_verification"):
        print(key.replace("_", " ").capitalize(), report[key])
