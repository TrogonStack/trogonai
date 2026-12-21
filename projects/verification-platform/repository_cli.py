"""Operate a commit-bound verification project from a trusted checkout."""

import argparse
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import dashboard
import repository_atlas_native_origin
import repository_atlas_origin
import repository_explain
import repository_gap_plan
import repository_impact
import repository_preflight
import repository_receipt
import repository_recheck
import repository_reproduce
import repository_requirements
import repository_service as service
from release import ROLES as SCHEDULER_ROLES
from repository_project import (
    Project,
    digest,
    encode,
    github_workflow,
    initialize,
    locate,
    lock,
    private,
    read,
    require,
    save,
    unique,
)
from repository_scheduler import check_scheduler_inputs


def parse():
    parser = argparse.ArgumentParser(prog="trogon", description=__doc__, allow_abbrev=False)
    parser.add_argument("cwd", help=argparse.SUPPRESS, type=Path)
    verify = parser.add_subparsers(required=True).add_parser("verify", help="Verify a Git checkout")
    verify.add_argument("--repo", type=Path, help="Working tree (defaults to the caller's directory)")
    actions = verify.add_subparsers(dest="action", required=True)

    def command(name, help_text):
        child = actions.add_parser(name, help=help_text, description=help_text, allow_abbrev=False)
        if name != "review":
            output = child.add_mutually_exclusive_group() if name == "check" else child
            output.add_argument("--json", action="store_true", help="Print machine-readable JSON")
            if name == "check":
                output.add_argument(
                    "--markdown", action="store_true", help="Print a GitHub summary for a successful full check"
                )
        return child

    init = command("init", "Create the versioned project configuration")
    init.add_argument("--project", help="Project slug (defaults to the directory name)")
    init.add_argument("--profile", choices=("checks", "scheduler"), default="checks")
    init.add_argument(
        "--example",
        nargs="?",
        action="append",
        default=[],
        const="lean",
        choices=tuple(repository_reproduce.STARTERS),
        help="Repeat to combine Lean (default), TLA+ and local Hydro checks with mutation controls",
    )
    init.add_argument(
        "--requirements",
        action="store_true",
        help="Generate the known Lean model rules with exact requirement statement bindings",
    )
    init.add_argument(
        "--github",
        action="store_true",
        help="Add a read-only GitHub Actions check pinned to this tool revision",
    )
    github = command("github", "Add the pinned GitHub Actions workflow to an existing checks project")
    github.add_argument(
        "--check", action="store_true", help="Check the committed workflow against this tool revision without writing"
    )
    reproduce = command(
        "reproduce", "Print a starter's setup, focused check and deliberate failure without running proofs"
    )
    reproduce.add_argument("--example", choices=tuple(repository_reproduce.STARTERS), required=True)
    preflight = command(
        "preflight", "Inspect local proof prerequisites without installing tools or running checks"
    )
    preflight.add_argument("--only", metavar="ID", help="Inspect tools for one configured check")
    check = command("check", "Run the committed checks without starting a journal or requesting approvals")
    explain = command(
        "explain", "Inspect retained check results and their limits without launching a producer"
    )
    explain.add_argument("--only", metavar="ID", help="Show one configured check")
    requirements = command(
        "requirements", "Trace agreed behavior to source, checks, assumptions and unknowns without running checks"
    )
    requirements.add_argument("--only", metavar="ID", help="Show one declared requirement")
    plan = command("plan", "Preview unresolved questions and engineering work without running checks")
    plan.add_argument("--only", metavar="ID", help="Plan work for one declared requirement")
    for view in (explain, requirements, plan):
        view.add_argument(
            "--submission", action="store_true", help="Read the submission's evidence for this commit"
        )
    origin = command("atlas-origin", "Inspect an authenticated supported Atlas scenario origin without approval")
    origin.add_argument("--design", type=Path, required=True, help="Retained supported Atlas design directory")
    origin.add_argument("--issuer-digest", required=True, help="Independent issuer public-key DER SHA-256")
    origin.add_argument("--requirement", required=True, help="Declared requirement ID")
    origin.add_argument("--scenario", choices=repository_atlas_origin.SCENARIOS, required=True)
    native = command("atlas-native-origin", "Inspect exact native Atlas Decision and scenario identities without approval")
    native.add_argument("--inspector", type=Path, required=True, help="Explicit trusted native inspector executable")
    native.add_argument("--bundle", type=Path, required=True, help="Retained native signed Atlas bundle")
    native.add_argument("--issuer", type=Path, required=True, help="Issuer SPKI public PEM")
    native.add_argument("--issuer-digest", required=True, help="Independent issuer public-key DER SHA-256")
    native.add_argument("--requirement", required=True, help="Declared requirement ID")
    native.add_argument("--model", required=True, help="Exact namespace/slug@positive-version")
    native.add_argument("--decision", required=True, help="Exact native Decision namespace/slug@positive-version")
    native.add_argument("--slice", required=True, dest="command_slice", help="Exact CommandSlice namespace/slug@positive-version")
    native.add_argument("--scenario", required=True, help="Scenario ID local to the selected CommandSlice")
    native.add_argument(
        "--analyze", action="store_true",
        help="Run bounded native model and scenario analysis with a feature-enabled inspector",
    )
    native.add_argument(
        "--check-storage-keys", action="store_true",
        help="Check exported entry keys with the native owner's canonical storage codec",
    )
    native.add_argument("--snapshot", type=Path, help="Owner GetSnapshotIdResponse for the supplied full view")
    native.add_argument("--snapshot-manifests", type=Path, help="Owner-native manifests for every full snapshot entry")
    graph = command("graph", "List dependencies, consumer checks and missing implications")
    graph.add_argument("--only", metavar="ID", help="Start from one configured check")
    selection = check.add_mutually_exclusive_group()
    selection.add_argument("--only", metavar="ID", help="Run a check and its dependencies for local feedback")
    selection.add_argument(
        "--affected-since", metavar="SHA", help="Run only affected checks for local feedback"
    )
    impact = command(
        "impact", "Explain changes since a local full check or submission without running proofs"
    )
    impact.add_argument("--since", required=True, metavar="SHA", help="Full commit SHA of the local baseline")
    submit = command("submit", "Run checks and start or resume the live dashboard for this commit")
    submit.add_argument("--trust", type=Path, help="External directory with approved public files")
    submit.add_argument("--reviewer", help="Independent reviewer name (default reviewer)")
    submit.add_argument("--port", type=int, help="Loopback dashboard port (default 9152)")
    command("status", "Read the current journal position and pending decision")
    command("review", "Write the exact pending decision to stdout")
    recheck = command("recheck", "Reproduce a verifier's support request from this clean Git checkout")
    recheck.add_argument("request", type=Path, help="Unmodified file from verify review")
    recheck.add_argument("--digest", required=True, help="Full request SHA-256 from the operator's status")
    approve = command("approve", "Approve one inspected request by its full SHA-256")
    approve.add_argument("digest")
    approve.add_argument(
        "--signature", type=Path, help="Detached signature (otherwise use the role's SSH agent)"
    )
    command("build", "Compile and sign the requested Scheduler component as the builder")
    release = command(
        "release", "Revalidate and export published guarantees or the local Scheduler qualification"
    )
    release.add_argument("--merged", type=Path, help="Qualify a separate merged Scheduler checkout")
    release.add_argument("--output", type=Path, help="Also write the receipt to a new file")
    confirm = command("confirm", "Compare an exported checks receipt with the current reviewed journal")
    confirm.add_argument("receipt", type=Path, help="Unmodified file from release --output")
    confirm.add_argument(
        "--requirements", action="store_true", help="Trace confirmed publications to committed requirements"
    )
    command("stop", "Stop this checkout's managed service and retain its journal")
    if "_serve" in sys.argv or "_operator" in sys.argv:
        for action in ("_serve", "_operator"):
            internal = command(action, "Internal service process")
            internal.add_argument("--port", type=int, required=True)
    args = parser.parse_args()
    for field in ("repo", "trust", "signature", "merged", "output", "receipt", "request", "design", "inspector", "bundle", "issuer"):
        if value := getattr(args, field, None):
            setattr(args, field, (args.cwd / value).absolute())
    if args.action == "check" and args.markdown and (args.only is not None or args.affected_since is not None):
        parser.error("A Markdown summary requires a full check")
    return args


