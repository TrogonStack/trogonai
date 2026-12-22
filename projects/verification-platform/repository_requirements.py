"""Trace declared requirements to committed source and retained check observations."""

import json
import re
from pathlib import Path

from repository_explain import _LIMIT as CHECK_SCOPE
from repository_explain import (
    RetainedEvidence,
    _summarize,
    retained,
    show_target,
    target,
)
from repository_project import Project, digest, git, read, require, unique

MANIFEST = Path(".config/trogon/requirements.json")
FIELDS = {"id", "given", "when", "then", "checks", "implementation", "assumptions", "unknowns"}
SCOPE = (
    "Advisory requirement traceability only. Check observations and declared source links do not "
    "prove implementation correspondence or authorize approval, publication or release."
)
CORRESPONDENCE = "unproved"
IDENTIFIER = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")
DECISION_SCOPE = "Domain answers are recorded declarations, not authenticated approval, waivers or proof."


def _text(value, limit=4096):
    return (
        isinstance(value, str)
        and value.isprintable()
        and value.strip() == value
        and 1 <= len(value.encode()) <= limit
    )


def _list(value, label, empty=False):
    require(
        isinstance(value, list)
        and (0 if empty else 1) <= len(value) <= 64
        and all(_text(item) for item in value)
        and len(set(value)) == len(value),
        f"{label}: use distinct nonempty one-line strings",
    )


def _path(value):
    return (
        isinstance(value, str)
        and 1 <= len(value) <= 256
        and all(
            re.fullmatch(r"[A-Za-z0-9_.-]+", part)
            and part not in (".", "..")
            and part.lower() != ".git"
            and not part.startswith("-")
            for part in value.split("/")
        )
    )


def _blob(repo, name, limit):
    entries = git(repo.root, "ls-tree", "-z", repo.commit, "--", name).split(b"\0")
    require(len(entries) == 2 and entries[-1] == b"", f"{name}: expected a committed regular file")
    header, actual = entries[0].split(b"\t", 1)
    mode, kind, oid = header.split()
    require(
        actual == name.encode() and mode in (b"100644", b"100755") and kind == b"blob",
        f"{name}: expected a committed regular file without links",
    )
    size = int(git(repo.root, "cat-file", "-s", oid.decode()))
    require(size <= limit, f"{name}: input exceeds the supported size")
    return git(repo.root, "cat-file", "blob", oid.decode())


def _decision_records(records):
    require(isinstance(records, list) and len(records) <= 64, "Define at most 64 decision records")
    decisions = {}
    for record in records:
        require(isinstance(record, dict), "Expected a decision record")
        state = record.get("state")
        require(state in ("open", "answered"), "Expected an open or answered decision")
        fields = {"id", "question", "state", "responsible"}
        if state == "answered":
            fields |= {"answer", "rationale"}
        require(record.keys() == fields, "Invalid decision record fields")
        name = record["id"]
        require(
            isinstance(name, str) and IDENTIFIER.fullmatch(name) and name not in decisions,
            "Invalid or repeated decision id",
        )
        require(_text(record["question"]), f"{name}: supply a one-line decision question")
        responsible = record["responsible"]
        require(
            _text(responsible, 256) or state == "open" and responsible is None,
            f"{name}: supply a responsible role or name; only an open decision may be unassigned",
        )
        if state == "answered":
            for key in ("answer", "rationale"):
                require(_text(record[key]), f"{name}: supply a one-line {key}")
        decisions[name] = {**record, "authority": "declared-only"}
    return decisions


def _manifest(raw):
    manifest = json.loads(raw, object_pairs_hook=unique)
    require(
        isinstance(manifest, dict)
        and type(manifest.get("version")) is int
        and manifest["version"] in (1, 2, 3),
        "Expected requirements manifest version 1, 2 or 3",
    )
    version = manifest["version"]
    fields = {"version", "requirements"} | ({"decisions"} if version >= 2 else set())
    require(manifest.keys() == fields, f"Expected exact fields for requirements manifest version {version}")
    return manifest


def _obligations(repo, name, row):
    bindings = row["obligations"]
    require(isinstance(bindings, list) and len(bindings) <= 64, f"{name}: define at most 64 formal obligations")
    seen = set()
    result = []
    for binding in bindings:
        require(
            isinstance(binding, dict)
            and binding.keys() == {"check", "theorem", "statement"}
            and _text(binding["check"], 64)
            and _text(binding["theorem"], 256)
            and _text(binding["statement"]),
            f"{name}: invalid formal obligation fields",
        )
        check, theorem = binding["check"], binding["theorem"]
        require(check in row["checks"] and check in repo.graph.checks, f"{name}: obligation check must be linked")
        spec = repo.graph.checks[check]
        require(spec["method"] == "lean", f"{name}: formal obligations currently require a Lean check")
        require(theorem in spec["theorems"], f"{name}: obligation theorem is not in the configured inventory")
        require((check, theorem) not in seen, f"{name}: repeated formal obligation")
        seen.add((check, theorem))
        require(theorem in spec.get("statements", {}), f"{name}: pin the configured Lean statement for {theorem}")
        require(
            binding["statement"] == spec["statements"][theorem],
            f"{name}: obligation statement differs from configured Lean proposition for {check}/{theorem}",
        )
        result.append({**binding, "configuration_binding": "matched", "authority": "declared-only"})
    return result


