"""Compare local observations across committed revisions without transferring approvals."""

from pathlib import Path
from tempfile import TemporaryDirectory

import repository_checks
from repository_project import COMMIT, CONFIG, Project, git, private, require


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
    return prior, packets


def impact(repo: Project, revision: str):
    repo.clean()
    previous, packets = baseline(repo, revision)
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
    repo.clean()
    changes = repo.graph.propagate(previous.graph, changes)
    return {
        "stage": "impact",
        "commit": repo.commit,
        "base": previous.commit,
        "advisory": True,
        "affected": [name for name, reasons in changes.items() if reasons],
        "unchanged": [name for name, reasons in changes.items() if not reasons],
        "removed": sorted(packets.keys() - changes.keys()),
        "reasons": {name: reasons for name, reasons in changes.items() if reasons},
    }


def check(repo: Project, since: str | None, only: str | None = None):
    from repository_requirements import enforce_bindings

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