def trust_inputs(repo, source):
    if not source:
        require(repo.profile == "checks", "Supply --trust with the Atlas export and approved public files")
        return {}
    require(
        source.is_dir() and not source.resolve().is_relative_to(repo.root),
        "Use an independently managed trust directory outside the checkout",
    )
    files = {}
    keys = set()
    roles = ["reviewer", "verifier"]
    if repo.profile == "scheduler":
        roles.append("builder")
        for name in ("atlas.json", "issuer.pem", "issuer.sha256"):
            files[name] = read(source / name, 4 << 20)
        require(
            files["issuer.pem"].startswith(b"-----BEGIN PUBLIC KEY-----")
            and re.fullmatch(rb"[0-9a-f]{64}\s*", files["issuer.sha256"]),
            "Invalid Atlas public files",
        )
        require(isinstance(json.loads(files["atlas.json"]), dict), "Expected a signed Atlas export")
    for role in roles:
        name = f"{role}.pub"
        key = read(source / name, 8192)
        require(
            re.fullmatch(rb"ssh-ed25519 [A-Za-z0-9+/=]+(?: [^\r\n]*)?\r?\n?", key),
            f"Expected one public Ed25519 key in {name}",
        )
        parsed = subprocess.run(
            ["ssh-keygen", "-l", "-f", "-"], input=key, capture_output=True, check=False, timeout=10
        )
        require(
            parsed.returncode == 0 and b"(ED25519)" in parsed.stdout, f"Invalid Ed25519 public key in {name}"
        )
        keys.add(parsed.stdout.split()[1])
        files[name] = key
    require(len(keys) == len(roles), "Each role requires a distinct public key")
    return files


