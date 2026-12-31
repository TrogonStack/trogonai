"""Compare local observations across committed revisions without transferring approvals."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory

import repository_checks
import repository_inputs
from repository_project import (
    COMMIT,
    CONFIG,
    Project,
    digest,
    encode,
    git,
    private,
    read,
    require,
    unique,
)
from repository_requirements import committed_rules, enforce_bindings


def baseline(repo: Project, revision: str):
    require(COMMIT.fullmatch(revision), "Use a full commit SHA for the baseline")
    require(
        git(repo.root, "merge-base", repo.commit, revision).decode().strip() == revision,
        "Expected a baseline from this commit's history",
    )
    raw = git(repo.root, "show", f"{revision}:{CONFIG}")
    prior = Project.from_config(repo.root, repo.state, revision, raw)
    require(
        (prior.name, prior.profile) == (repo.name, "checks"),
        "The baseline belongs to a different project or profile",
    )
    folder = repo.state / "checks" / revision
    if not (folder / "report.json").is_file():
        folder = prior.session / "submission"
    require((folder / "report.json").is_file(), "Run a full check or submit at the baseline first")
    require(folder.resolve() == folder, "Expected local baseline evidence")
    try:
        _, packets = prior.evidence(folder)
    except (ValueError, TypeError, KeyError, OSError):
        raise ValueError("Invalid baseline evidence. Run a full check at the baseline again") from None
    try:
        raw = read(folder / "evidence" / ".local-context", 8192)
        contexts = json.loads(raw, object_pairs_hook=unique)
        require(isinstance(contexts, dict) and raw == encode(contexts), "Invalid local context")
    except (OSError, ValueError, RecursionError):
        contexts = {}
    matching = {
        name for name, packet in packets.items()
        if contexts.get(digest(encode(packet))) == repository_inputs.local_context(packet["check"])
    }
    return prior, packets, matching


def _requirement_impact(previous: Project, repo: Project, changes: dict) -> dict | None:
    base_manifest, before = committed_rules(previous)
    manifest, current = committed_rules(repo)
    if base_manifest is None and manifest is None:
        return None
    reasons = {}
    for name in sorted(current):
        if name not in before:
            reasons[name] = ["new requirement"]
            continue
        old, rule = before[name], current[name]
        changed = []
        if any(old[key] != rule[key] for key in ("given", "when", "then")):
            changed.append("rule changed")
        for field, label in (
            ("checks", "check links"),
            ("implementation", "implementation"),
            ("assumptions", "assumptions"),
            ("unknowns", "unknowns"),
            ("decisions", "decisions"),
            ("obligations", "formal obligations"),
        ):
            if old.get(field) != rule.get(field):
                changed.append(f"{label} changed")
        changed.extend(f"check changed: {check}" for check in sorted(rule["checks"]) if changes[check])
        if changed:
            reasons[name] = changed
    return {
        "base_manifest": base_manifest,
        "manifest": manifest,
        "affected": list(reasons),
        "unchanged": sorted(current.keys() - reasons.keys()),
        "removed": sorted(before.keys() - current.keys()),
        "reasons": reasons,
    }


def impact(repo: Project, revision: str):
    repo.clean()
    previous, packets, matching = baseline(repo, revision)
    changes = {}
    with TemporaryDirectory(dir=repo.state) as temp:
        root = Path(temp)
        repo.snapshot(root)
        for spec in repo.checks:
            name = spec["id"]
            if name not in packets:
                changes[name] = ["new check"]
                continue
            try:
                changes[name] = repository_checks.compare(root, spec, packets[name])
            except ValueError as error:
                changes[name] = [f"cannot confirm inputs: {error}"]
            if name not in matching:
                changes[name].append("local execution context changed or unavailable")
    changes = repo.graph.propagate(previous.graph, changes)
    requirements = _requirement_impact(previous, repo, changes)
    repo.clean()
    result = {
        "stage": "impact",
        "commit": repo.commit,
        "base": previous.commit,
        "advisory": True,
        "affected": [name for name, reasons in changes.items() if reasons],
        "unchanged": [name for name, reasons in changes.items() if not reasons],
        "removed": sorted(packets.keys() - changes.keys()),
        "reasons": {name: reasons for name, reasons in changes.items() if reasons},
    }
    if requirements is not None:
        result["requirement_impact"] = requirements
    return result


def check(repo: Project, since: str | None, only: str | None = None):
    enforce_bindings(repo)
    if since is None and only is None:
        # Only full runs can supply a baseline. The report is replaced after every check succeeds.
        directory = private(private(repo.state / "checks") / repo.commit)
        return {"stage": "checked", **repo.collect(directory)}
    repo.clean()
    if only is not None:
        plan = {"commit": repo.commit, "advisory": True, **repo.graph.describe(only)}
        names = plan["order"]
    else:
        plan = impact(repo, since)
        names = plan["affected"]
    selected = [repo.graph.checks[name] for name in names]
    rows = []
    if selected:
        with TemporaryDirectory(dir=repo.state) as temp:
            root = Path(temp) / "source"
            root.mkdir()
            repo.snapshot(root)
            rows = repository_checks.run(root, selected, private(Path(temp) / "evidence"))
    repo.clean()
    return {**plan, "stage": "focused", "checks": rows}
