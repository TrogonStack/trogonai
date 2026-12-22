"""Preview unresolved requirement work without executing or assigning it."""

import repository_requirements as requirements
from repository_explain import _LIMIT as CHECK_SCOPE
from repository_explain import show_target, target
from repository_project import Project, digest, encode, require

SCOPE = (
    "Advisory proposed work only. This preview does not execute checks, assign work or approve decisions. "
    "The JetStream project journal remains authoritative. Suggested check commands are "
    "independent recipes and can repeat shared dependencies. Retained observations and answered "
    "decisions do not prove assumptions or implementation correspondence."
)


def _entry(entries, kind, subject, affected=None, **facts):
    key = (kind, subject)
    if key not in entries:
        entries[key] = {
            "id": f"{kind}-{digest(encode(subject))}",
            "kind": kind,
            "status": "proposed",
            "requirements": [],
            **facts,
        }
    item = entries[key]
    if affected is not None and affected not in item["requirements"]:
        item["requirements"].append(affected)


def _ordered(entries):
    rows = sorted(entries.values(), key=lambda item: (item["kind"], item["id"]))
    for row in rows:
        row["requirements"].sort()
    return rows


def describe(repo: Project, only: str | None, *, submission=False) -> dict:
    report, evidence = requirements.trace(repo, only, submission=submission)
    return _plan(repo, only, report, evidence.checks)


def _plan(repo, only, report, retained):
    human = {}
    engineering = {}
    for row in report["requirements"]:
        name = row["id"]
        for question in row["unknowns"]:
            _entry(
                human, "unknown-question", question, name,
                question=question, responsible=None,
            )
        for decision in row.get("decisions", []):
            if decision["state"] == "open":
                _entry(
                    human, "resolve-decision", decision["id"], name,
                    decision=decision["id"], question=decision["question"],
                    responsible=decision["responsible"], authority=decision["authority"],
                )
        rule = {key: row[key] for key in ("given", "when", "then")}
        if not row["checks"]:
            _entry(
                engineering, "define-check", name, name,
                requirement=name, rule=rule,
            )
        if not row["implementation"]:
            _entry(
                engineering, "link-implementation", name, name,
                requirement=name,
            )
        if "obligations" in row and not row["obligations"]:
            _entry(
                engineering, "define-formal-obligation", name, name,
                requirement=name,
                scope="Link an exact pinned Lean proposition; the binding remains a declaration, not implementation proof.",
            )
        for assumption in row["assumptions"]:
            _entry(
                engineering, "establish-assumption", assumption, name,
                assumption=assumption,
            )
        _entry(
            engineering, "prove-correspondence", name, name,
            requirement=name, rule=rule,
            checks=[check["id"] for check in row["checks"]],
            implementation=row["implementation"], source_correspondence="unproved",
        )
        closure = set()
        for check in row["checks"]:
            closure.update(repo.graph.select(check["id"]))
        for check_id in sorted(closure):
            spec = repo.graph.checks[check_id]
            declared = target(spec)
            if spec["method"] == "lean" and declared["statement_binding"] == "unpinned":
                _entry(
                    engineering, "pin-statement", check_id, name,
                    check=check_id, method="lean", target=declared,
                    scope=(
                        "Pin complete expected proposition text, including hypotheses. "
                        "This does not establish requirement equivalence or implementation correspondence."
                    ),
                )
            if check_id not in retained:
                _entry(
                    engineering, "run-check", check_id, name,
                    check=check_id, method=spec["method"], scope=CHECK_SCOPE[spec["method"]],
                    objective=spec["objective"], target=declared,
                    argv=["trogon", "verify", "check", "--only", check_id],
                )
            edge = repo.graph.edges.get(check_id)
            if edge and edge.premises and not edge.implication:
                _entry(
                    engineering, "supply-implication", check_id, name,
                    consumer=check_id, required=list(edge.required),
                    alternatives=list(edge.alternatives),
                )
    if only is None:
        for decision in report.get("decision_records", []):
            if decision["state"] == "open":
                _entry(
                    human, "resolve-decision", decision["id"],
                    decision=decision["id"], question=decision["question"],
                    responsible=decision["responsible"], authority=decision["authority"],
                )
    repo.clean()
    return {
        "schema": 1,
        "stage": "requirement-plan",
        **{key: report[key] for key in ("source", "project", "commit", "tree", "config", "manifest")},
        "advisory": True,
        "requirements": sorted(row["id"] for row in report["requirements"]),
        "human_questions": _ordered(human),
        "engineering_work": _ordered(engineering),
        "guarantee": "unproved",
        "mathematical_verification": False,
        "source_correspondence": "unproved",
        "scope": SCOPE,
    }


def summary(report: dict) -> dict:
    """Restrict the Actions summary to counts and the committed manifest digest."""
    require(
        report["stage"] == "requirement-plan" and report["source"] == "check",
        "A work summary requires the full local check",
    )
    return _counts(report)


def dashboard_summary(repo: Project) -> dict | None:
    """Bind advisory counts to the same validated report as the proposed claims."""
    if repo.profile != "checks" or not requirements.has_manifest(repo):
        return None
    report, evidence = requirements.trace(repo, None, submission=True)
    require(evidence.source == "submit" and evidence.report_digest, "Missing submission report")
    return {
        "project": repo.project,
        "report": evidence.report_digest,
        **_counts(_plan(repo, None, report, evidence.checks)),
    }


def _counts(report: dict) -> dict:
    return {
        "manifest": report["manifest"]["sha256"],
        "requirements": len(report["requirements"]),
        "questions": len(report["human_questions"]),
        "proposals": len(report["engineering_work"]),
    }


def show(report: dict):
    if report["source"]:
        print("Report from", report["source"])
    print("Tree", report["tree"])
    print("Configuration", report["config"])
    print("Manifest", report["manifest"]["path"], report["manifest"]["sha256"])
    print("Human questions")
    if not report["human_questions"]:
        print("  No proposed human questions")
    for item in report["human_questions"]:
        print(" ", item["id"], item["status"])
        if "decision" in item:
            print("  Decision", item["decision"], item["authority"])
        print("  We don’t know:", item["question"])
        print("  Responsible", item["responsible"] if item["responsible"] is not None else "unassigned")
        print("  Requirements", ", ".join(item["requirements"]) or "unlinked")
    print("Engineering work")
    for item in report["engineering_work"]:
        print(" ", item["kind"], item["id"], item["status"])
        print("  Requirements", ", ".join(item["requirements"]))
        for key in ("requirement", "check", "consumer", "assumption", "objective", "method", "scope"):
            if key in item:
                print(" ", key.replace("_", " ").capitalize(), item[key])
        for key, value in item.get("rule", {}).items():
            print(" ", key.capitalize(), value)
        if "target" in item:
            show_target(item["target"])
        if "argv" in item:
            print("  Suggested command", " ".join(item["argv"]))
        for key in ("required", "alternatives"):
            if item.get(key):
                print(" ", key.capitalize(), ", ".join(item[key]))
        for source in item.get("implementation", []):
            print("  Implementation", source["path"], source["symbol"], source["sha256"])
    print("Guarantee", report["guarantee"])
    print("Source correspondence", report["source_correspondence"])
    print("Mathematical verification:", report["mathematical_verification"])