def check_native(repo):
    # Cargo writes feature-reduced builds to the same path as the dashboard binary.
    message = (
        "The verification service needs dashboard and review support. From the trusted TrogonAI checkout run "
        "(cd rsworkspace && mise exec -- cargo build --locked -p trogon-verification --features scheduler-target)"
    )
    require(dashboard.CLI.is_file(), message)
    for command in ("dashboard", "workflow" if repo.profile == "scheduler" else "repository"):
        try:
            probe = subprocess.run(
                [dashboard.CLI, command, "--help"],
                cwd=service.TOOL,
                env=service.environment(),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                timeout=10,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired):
            raise ValueError(message) from None
        require(probe.returncode == 0, message)
        if command == "dashboard" and repo.profile == "checks" and repository_requirements.has_manifest(repo):
            require(b"--repository-work" in probe.stdout, message)


def prepare(repo, args):
    repo.clean()
    reviewer = args.reviewer or "reviewer"
    require(
        re.fullmatch("[a-z0-9_][a-z0-9_-]{0,95}", reviewer)
        and not reviewer.startswith(("rehearsal-", "workflow-"))
        and reviewer != "operator",
        "Use an independent reviewer name",
    )
    session = repo.session
    if session.exists():
        private(session)
        current = json.loads(read(session / "settings.json"))
        require(
            not args.reviewer or current["reviewer"] == args.reviewer,
            "This revision already has a different reviewer",
        )
        if args.trust:
            files = trust_inputs(repo, args.trust)
            require(
                current["trusted"]
                and current["files"] == {name: digest(data) for name, data in files.items()},
                "Trust is pinned on first submission. Use a new commit to change policy",
            )
        return
    files = trust_inputs(repo, args.trust)
    settings = {
        "reviewer": reviewer,
        "trusted": bool(files),
        "files": {name: digest(data) for name, data in files.items()},
    }
    with tempfile.TemporaryDirectory(dir=repo.state) as folder:
        pending = Path(folder)
        for name, data in files.items():
            save(pending / name, data)
        save(pending / "settings.json", encode(settings))
        if repo.profile == "checks":
            repo.collect(private(pending / "submission"))
        repo.clean()
        pending.rename(session)