def has_manifest(repo: Project) -> bool:
    return bool(git(repo.root, "ls-tree", "-z", repo.commit, "--", str(MANIFEST)))


def _committed_manifest(repo: Project) -> bytes | None:
    return _blob(repo, str(MANIFEST), 128 << 10) if has_manifest(repo) else None


def committed_rules(repo: Project) -> tuple[str | None, dict]:
    """Resolve declarations and implementation files from the same Git tree."""
    raw = _committed_manifest(repo)
    if raw is None:
        return None, {}
    _, facts, _ = _requirements(repo, raw)
    return digest(raw), {fact["id"]: fact for fact in facts}


def enforce_bindings(repo: Project):
    """Validate committed contracts without reading prior evidence or changing state."""
    if repo.profile != "checks":
        return
    committed = _committed_manifest(repo)
    path = repo.root / MANIFEST
    current = None
    if path.exists() or path.is_symlink():
        require(path.resolve() == path, "Use the original, unlinked requirements manifest")
        current = read(path, 128 << 10)
    documents = [(raw, _manifest(raw)) for raw in (committed, current) if raw is not None]
    if not documents:
        return
    if any(manifest["version"] == 3 for _, manifest in documents):
        require(
            committed is not None and current == committed,
            "Commit the exact version 3 requirements manifest before verification",
        )
        _requirements(repo, committed)


def _requirements(repo, raw):
    manifest = _manifest(raw)
    version = manifest["version"]
    decisions = _decision_records(manifest["decisions"]) if version >= 2 else {}
    rows = manifest["requirements"]
    require(isinstance(rows, list) and 1 <= len(rows) <= 64, "Define 1 to 64 requirements")
    ids = set()
    sources = {}
    facts = []
    for row in rows:
        expected = FIELDS | ({"decisions"} if version >= 2 else set()) | ({"obligations"} if version == 3 else set())
        require(isinstance(row, dict) and row.keys() == expected, "Invalid requirement fields")
        name = row["id"]
        require(
            isinstance(name, str)
            and IDENTIFIER.fullmatch(name)
            and name not in ids,
            "Invalid or repeated requirement id",
        )
        ids.add(name)
        for key in ("given", "when", "then"):
            require(_text(row[key]), f"{name}: supply a one-line {key} of up to 4096 bytes")
        for key in ("checks", "assumptions", "unknowns"):
            _list(row[key], f"{name}.{key}", empty=True)
        require(
            all(check in repo.graph.checks for check in row["checks"]),
            f"{name}: reference configured check IDs",
        )
        if version >= 2:
            _list(row["decisions"], f"{name}.decisions", empty=True)
            require(
                all(decision in decisions for decision in row["decisions"]),
                f"{name}: reference declared decision IDs",
            )
        links = row["implementation"]
        require(isinstance(links, list) and len(links) <= 64, f"{name}: link implementation sources")
        seen = set()
        implementation = []
        for link in links:
            require(
                isinstance(link, dict)
                and link.keys() == {"path", "symbol"}
                and _path(link["path"])
                and _text(link["symbol"], 256),
                f"{name}: invalid implementation reference",
            )
            key = (link["path"], link["symbol"])
            require(key not in seen, f"{name}: repeated implementation reference")
            seen.add(key)
            if link["path"] not in sources:
                sources[link["path"]] = digest(_blob(repo, link["path"], 16 << 20))
            implementation.append(
                {**link, "sha256": sources[link["path"]], "correspondence": CORRESPONDENCE}
            )
        fact = {**row, "implementation": implementation}
        if version >= 2:
            fact["decisions"] = [decisions[key] for key in row["decisions"]]
        if version == 3:
            fact["obligations"] = _obligations(repo, name, row)
        facts.append(fact)
    return version, facts, list(decisions.values())


def describe(repo: Project, only: str | None, *, submission=False) -> dict:
    report, _ = trace(repo, only, submission=submission)
    return report


