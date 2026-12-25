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
MAX_SNAPSHOT_INPUT = 4 << 20
MAX_SNAPSHOT_TOTAL = 8 << 20
ENTITY_KINDS = frozenset("""
EVENT COMMAND READ_MODEL PROCESSOR UI PERSONA SWIMLANE COMMAND_SLICE READ_MODEL_SLICE
AUTOMATION_SLICE STORYBOARD EVENT_MODEL COMPONENT EXTERNAL_SYSTEM TRACKER BOUNDED_CONTEXT
DOMAIN SUBDOMAIN SCHEMA PROJECT SCREEN TERM AMBIGUITY UI_SLICE SERVICE_LEVEL_INDICATOR
SERVICE_LEVEL_OBJECTIVE ALERT_POLICY ALERT_NOTIFICATION_TARGET TYPE_LIBRARY CHANNEL
DATA_STORE SPECIFICATION DATA_PRODUCT TEAM PERSON DECISION DOCUMENT DESIGN_GRAPH
SYSTEM_GROUP ENUMERATION
""".split())


def _scope(analyze, check_storage_keys, full_snapshot=False):
    key_scope = (
        "Exported entry keys match the owner's canonical storage codec. "
        "The whole stored snapshot ID was not recomputed. "
        if check_storage_keys else
        "Entry keys remain opaque and the whole snapshot ID was not recomputed. "
    )
    if full_snapshot:
        key_scope = (
            "Exported and supplied full catalog-entity view entry keys match the owner's canonical storage codec. "
            "The supplied full catalog-entity view's semantic body hashes reconstruct the issuer-attested CURRENT snapshot ID. "
            "Operational and revision rows, etags, transport and durability are outside this match. "
            "Live database state and history were not verified. "
        )
    analysis_scope = (
        "Native model and scenario analysis ran on the exported closure with builtin types only. "
        "It does not establish full server RPC parity or prove the original Rust implementation. "
        if analyze else
        "No native model analysis or implementation proof was executed. "
    )
    return (
        "The native Decision and scenario occur in issuer-authenticated manifest text. "
        "Their kind, identity and owner-derived semantic content hash match the bundle snapshot entries. "
        "That hash excludes server-owned system metadata and does not establish byte equality. "
        + key_scope + "Their requirement association is declared only. " + analysis_scope
        + "This inspection grants no approval or release authority."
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


def _snapshot_requested(check_storage_keys, snapshot, snapshot_manifests):
    require(
        (snapshot is None) == (snapshot_manifests is None),
        "Supply both --snapshot and --snapshot-manifests or neither",
    )
    if snapshot is not None:
        require(check_storage_keys is True, "Full snapshot inputs require explicit --check-storage-keys")
        require(
            isinstance(snapshot, Path) and isinstance(snapshot_manifests, Path),
            "Supply explicit full snapshot input paths",
        )
    return snapshot is not None


def _inspect(inspector, bundle, issuer, *, analyze=False, check_storage_keys=False,
             snapshot=None, snapshot_manifests=None):
    require(
        type(analyze) is bool and type(check_storage_keys) is bool,
        "Native analysis and storage-key checks require explicit boolean selections",
    )
    full_snapshot = _snapshot_requested(check_storage_keys, snapshot, snapshot_manifests)
    arguments = [str(inspector), "--bundle", str(bundle), "--trusted-key", str(issuer)]
    if analyze:
        arguments.append("--analyze")
    if check_storage_keys:
        arguments.append("--check-storage-keys")
    if full_snapshot:
        arguments.extend(("--snapshot", str(snapshot), "--snapshot-manifests", str(snapshot_manifests)))
    try:
        result = json.loads(
            _run(arguments),
            object_pairs_hook=unique,
        )
    except (ValueError, UnicodeError):
        raise ValueError("Invalid or unsuccessful native Atlas inspection response") from None
    expected = {
        "schema": 4 if check_storage_keys else 3 if analyze else 2, "owner_revision": OWNER_REVISION, "input_kind": "trusted-native-bundle",
        "authenticity": "authenticated", "approval": "none", "source_correspondence": "unproved",
        "mathematical_verification": False, "snapshot_entry_correspondence": "checked",
        "snapshot_identity_correspondence": "checked" if full_snapshot else "not-checked",
        "storage_key_correspondence": "checked" if check_storage_keys else "not-checked",
    }
    fields = {*expected, "owner_verification", "scope", "state", "sources", "snapshot_entries"}
    if analyze:
        fields.add("native_analysis")
    if check_storage_keys:
        fields.add("storage_keys")
    if full_snapshot:
        fields.add("snapshot_verification")
    require(
        isinstance(result, dict) and result.keys() == fields,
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
    _snapshot_entries(result)
    if check_storage_keys:
        _storage_keys(result)
    if full_snapshot:
        _snapshot_verification(result)
    if analyze:
        _analysis(result)
    return result


def _entity_reference(entity):
    require(isinstance(entity, dict) and len(entity) == 1, "Invalid native snapshot entity")
    name, value = next(iter(entity.items()))
    require(isinstance(name, str), "Invalid native snapshot entity kind")
    kind = re.sub(r"(?<!^)(?=[A-Z])", "_", name).upper()
    parts = kind.lower().split("_")
    canonical_name = parts[0] + "".join(part.capitalize() for part in parts[1:])
    require(
        kind in ENTITY_KINDS and name == canonical_name,
        "Unsupported native snapshot entity kind",
    )
    require(isinstance(value, dict), "Invalid native snapshot entity")
    native_id = value.get("id")
    require(
        isinstance(native_id, dict) and native_id.keys() == {"namespace", "slug", "version"}
        and all(isinstance(part, str) and part for part in native_id.values()),
        "Invalid native snapshot entity identity",
    )
    require(
        re.fullmatch(r"[1-9][0-9]{0,19}", native_id["version"])
        and int(native_id["version"]) <= (1 << 64) - 1,
        "Invalid native snapshot entity identity",
    )
    return {"kind": "ENTITY_KIND_" + kind, "id": native_id}


def _snapshot_entries(checked):
    rows = checked["snapshot_entries"]
    positions = [
        (source["role"], index, entity)
        for source in checked["sources"]
        for index, entity in enumerate(source["entities"])
    ]
    require(
        isinstance(rows, list) and len(rows) == len(positions),
        "Snapshot correspondence must map exactly one entry to each native entity",
    )
    keys, identities = set(), set()
    for row, (role, index, entity) in zip(rows, positions):
        require(
            isinstance(row, dict)
            and row.keys() == {"source_role", "entity_index", "entry", "entity_content_hash"}
            and row["source_role"] == role and type(row["entity_index"]) is int
            and row["entity_index"] == index,
            "Invalid native snapshot correspondence position",
        )
        entry = row["entry"]
        reference = _entity_reference(entity)
        require(
            isinstance(entry, dict)
            and entry.keys() in ({"entity", "contentHash"}, {"key", "entity", "contentHash"})
            and entry["entity"] == reference,
            "Native snapshot correspondence does not match the entity kind and identity",
        )
        key = entry.get("key", "")
        require(isinstance(key, str), "Invalid native snapshot entry key")
        require(
            isinstance(row["entity_content_hash"], str)
            and re.fullmatch(r"[0-9a-f]{64}", row["entity_content_hash"])
            and entry["contentHash"] == row["entity_content_hash"],
            "Native snapshot correspondence content hashes do not match",
        )
        native_id = reference["id"]
        identity_key = (reference["kind"], native_id["namespace"], native_id["slug"], native_id["version"])
        require(
            key not in keys and identity_key not in identities,
            "Snapshot correspondence must map exactly one entry to each unique native entity",
        )
        keys.add(key)
        identities.add(identity_key)


def _selected_snapshot_entry(checked, kind, native_id):
    reference = _entity_reference({kind: {"id": native_id}})
    matches = [row for row in checked["snapshot_entries"] if row["entry"]["entity"] == reference]
    require(len(matches) == 1, "Select exactly one native snapshot correspondence entry")
    return matches[0]


def _storage_keys(checked):
    keys = checked["storage_keys"]
    require(
        isinstance(keys, dict) and keys.keys() == {"execution", "input_scope", "entries_examined", "subjects"}
        and keys["execution"] == "executed" and keys["input_scope"] == "exported-entries-only"
        and type(keys["entries_examined"]) is int
        and keys["entries_examined"] == len(checked["snapshot_entries"])
        and isinstance(keys["subjects"], list) and len(keys["subjects"]) == keys["entries_examined"],
        "Invalid native storage-key correspondence response",
    )
    for subject, row in zip(keys["subjects"], checked["snapshot_entries"]):
        require(
            isinstance(subject, dict)
            and subject.keys() == {"source_role", "entity_index", "key", "canonical_key", "entity"}
            and subject["source_role"] == row["source_role"] and type(subject["entity_index"]) is int
            and subject["entity_index"] == row["entity_index"]
            and subject["entity"] == row["entry"]["entity"]
            and isinstance(subject["key"], str) and subject["key"] == row["entry"].get("key", "")
            and isinstance(subject["canonical_key"], str) and subject["canonical_key"] == subject["key"],
            "Native storage-key correspondence does not match the exported entry",
        )


def _selected_storage_key(checked, kind, native_id):
    reference = _entity_reference({kind: {"id": native_id}})
    matches = [subject for subject in checked["storage_keys"]["subjects"] if subject["entity"] == reference]
    require(len(matches) == 1, "Select exactly one native storage-key correspondence subject")
    return matches[0]


def _snapshot_reference(reference):
    require(
        isinstance(reference, dict) and reference.keys() == {"kind", "id"}
        and isinstance(reference["kind"], str) and reference["kind"].startswith("ENTITY_KIND_"),
        "Invalid full snapshot entity reference",
    )
    parts = reference["kind"].removeprefix("ENTITY_KIND_").lower().split("_")
    name = parts[0] + "".join(part.capitalize() for part in parts[1:])
    require(
        reference == _entity_reference({name: {"id": reference["id"]}}),
        "Invalid full snapshot entity reference",
    )


def _snapshot_verification(checked):
    record = checked["snapshot_verification"]
    expected = {
        "execution": "executed", "input_scope": "supplied-current-full-view",
        "full_body_correspondence": "checked", "closure_subset_correspondence": "checked",
        "signed_root_correspondence": "matched", "input_provenance": "supplied-not-attested",
        "live_database": "not-checked", "history": "not-checked", "system_metadata": "excluded-by-owner",
    }
    require(
        isinstance(record, dict)
        and record.keys() == {*expected, "response", "response_sha256", "manifests_sha256", "body_subjects"}
        and all(record[key] == value for key, value in expected.items())
        and all(isinstance(record[key], str) and re.fullmatch(r"[0-9a-f]{64}", record[key])
                for key in ("response_sha256", "manifests_sha256")),
        "Invalid full snapshot verification response",
    )
    response = record["response"]
    require(
        isinstance(response, dict)
        and {"snapshotId", "scope", "identityVersion"} <= response.keys()
        and response.keys() <= {"snapshotId", "entityCount", "truncated", "entries", "scope", "identityVersion"}
        and type(response["identityVersion"]) is int and response["identityVersion"] == 2
        and response.get("truncated", False) is False,
        "Invalid or incomplete owner full snapshot response",
    )
    state, scope = checked["state"], checked["scope"]
    lens, reader = scope.get("lens"), response["scope"]
    require(
        state.get("mode") == "MODE_CURRENT"
        and isinstance(lens, dict) and lens.get("unrestricted") is True and lens.get("namespaces", []) == []
        and isinstance(reader, dict) and reader.keys() <= {"owner", "namespaces", "branch"}
        and reader.get("owner", "") == "" and reader.get("namespaces", []) == []
        and isinstance(reader.get("branch", ""), str) and isinstance(scope.get("branch", ""), str)
        and reader.get("branch", "") == scope.get("branch", ""),
        "Full snapshot verification requires a matching CURRENT unrestricted global scope",
    )
    require(
        isinstance(response["snapshotId"], str) and re.fullmatch(r"[0-9a-f]{64}", response["snapshotId"])
        and response["snapshotId"] == state.get("snapshotId"),
        "Full snapshot identity does not match the signed state",
    )
    entries, subjects = response.get("entries", []), record["body_subjects"]
    count = response.get("entityCount", 0)
    require(
        type(count) is int and 0 <= count <= 1024
        and type(state.get("snapshotEntityCount", 0)) is int and state.get("snapshotEntityCount", 0) == count
        and isinstance(entries, list) and isinstance(subjects, list) and count == len(entries) == len(subjects),
        "Full snapshot counts do not match the supplied bodies and signed state",
    )
    indexed, identities, previous = {}, set(), None
    for entry in entries:
        require(
            isinstance(entry, dict) and entry.keys() in ({"entity", "contentHash"}, {"key", "entity", "contentHash"})
            and isinstance(entry.get("key", ""), str)
            and isinstance(entry["contentHash"], str) and re.fullmatch(r"[0-9a-f]{64}", entry["contentHash"]),
            "Invalid full snapshot entry",
        )
        _snapshot_reference(entry["entity"])
        key, reference = entry.get("key", ""), entry["entity"]
        native_id = reference["id"]
        native_identity = (reference["kind"], native_id["namespace"], native_id["slug"], native_id["version"])
        require(
            (previous is None or previous < key) and native_identity not in identities,
            "Full snapshot entries must have unique sorted keys and identities",
        )
        previous = key
        identities.add(native_identity)
        indexed[key] = entry
    used = set()
    for index, subject in enumerate(subjects):
        require(
            isinstance(subject, dict) and subject.keys() == {"entity_index", "entry", "canonical_key", "entity_content_hash"}
            and type(subject["entity_index"]) is int and subject["entity_index"] == index
            and isinstance(subject["entry"], dict) and isinstance(subject["entry"].get("key", ""), str),
            "Invalid full snapshot body correspondence position",
        )
        key = subject["entry"].get("key", "")
        require(
            key not in used and key in indexed and subject["entry"] == indexed[key]
            and isinstance(subject["canonical_key"], str) and subject["canonical_key"] == key
            and subject["entity_content_hash"] == indexed[key]["contentHash"],
            "Full snapshot body receipts do not match the owner entries",
        )
        used.add(key)
    require(used == indexed.keys(), "Full snapshot bodies do not cover every owner entry")
    for row in checked["snapshot_entries"]:
        entry = row["entry"]
        require(
            indexed.get(entry.get("key", "")) == entry,
            "The exported closure is not an exact subset of the full snapshot",
        )


def _selected_snapshot_body(checked, kind, native_id):
    reference = _entity_reference({kind: {"id": native_id}})
    matches = [subject for subject in checked["snapshot_verification"]["body_subjects"]
               if subject["entry"]["entity"] == reference]
    require(len(matches) == 1, "Select exactly one full snapshot body subject")
    return matches[0]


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


def _analysis(checked):
    analysis = checked["native_analysis"]
    expected = {
        "execution": "executed", "input_scope": "exported-closure-only", "type_bindings": "builtin-only",
        "full_rpc_parity": False, "mathematical_verification": False,
    }
    require(
        isinstance(analysis, dict) and analysis.keys() == {*expected, "model", "verdict", "suites"}
        and all(type(analysis[key]) is type(value) and analysis[key] == value for key, value in expected.items()),
        "Invalid native Atlas analysis response",
    )
    model_id = checked["scope"].get("eventModelId")
    require(analysis["model"] == model_id, "Native analysis model does not match the authenticated scope")
    model, _ = _select(checked["sources"], "eventModel", model_id)
    lens = checked["scope"].get("lens")
    require(
        isinstance(lens, dict) and lens.get("unrestricted") is True and lens.get("namespaces", []) == [],
        "Native analysis requires an unrestricted model scope",
    )
    members = model.get("members", [])
    require(isinstance(members, list) and all(isinstance(member, dict) for member in members), "Invalid native model members")
    scenario_subjects = []
    for source in checked["sources"]:
        for entity in source["entities"]:
            name, value = next(iter(entity.items()))
            reference = _entity_reference(entity)
            if (name not in ("commandSlice", "readModelSlice", "automationSlice")
                    or reference["id"]["namespace"] != model_id["namespace"] or reference not in members):
                continue
            scenarios = value.get("scenarios", [])
            require(
                isinstance(scenarios, list)
                and all(isinstance(item, dict) and isinstance(item.get("id", ""), str) for item in scenarios),
                "Invalid native analysis scenario subjects",
            )
            scenario_subjects.append({**reference, "scenario_ids": [item.get("id", "") for item in scenarios]})
    expected_subjects = [
        [{"kind": "ENTITY_KIND_EVENT_MODEL", "id": model_id, "scenario_ids": []}], scenario_subjects,
    ]
    suites = analysis["suites"]
    require(isinstance(suites, list) and len(suites) == 2, "Invalid native analysis suites")
    for suite, suite_id, subjects in zip(suites, ("model-and-strategic", "model-local-scenarios"), expected_subjects):
        require(
            isinstance(suite, dict) and suite.keys() == {"id", "subjects_examined", "subjects", "findings"}
            and suite["id"] == suite_id and type(suite["subjects_examined"]) is int
            and suite["subjects_examined"] == len(subjects) and suite["subjects"] == subjects,
            "Native analysis subjects do not match the exported model and scenarios",
        )
        require(isinstance(suite["findings"], list), "Invalid native analysis findings")
        for finding in suite["findings"]:
            _finding(finding)
    verdict = "findings" if any(suite["findings"] for suite in suites) else "no-findings"
    require(analysis["verdict"] == verdict, "Native analysis verdict does not match its retained findings")


def _finding(finding):
    text_fields = {"code", "message", "subjectField", "ruleTitle", "ruleCategory"}
    severities = {"SEVERITY_UNSPECIFIED", "SEVERITY_INFO", "SEVERITY_WARNING", "SEVERITY_ERROR"}
    require(
        isinstance(finding, dict)
        and finding.keys() <= text_fields | {"severity", "subject", "ruleDefaultSeverity", "evidence", "acknowledged"}
        and all(isinstance(finding[key], str) for key in finding.keys() & text_fields)
        and all(isinstance(finding[key], str) and finding[key] in severities
                for key in finding.keys() & {"severity", "ruleDefaultSeverity"})
        and ("subject" not in finding or isinstance(finding["subject"], dict))
        and ("evidence" not in finding or isinstance(finding["evidence"], list)
             and all(isinstance(value, dict) for value in finding["evidence"]))
        and ("acknowledged" not in finding or type(finding["acknowledged"]) is bool),
        "Invalid native analysis finding",
    )


def _names_slice(subject, slice_id):
    if not isinstance(subject, dict) or not isinstance(subject.get("subject"), dict):
        return False
    return subject["subject"].get("entity") == {"kind": "ENTITY_KIND_COMMAND_SLICE", "id": slice_id}


def describe(repo: Project, inspector: Path, bundle: Path, issuer: Path, issuer_digest: str,
             requirement: str, model: str, decision: str, command_slice: str, scenario: str, *,
             analyze=False, check_storage_keys=False, snapshot=None, snapshot_manifests=None) -> dict:
    require(
        type(analyze) is bool and type(check_storage_keys) is bool,
        "Native analysis and storage-key checks require explicit boolean selections",
    )
    full_snapshot = _snapshot_requested(check_storage_keys, snapshot, snapshot_manifests)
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
    if full_snapshot:
        _, response_bytes = _file(snapshot, MAX_SNAPSHOT_INPUT, "full snapshot response")
        _, manifests_bytes = _file(snapshot_manifests, MAX_SNAPSHOT_INPUT, "full snapshot manifests")
        require(
            len(bundle_bytes) + len(response_bytes) + len(manifests_bytes) <= MAX_SNAPSHOT_TOTAL,
            "Bundle and full snapshot inputs exceed the combined size limit",
        )
    require(
        re.fullmatch(
            rb"-----BEGIN PUBLIC KEY-----\r?\n(?:[A-Za-z0-9+/=]+\r?\n)+-----END PUBLIC KEY-----\r?\n?",
            issuer_bytes,
        ),
        "Supply only the issuer's SPKI public key",
    )
    with tempfile.TemporaryDirectory(prefix="atlas-native-origin-") as temporary:
        retained = Path(temporary).resolve()
        retained_bundle, retained_issuer = retained / "bundle.json", retained / "issuer.pem"
        retained_bundle.write_bytes(bundle_bytes)
        retained_issuer.write_bytes(issuer_bytes)
        retained_response = retained / "snapshot.json" if full_snapshot else None
        retained_manifests = retained / "snapshot-manifests.yaml" if full_snapshot else None
        if full_snapshot:
            retained_response.write_bytes(response_bytes)
            retained_manifests.write_bytes(manifests_bytes)
        public_der = _run(["openssl", "pkey", "-pubin", "-in", str(retained_issuer), "-outform", "DER"], 10)
        require(digest(public_der) == issuer_digest, "Atlas issuer does not match the supplied digest")
        openssl_version = _run(["openssl", "version"], 10).decode().strip()
        require(
            0 < len(openssl_version.encode()) <= 512 and openssl_version.isprintable(),
            "Invalid OpenSSL version response",
        )
        checked = _inspect(
            executable, retained_bundle, retained_issuer,
            analyze=analyze, check_storage_keys=check_storage_keys,
            snapshot=retained_response, snapshot_manifests=retained_manifests,
        )
        if full_snapshot:
            require(
                checked["snapshot_verification"]["response_sha256"] == digest(response_bytes)
                and checked["snapshot_verification"]["manifests_sha256"] == digest(manifests_bytes),
                "Full snapshot verification does not match the supplied input bytes",
            )
            require(
                _file(retained_response, MAX_SNAPSHOT_INPUT, "full snapshot response")[1] == response_bytes
                and _file(retained_manifests, MAX_SNAPSHOT_INPUT, "full snapshot manifests")[1] == manifests_bytes,
                "Full snapshot inspection inputs changed",
            )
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
    if full_snapshot:
        require(
            _file(snapshot, MAX_SNAPSHOT_INPUT, "full snapshot response")[1] == response_bytes
            and _file(snapshot_manifests, MAX_SNAPSHOT_INPUT, "full snapshot manifests")[1] == manifests_bytes,
            "Full snapshot input changed during inspection",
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
    if analyze:
        covered = [
            subject for subject in checked["native_analysis"]["suites"][1]["subjects"]
            if subject["kind"] == "ENTITY_KIND_COMMAND_SLICE" and subject["id"] == slice_id
        ]
        require(
            len(covered) == 1 and covered[0]["scenario_ids"].count(scenario) == 1,
            "Native analysis did not examine the selected CommandSlice and local scenario",
        )
    repo.clean()
    report = {
        "schema": 4 if check_storage_keys else 3 if analyze else 2, "stage": "atlas-native-origin", "project": repo.name,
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
            "text_membership": "issuer-attested", "snapshot_entry_correspondence": "checked",
            "snapshot_identity_correspondence": "checked" if full_snapshot else "not-checked",
            "storage_key_correspondence": "checked" if check_storage_keys else "not-checked",
            "decision_snapshot_entry": _selected_snapshot_entry(checked, "decision", decision_id),
            "command_slice_snapshot_entry": _selected_snapshot_entry(checked, "commandSlice", slice_id),
            "native_verification_execution": "executed", "native_model_analysis": "executed" if analyze else "not-executed",
        },
        "approval": "not-established", "requirement_binding": "declared-only",
        "source_correspondence": "unproved", "mathematical_verification": False,
        "scope": _scope(analyze, check_storage_keys, full_snapshot),
    }
    if analyze:
        report["origin"]["native_analysis"] = checked["native_analysis"]
    if check_storage_keys:
        report["origin"]["storage_keys"] = checked["storage_keys"]
        report["origin"]["decision_storage_key"] = _selected_storage_key(checked, "decision", decision_id)
        report["origin"]["command_slice_storage_key"] = _selected_storage_key(checked, "commandSlice", slice_id)
    if full_snapshot:
        report["origin"]["snapshot_verification"] = checked["snapshot_verification"]
        report["origin"]["decision_full_snapshot_body"] = _selected_snapshot_body(checked, "decision", decision_id)
        report["origin"]["command_slice_full_snapshot_body"] = _selected_snapshot_body(checked, "commandSlice", slice_id)
    return report


def show(report):
    print("Requirement", report["requirement"]["id"], report["requirement"]["status"])
    print("Native origin", json.dumps(report["origin"], sort_keys=True))
    print("Inspector", json.dumps(report["inspector"], sort_keys=True))
    for key in ("approval", "requirement_binding", "source_correspondence", "mathematical_verification"):
        print(key.replace("_", " ").capitalize(), report[key])