def inspect_inputs(repo):
    settings = json.loads(read(repo.session / "settings.json"))
    for name, expected in settings["files"].items():
        require(
            Path(name).name == name and digest(read(repo.session / name, 4 << 20)) == expected,
            "Registered public inputs changed",
        )
    if repo.profile == "checks":
        repo.report()
    return settings


def approval(repo, settings, args, instance):
    current = instance.status()
    require(current.get("review"), "No review request is pending")
    document = current["review"].encode()
    require(digest(document) == args.digest, "Stale or different request. Inspect trogon verify review again")
    request = json.loads(document, object_pairs_hook=unique)
    role = current.get("role")
    roles = SCHEDULER_ROLES if repo.profile == "scheduler" else ("reviewer", "verifier")
    require(
        isinstance(request, dict) and role in roles and request.get("role") == role,
        "Unexpected pending review role",
    )
    if role == "verifier":
        actor, public = "workflow-verifier", "verifier.pub"
    else:
        actor, public = settings["reviewer"], "reviewer.pub"
    require(
        settings["trusted"] and public in settings["files"] and request.get("actor") == actor,
        "Review does not match the enrolled signer",
    )
    if args.signature:
        signature = read(args.signature, 4096)
    else:
        require(os.environ.get("SSH_AUTH_SOCK"), "Use the enrolled role's SSH agent or supply --signature")
        result = subprocess.run(
            ["ssh-keygen", "-Y", "sign", "-n", "trogon-verification-review-v1", "-f", repo.session / public],
            input=document,
            capture_output=True,
            check=False,
            timeout=90,
        )
        require(result.returncode == 0, "The signing agent could not sign for the pending role")
        signature = result.stdout
    return instance.approve(document, signature)