def trace(repo: Project, only: str | None, *, submission: bool) -> tuple[dict, RetainedEvidence]:
    """Keep the complete validated check inventory for planning, even when filtering requirements."""
    require(repo.profile == "checks", "Requirement traceability requires the checks profile")
    repo.clean()
    path = repo.root / MANIFEST
    require(
        path.resolve() == path,
        "Use the original, unlinked requirements manifest",
    )
    raw = read(path, 128 << 10)
    require(
        raw == _blob(repo, str(MANIFEST), 128 << 10),
        "Commit the requirements manifest first",
    )
    version, facts, decisions = _requirements(repo, raw)
    require(only is None or any(row["id"] == only for row in facts), "Select an existing requirement ID")
    evidence = retained(repo, submission, allow_missing_check=True)
    requirements = []
    for fact in facts:
        if only is not None and fact["id"] != only:
            continue
        checks = []
        for name in fact["checks"]:
            spec = repo.graph.checks[name]
            item = {
                "id": name,
                "method": spec["method"],
                "objective": spec["objective"],
                "scope": CHECK_SCOPE[spec["method"]],
                "status": "retained" if name in evidence.checks else "not-run",
                "target": target(spec),
            }
            if name in evidence.checks:
                packet = evidence.packets[name]
                result, control = _summarize(packet["check"], packet["observation"])
                item.update(
                    {
                        **{key: evidence.checks[name][key] for key in ("digest", "inventory", "controls")},
                        "target": target(packet["check"]),
                        "observation": packet["observation"],
                        "toolchain": packet["tools"]["toolchain"],
                        "result": result,
                        "control_result": control,
                    }
                )
            checks.append(item)
        requirements.append(
            {
                **fact,
                "checks": checks,
                "gaps": [
                    gap
                    for key, gap in (("checks", "missing-checks"), ("implementation", "missing-implementation"))
                    if not fact[key]
                ] + (
                    ["open-decisions"]
                    if version >= 2 and any(record["state"] == "open" for record in fact["decisions"])
                    else []
                ) + (["missing-formal-obligations"] if version == 3 and not fact["obligations"] else []),
                "status": "unproved",
                "mathematical_verification": False,
                "source_correspondence": CORRESPONDENCE,
            }
        )
    repo.clean()
    result = {
        "schema": version,
        "stage": "requirements",
        "source": evidence.source,
        "project": repo.name,
        "commit": repo.commit,
        "tree": repo.tree,
        "config": repo.config,
        "manifest": {"path": str(MANIFEST), "sha256": digest(raw)},
        "requirements": requirements,
        "guarantee": "unproved",
        "mathematical_verification": False,
        "source_correspondence": CORRESPONDENCE,
        "scope": SCOPE,
    }
    if version >= 2:
        result.update(
            {
                "decision_records": decisions,
                "decision_authority": "declared-only",
                "decision_scope": DECISION_SCOPE,
            }
        )
    return result, evidence


def show(report: dict):
    if report["source"]:
        print("Report from", report["source"])
    print("Tree", report["tree"])
    print("Configuration", report["config"])
    print("Manifest", report["manifest"]["path"], report["manifest"]["sha256"])
    if report["schema"] >= 2:
        print("Decision authority", report["decision_authority"])
        print(report["decision_scope"])
        for record in report["decision_records"]:
            print("Decision", record["id"], record["state"])
            print("  Question", record["question"])
            print("  Responsible", record["responsible"] if record["responsible"] is not None else "unassigned")
            if record["state"] == "open":
                print("  We don’t know:", record["question"])
            else:
                print("  Answer", record["answer"])
                print("  Rationale", record["rationale"])
    for row in report["requirements"]:
        print("Requirement", row["id"], row["status"])
        for key in ("given", "when", "then"):
            print(" ", key.capitalize(), row[key])
        for check in row["checks"]:
            print("  Check", check["id"], check["method"], check["status"], check["objective"])
            print("   ", check["scope"])
            show_target(check["target"])
            if check["status"] == "retained":
                print("    Result", check["result"])
                print("    Control result", check["control_result"])
                print("    Toolchain", check["toolchain"])
                print("    Evidence", check["digest"])
                print("    Inventory", ", ".join(check["inventory"]))
                print("    Controls", ", ".join(check["controls"]))
        for source in row["implementation"]:
            print("  Implementation", source["path"], source["symbol"], source["sha256"])
            print("    Source correspondence", source["correspondence"])
        if report["schema"] >= 2:
            for decision in row["decisions"]:
                print("  Linked decision", decision["id"], decision["state"])
        if report["schema"] == 3:
            for obligation in row["obligations"]:
                print("  Formal obligation", obligation["check"], obligation["theorem"])
                print("    Expected statement", obligation["statement"])
                print("    Configuration binding", obligation["configuration_binding"])
                print("    Obligation authority", obligation["authority"])
        for gap in row["gaps"]:
            print("  Gap", gap)
        for assumption in row["assumptions"]:
            print("  Assumption", assumption)
        for unknown in row["unknowns"]:
            print("  We don’t know:", unknown)
        print("  Mathematical verification:", row["mathematical_verification"])
