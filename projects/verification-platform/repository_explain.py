"""Read locally retained check observations without opening a service or signing a decision."""

from repository_project import Project, require

_LIMIT = {
    "lean": "Only the named theorems in the submitted Lean model. Correspondence to executable code is separate.",
    "tlc": "Only the explored model and configured bounds. Larger configurations and implementation behavior remain open.",
    "hydro": "Only the recorded test executions. Other schedules and effects outside the assertion remain open.",
}


def _summarize(spec, observed):
    match spec["method"]:
        case "lean":
            return (
                "Axiom-free theorems " + ", ".join(spec["theorems"]),
                f"The control refuted {observed['refuted']} with the same statement",
            )
        case "tlc":
            return (
                f"TLC checked the model with {observed['states']} distinct states",
                f"The mutation violated {observed['violation']} as expected",
            )
        case "hydro":
            counts = observed["executions"]

            def runs(key):
                return ", ".join(f"{name} ({counts[name]} executions)" for name in spec[key])

            return "Scenarios passed " + runs("tests"), "Control assertions passed " + runs("controls")


def explain(repo: Project, only: str | None, submission: bool) -> dict:
    require(repo.profile == "checks", "Use status or release for the Scheduler profile")
    require(only is None or only in repo.graph.checks, "Select an existing repository check ID")
    folder = repo.session / "submission" if submission else repo.state / "checks" / repo.commit
    action = "submit" if submission else "check"
    require((folder / "report.json").is_file(), f"No retained {action} report for this commit")
    require(folder.resolve() == folder, "Use the original worktree's private evidence directory")
    report, packets = repo.evidence(folder)
    facts = []
    for row in report["checks"]:
        name = row["id"]
        if only is not None and only != name:
            continue
        packet = packets[name]
        result, control = _summarize(packet["check"], packet["observation"])
        facts.append(
            {
                **row,
                "result": result,
                "control_result": control,
                "scope": _LIMIT[row["method"]],
                "toolchain": packet["tools"]["toolchain"],
                "statements": packet["check"].get("statements", {}),
                "inputs": packet["inputs"],
                "observation": packet["observation"],
                "artifact": str((folder / "evidence" / row["digest"]).relative_to(repo.state.parent)),
                "reproduce": ["trogon", "verify", "check", "--only", name],
            }
        )
    return {
        "stage": "evidence",
        "source": action,
        "project": repo.name,
        "commit": repo.commit,
        "tree": repo.tree,
        "config": repo.config,
        "observations": facts,
        "scope": "Retained local observations only. Use release to verify current publication.",
    }


def markdown(report: dict) -> str:
    require(report["stage"] == "checked" and report["checks"], "Expected a successful full check")
    lines = [
        "## Verification checks passed",
        "",
        f"Commit `{report['commit']}`",
        "",
        "| Check | Method | Results | Controls | Evidence digest |",
        "| --- | --- | ---: | ---: | --- |",
    ]
    # Use only validated identifiers and counts. Project prose and producer output stay private.
    for check in report["checks"]:
        lines.append(
            f"| `{check['id']}` | {check['method']} | {len(check['inventory'])} | "
            f"{len(check['controls'])} | `{check['digest']}` |"
        )
    lines.extend(["", "Run `trogon verify check --json` on this commit to compare the evidence digests."])
    lines.append("Publication and deployment require separate review.")
    return "\n".join(lines)


def show(report: dict):
    print("Report from", report["source"])
    print("Tree", report["tree"])
    print("Configuration", report["config"])
    for fact in report["observations"]:
        print(f"{fact['id']} ({fact['method']})", fact["objective"])
        print(" ", fact["result"])
        print(" ", fact["control_result"])
        print(" ", fact["scope"])
        print("  Toolchain", fact["toolchain"])
        for theorem, statement in fact["statements"].items():
            print("  Statement", theorem, statement)
        for path, key in sorted(fact["inputs"].items()):
            print("  Input", path, key)
        print("  Evidence relative to the Git directory", fact["artifact"])
        print("  Reproduce", " ".join(fact["reproduce"]))