def dispatch(args):
    if args.action == "reproduce":
        return repository_reproduce.instructions(args.example)
    root, state = locate(args.repo or args.cwd)
    if args.action == "init":
        default = re.sub("[^a-z0-9]+", "-", root.name.lower())[:44].strip("-")
        result = initialize(
            root, args.project or default, args.profile, args.example, args.github,
            requirements=args.requirements,
        )
        for example in args.example:
            result["next"] += (
                f"\nFor setup and a deliberate failure run trogon verify reproduce --example {example}"
            )
        return result
    if args.action == "github":
        return github_workflow(Project.load(root, state), check=args.check)
    if args.action == "explain":
        return repository_explain.explain(Project.load(root, state), args.only, args.submission)
    if args.action in ("requirements", "plan"):
        repo = Project.load(root, state, allow_empty_checks=not args.submission)
        view = repository_requirements if args.action == "requirements" else repository_gap_plan
        return view.describe(repo, args.only, submission=args.submission)
    if args.action == "atlas-origin":
        return repository_atlas_origin.describe(
            Project.load(root, state, allow_empty_checks=True),
            args.design, args.issuer_digest, args.requirement, args.scenario,
        )
    if args.action == "atlas-native-origin":
        return repository_atlas_native_origin.describe(
            Project.load(root, state, allow_empty_checks=True), args.inspector, args.bundle, args.issuer,
            args.issuer_digest, args.requirement, args.model, args.decision, args.command_slice, args.scenario,
            analyze=args.analyze, check_storage_keys=args.check_storage_keys,
            snapshot=args.snapshot, snapshot_manifests=args.snapshot_manifests,
        )
    if args.action == "graph":
        repo = Project.load(root, state)
        require(repo.profile == "checks", "The dependency graph requires the checks profile")
        return {"stage": "graph", "commit": repo.commit, "advisory": True, **repo.graph.describe(args.only)}
    if args.action == "preflight":
        return repository_preflight.inspect(Project.load(root, state), args.only)
    submission = Project.load(root, state) if args.action == "submit" else None
    if submission and submission.profile == "scheduler":
        check_scheduler_inputs(submission.session, submission.project)
    private(state)
    if args.action in ("_serve", "_operator"):
        signal.signal(signal.SIGTERM, dashboard.stop)
        repo = Project.load(root, state)
        settings = inspect_inputs(repo)
        if args.action == "_operator":
            service.Scheduler(repo.root, repo.session, repo.project, settings["reviewer"], args.port).serve()
        return service.supervise(repo, args.port)
    with lock(state / "command.lock"):
        if args.action == "stop":
            service.stop(state)
            return {"stage": "stopped"}
        repo = submission or Project.load(root, state)
        if args.action == "recheck":
            return repository_recheck.recheck(repo, args.request, args.digest)
        if args.action in ("impact", "check"):
            require(repo.profile == "checks", "For the Scheduler use verification:prepare-dashboard --signed")
            if args.action == "impact":
                return repository_impact.impact(repo, args.since)
            report = repository_impact.check(repo, args.affected_since, args.only)
            if args.markdown and repository_requirements.has_manifest(repo):
                report["work"] = repository_gap_plan.summary(repository_gap_plan.describe(repo, None))
            return report
        if args.action == "submit":
            require(args.port is None or 1024 <= args.port <= 65535, "Use an unprivileged port")
            service.check_service(repo, args.port)
            check_native(repo)
            prepare(repo, args)
        require(repo.session.is_dir(), "Run trogon verify submit for this revision first")
        settings = inspect_inputs(repo)
        current = service.start_service(repo, args.port) if args.action == "submit" else service.active(state)
        if not current:
            raise ValueError(service.stopped_message(repo))
        require(all(current[k] == v for k, v in settings.items()), "Service identity changed")
        instance = service.client(repo, current)
        if args.action in ("release", "confirm", "approve", "build"):
            repo.clean()
        if args.action == "review":
            request = instance.status().get("review")
            require(request, "No review request is pending")
            sys.stdout.buffer.write(request.encode())
            return None
        if args.action == "approve":
            result = approval(repo, settings, args, instance)
        elif args.action == "build":
            require(repo.profile == "scheduler", "Build applies to the signed Scheduler profile")
            result = instance.build()
        elif args.action == "confirm":
            require(repo.profile == "checks", "Receipt confirmation requires the checks profile")
            require(
                current["trusted"] and instance.status()["stage"] == "complete",
                "Complete independent review before confirming a receipt",
            )
            result = repository_receipt.compare(
                repo, args.receipt, instance.release(), requirements=args.requirements
            )
            repo.clean()
        elif args.action == "release":
            result = instance.release(args.merged)
            payload = repository_receipt.export(result)
            save(repo.session / "release.json", payload)
            if args.output:
                with args.output.open("xb") as output:
                    output.write(payload)
            result["release_file"] = str(repo.session / "release.json")
        elif args.action == "submit":
            result = instance.submit()
        else:
            result = instance.status()
        request = result.pop("review", None)
        if request:
            result["request_digest"] = digest(request.encode())
        return {
            "project": repo.project,
            "commit": repo.commit,
            "dashboard": f"http://127.0.0.1:{current['port']}/",
            "trusted": settings["trusted"],
            **result,
        }


