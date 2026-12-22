"""Read locally retained check observations without opening a service or signing a decision."""

from dataclasses import dataclass
from pathlib import Path

from repository_project import Project, digest, encode, require

_LIMIT = {
    "lean": "Only the named theorems in the submitted Lean model. Correspondence to executable code is separate.",
    "tlc": "Only the explored model and configured bounds. Larger configurations and implementation behavior remain open.",
    "hydro": "Only the recorded test executions. Other schedules and effects outside the assertion remain open.",
}


def target(spec: dict) -> dict:
    """Describe declared targets without asserting that a check ran or proves its objective."""
    result = {"method": spec["method"], "authority": "declared-only"}
    match spec["method"]:
        case "lean":
            return {
                **result,
                "theorems": list(spec["theorems"]),
                "statements": dict(spec.get("statements", {})),
                "statement_binding": "pinned" if "statements" in spec else "unpinned",
            }
        case "tlc":
            return {
                **result,
                "configuration": spec["file"],
                "control_configuration": spec["control"],
                "expected_control_violation": spec["violation"],
            }
        case "hydro":
            return {
                **result,
                "manifest": spec["manifest"],
                "target": spec["target"],
                "tests": list(spec["tests"]),
                "controls": list(spec["controls"]),
                "expected_executions": dict(spec.get("expected_executions", {})),
            }
    raise ValueError("Expected a declared Lean, TLC or Hydro target")


def show_target(declared: dict):
    print("  Target authority", declared["authority"])
    match declared["method"]:
        case "lean":
            print("  Declared Lean theorems", ", ".join(declared["theorems"]))
            print("  Expected statement binding", declared["statement_binding"])
            for theorem, statement in declared["statements"].items():
                print("  Expected statement", theorem, statement)
        case "tlc":
            print("  TLC configuration", declared["configuration"])
            print("  TLC control configuration", declared["control_configuration"])
            print("  Expected control violation", declared["expected_control_violation"])
        case "hydro":
            print("  Hydro manifest", declared["manifest"])
            print("  Hydro target", declared["target"])
            print("  Declared tests", ", ".join(declared["tests"]))
            print("  Declared controls", ", ".join(declared["controls"]))
            for name, count in declared["expected_executions"].items():
                print("  Expected executions", name, count)
    print("  Target declarations do not establish equivalence to a requirement or executable code.")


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


@dataclass(frozen=True)
class RetainedEvidence:
    source: str | None
    folder: Path
    checks: dict
    packets: dict
    report_digest: str | None = None


def retained(repo: Project, submission: bool, *, allow_missing_check=False) -> RetainedEvidence:
    folder = repo.session / "submission" if submission else repo.state / "checks" / repo.commit
    action = "submit" if submission else "check"
    path = folder / "report.json"
    if not path.exists() and not path.is_symlink():
        require(allow_missing_check and not submission, f"No retained {action} report for this commit")
        return RetainedEvidence(None, folder, {}, {})
    evidence = folder / "evidence"
    require(evidence.resolve() == evidence, "Use the original worktree's private evidence directory")
    report, packets = repo.evidence(folder)
    return RetainedEvidence(action, folder, {row["id"]: row for row in report["checks"]}, packets, digest(encode(report)))


def explain(repo: Project, only: str | None, submission: bool) -> dict:
    require(repo.profile == "checks", "Use status or release for the Scheduler profile")
    require(only is None or only in repo.graph.checks, "Select an existing repository check ID")
    evidence = retained(repo, submission)
    facts = []
    for name, row in evidence.checks.items():
        if only is not None and only != name:
            continue
        packet = evidence.packets[name]
        result, control = _summarize(packet["check"], packet["observation"])
        facts.append(
            {
                **row,
                "result": result,
                "control_result": control,
                "scope": _LIMIT[row["method"]],
                "toolchain": packet["tools"]["toolchain"],
                "statements": packet["check"].get("statements", {}),
                "target": target(packet["check"]),
                "inputs": packet["inputs"],
                "observation": packet["observation"],
                "artifact": str((evidence.folder / "evidence" / row["digest"]).relative_to(repo.state.parent)),
                "reproduce": ["trogon", "verify", "check", "--only", name],
            }
        )
    return {
        "stage": "evidence",
        "source": evidence.source,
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
    if work := report.get("work"):
        lines.extend(
            [
                "",
                "## Requirement work",
                "",
                f"Manifest `{work['manifest']}`",
                "",
                "| Requirements | Open questions | Proposed engineering tasks |",
                "| ---: | ---: | ---: |",
                f"| {work['requirements']} | {work['questions']} | {work['proposals']} |",
                "",
                "Implementation correspondence remains unproved. Run `trogon verify plan` for details.",
            ]
        )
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
        show_target(fact["target"])
        for path, key in sorted(fact["inputs"].items()):
            print("  Input", path, key)
        print("  Evidence relative to the Git directory", fact["artifact"])
        print("  Reproduce", " ".join(fact["reproduce"]))