def show(result, machine):
    if machine:
        print(json.dumps(result, sort_keys=True))
        return
    for name in (
        "project",
        "commit",
        "stage",
        "position",
        "claim",
        "role",
        "request_digest",
        "scope",
        "artifact",
        "merged",
        "release_file",
        "dashboard",
    ):
        if result.get(name) is not None:
            print(name.replace("_", " ").capitalize(), result[name])
    if result.get("stage") == "github":
        print("Pinned TrogonAI revision", result["revision"])
    if result.get("stage") == "instructions":
        repository_reproduce.show(result)
        return
    if result.get("stage") == "verified":
        print("Receipt matches the live journal at head", result["head"])
        for name, publication in result["guarantees"].items():
            print("Published", name, publication)
        if "trace" in result:
            repository_receipt.show_trace(result["trace"])
        return
    if result.get("stage") == "atlas-origin":
        repository_atlas_origin.show(result)
        return
    if result.get("stage") == "atlas-native-origin":
        repository_atlas_native_origin.show(result)
        return
    if result.get("stage") == "requirements":
        repository_requirements.show(result)
        return
    if result.get("stage") == "requirement-plan":
        repository_gap_plan.show(result)
        return
    if result.get("stage") == "evidence":
        repository_explain.show(result)
        return
    for tool in result.get("tools", []):
        print(
            "Ready" if tool["ready"] else "Blocked",
            tool["name"],
            tool["actual"],
            "required",
            tool["required"],
        )
        if tool["advice"]:
            print(" ", tool["advice"])
    if "order" in result:
        print("Advisory execution order")
        for name in result["order"]:
            print(name)
            for kind, group in result["bindings"].get(name, {}).items():
                if group:
                    print(" ", kind, group if isinstance(group, str) else ", ".join(group))
            if result["consumers"][name]:
                print("  consumers", ", ".join(result["consumers"][name]))
        for name in result["open_implications"]:
            print("Missing implication check for", name)
        print("Dependency declarations do not establish a combined guarantee")
    elif result.get("advisory"):
        print("Advisory comparison with", result["base"])
        for name in result["affected"]:
            print("Affected", name, ", ".join(result["reasons"][name]))
        for key in ("unchanged", "removed"):
            for name in result[key]:
                print(key.capitalize(), name)
        if rules := result.get("requirement_impact"):
            for name in rules["affected"]:
                print("Requirement needs review", name, ", ".join(rules["reasons"][name]))
            for name in rules["removed"]:
                print("Requirement removed", name)
            for name in rules["unchanged"]:
                print("Requirement inputs unchanged", name)
            print("Implementation correspondence remains unproved")
        print("Submission still requires a full check")
    for path in result.get("files", []):
        print("Created", path)
    if isinstance(result.get("checks"), list):
        for item in result["checks"]:
            print("Passed", item["id"], item["method"], item["digest"])
    if result.get("stage") == "reproduced":
        print("Reproduced report", result["report_digest"])
    elif result.get("request_digest"):
        print("Inspect with trogon verify review before approving the full request digest")
    elif result.get("stage") == "build":
        print("The enrolled builder can now run trogon verify build")
    elif result.get("stage") == "complete" and not result.get("release_file"):
        print("Run trogon verify release to recheck and export the receipt")
    elif result.get("stage") in ("processing", "implementation"):
        print("Check progress with trogon verify status")
    if result.get("stage") == "submitted" and not result.get("trusted"):
        print("Proposal only. Set --trust on the first submission of a new commit to enable approvals")
    if result.get("next"):
        print(result["next"])


if __name__ == "__main__":
    os.umask(0o077)
    try:
        options = parse()
        output = dispatch(options)
        if output is not None:
            if options.action == "check" and options.markdown:
                print(repository_explain.markdown(output))
            else:
                show(output, options.json)
            if output.get("stage") == "preflight" and not output["ready"]:
                sys.exit(1)
    except KeyboardInterrupt:
        sys.exit(130)
    except (json.JSONDecodeError, UnicodeError, KeyError, TypeError, AttributeError):
        sys.exit("Invalid verification settings, request or journal response")
    except ValueError as error:
        sys.exit(f"Verification stopped. {error}")
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Verification stopped. Check local tools and files ({type(error).__name__})")
