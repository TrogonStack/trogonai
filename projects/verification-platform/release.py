"""Run one signed Scheduler release on a private workstation."""

import argparse
import fcntl
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path
from urllib.parse import urlsplit

import dashboard
import diagnostics
from repository_project import read, unique

HERE = Path(__file__).resolve().parent
ADAPTER = HERE / "integrations"
ROOT = HERE.parents[1]
CLI = dashboard.CLI
ROLES = ("reviewer", "verifier", "design-reviewer", "code-reviewer", "release-owner")
RESUME = "rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs"


def require(value, reason):
    if not value:
        raise SystemExit(reason)


def record(path, payload):
    with tempfile.NamedTemporaryFile(dir=path.parent) as output:
        output.write(payload)
        output.flush()
        os.fsync(output.fileno())
        os.link(output.name, path, follow_symlinks=False)
        directory = os.open(path.parent, os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)


def run(cmd, *, cwd=ROOT, env=None, timeout=2400):
    result = subprocess.run(cmd, cwd=cwd, env=env, timeout=timeout, check=True, stdout=subprocess.PIPE)
    return result.stdout


def signed_review(session, progress, env, verify):
    role = progress["role"]
    require(role in ROLES, "Unknown review role")
    content = progress["review"].encode()
    document = json.loads(content)
    name = document["command"]["id"]
    require(re.fullmatch("wf-[a-z-]+", name) and type(document["head"]) is int and document["head"] > 0
            and document["role"] == role and document["actor"] == progress["reviewer"], "Unexpected review request")
    path = session / "reviews" / f"{name}-{document['head']}.json"
    if not path.exists():
        record(path, content)
        print(f"Waiting for {role} to sign {path.name}", flush=True)
    require(not path.is_symlink() and path.read_bytes() == content, "Review file changed")
    signature = path.with_suffix(".json.sig")
    if not signature.exists():
        return False
    require(not signature.is_symlink() and signature.is_file(), "Expected a detached signature")
    run([*verify, "submit-review", role, path, signature], env=env, timeout=45)
    return True


def git(*args, cwd=ROOT):
    return run(["git", *args], cwd=cwd).decode().strip()


def recover_source(session, packet):
    """Finish an interrupted publication using the trusted builder's read-only inspection."""
    evidence = session / "candidate-evidence"
    checkout = session / "candidate"
    require(checkout.is_dir() and not checkout.is_symlink() and not evidence.is_symlink(),
            "Restore the original candidate checkout and evidence")

    def latest():
        found, truncated = diagnostics.newest(evidence)
        require(not truncated and "scheduler-proof" in found,
                "Inspect the retained candidate and complete its source proof before resuming")
        return found["scheduler-proof"]

    stamp, key = latest()
    inspected = json.loads(run([
        sys.executable, "-B", ADAPTER / "build.py", "inspect", "--checkout", checkout,
        "--products", session / "products", "--evidence", evidence, "--source", key,
        "--revision", packet["revision"], "--candidate-digest", packet["candidate_digest"],
    ]), object_pairs_hook=unique)
    require(inspected["receipt"] == key and inspected["producer"] == "scheduler-proof"
            and inspected["changed"] == [] and inspected["inputs"][RESUME] == packet["candidate_digest"]
            and latest() == (stamp, key), "Candidate proof changed during recovery")
    record(session / "source.receipt", key.encode())


def prove(session, packet, *, recover_only=False):
    evidence = session / "candidate-evidence"
    checkout = session / "candidate"
    revision = packet["revision"]
    require(git("rev-parse", "HEAD") == revision, "Trusted revision changed")
    if recover_only or checkout.exists() or checkout.is_symlink():
        return recover_source(session, packet)
    git("clone", "--quiet", "--no-checkout", "--shared", str(ROOT), str(checkout))
    git("remote", "remove", "origin", cwd=checkout)
    git("checkout", "--quiet", "--detach", revision, cwd=checkout)
    candidate = (session / "products/candidate.rs").read_bytes()
    require(hashlib.sha256(candidate).hexdigest() == packet["candidate_digest"], "Submitted bytes changed")
    (checkout / RESUME).write_bytes(candidate)
    git("add", "--", RESUME, cwd=checkout)
    git("-c", "core.hooksPath=/dev/null", "commit", "--no-gpg-sign", "-s", "-m", "feat(scheduler): compare retries by schedule identity", cwd=checkout)
    require(git("diff", "--name-only", revision, "HEAD", cwd=checkout) == RESUME,
            "Candidate includes other edits")
    print("Checking the committed candidate with the Scheduler proof and mutation controls", flush=True)
    env = {key: value for key, value in os.environ.items()
           if key in {"PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "AENEAS_DIR", "TMPDIR", "CARGO_BUILD_JOBS"}}
    run(["mise", "exec", "github:leanprover/lean4@4.35.0-rc4", "--", "python3", "-B",
         checkout / "projects/scheduler-proof/verify.py"], env=env)
    result = json.loads(run([sys.executable, "-B", checkout / "projects/verification-platform/evidence.py",
                             "--store", evidence, "run", "scheduler-proof", "--timeout", "1800"], cwd=checkout, env=env))
    record(session / "source.receipt", result["receipt"].encode())


def available(view, project, incarnation):
    if not view or view.get("mode") != "operator" or view.get("project") != project:
        return False
    step = view.get("progress") or {}
    return (view["incarnation"] == incarnation and not view["busy"] and not view["withdrawn"]
            and step.get("position") == view["position"] and not any(r["held"] for r in view["lifecycle"])
            and bool(view["receipts"]) and not view["receipts"][-1]["refusal"])


def operate(args, env, verify, incarnation, children):
    session = args.release_dir
    reports = session / "reports"
    while all(p.poll() is None for p in children):
        time.sleep(1)
        view = dashboard.request(args.port)
        if not available(view, args.project, incarnation):
            continue
        step = view["progress"]
        stage = step["stage"]
        if step.get("review"):
            if not signed_review(session, step, env, verify):
                continue
            view = dashboard.request(args.port)
            require(view and view["incarnation"] == incarnation and view["project"] == args.project,
                    "Reconnect the original dashboard")
        elif stage in ("implementation", "source-proof") and view["receipts"][-1]["event"] == "ImplementationRequested":
            recovering = stage == "source-proof"
            request = step.get("request_ref")
            require(isinstance(request, str) and re.fullmatch("[a-f0-9]{64}", request),
                    "Missing approved implementation request")
            command = [sys.executable, "-B", ADAPTER / "products.py", "inspect" if recovering else "run",
                       "--state", session / "products", "--project", args.project, "--request", request]
            if not recovering:
                print("Running the approved Board assignment with local Harness tools", flush=True)
                command.extend(["--model-file", args.model_file])
            packet = json.loads(run(command), object_pairs_hook=unique)
            require(packet["request_ref"] == request and packet["provider"] == "harness"
                    and packet["project"] == args.project and packet["complete"] is True,
                    "Wrong implementation packet")
            current = dashboard.request(args.port)
            require(available(current, args.project, incarnation) and current["position"] == view["position"]
                    and current["progress"]["stage"] == stage and current["progress"].get("request_ref") == request,
                    "Review the changed project before proving this candidate")
            if not (session / "source.receipt").exists():
                prove(session, packet, recover_only=recovering)
        elif stage == "build":
            request = session / "request.json"
            if not request.exists():
                record(request, json.dumps(step["build"], sort_keys=True, separators=(",", ":")).encode())
                print("Waiting for the builder to compile and sign request.json", flush=True)
            require(json.loads(request.read_bytes()) == step["build"], "Build request changed")
            if not (session / "build/provenance.json").is_file():
                continue
        elif stage == "complete" and args.providers and not reports.exists():
            require(view["receipts"][-1]["event"] == "DeploymentCompleted" and not view["route_expired"]
                    and (view["target"] or {}).get("phase") == "routed", "Missing release authority")
            reports.mkdir(mode=0o700)
            provider = {k: v for k, v in os.environ.items() if not k.startswith(("REPORT_", "NATS_", "SSH_"))}
            provider.update(REPORT_PROJECT=args.project, REPORT_INCARNATION=incarnation,
                            REPORT_TARGET_ROOT=str(session / "target"), REPORT_ROUTE_PORT=str(args.port),
                            REPORT_ARCHIVE_DIR=str(reports))
            run(["bash", ADAPTER / "report-live.sh", "both"], env=provider)
            record(reports / "finished", b"completed")
            print("Provider receipts saved", flush=True)
            continue
        else:
            continue
        require(dashboard.request(args.port, view), "Workflow stopped. Inspect the inputs and journal before resuming.")
    raise SystemExit("One of the release services stopped. Inspect before resuming.")


def validate_trust(session):
    expected = (session / "issuer.sha256").read_text().strip()
    der = run(["openssl", "pkey", "-pubin", "-in", session / "issuer.pem", "-outform", "DER"])
    require(hashlib.sha256(der).hexdigest() == expected, "Atlas issuer differs from the approved fingerprint")
    identities = set()
    for role in ("reviewer", "verifier", "builder"):
        path = session / f"{role}.pub"
        require(0 < path.stat().st_size <= 8192
                and re.fullmatch(rb"ssh-ed25519 [A-Za-z0-9+/=]+(?: [^\r\n]*)?\n?", path.read_bytes()),
                f"Expected one Ed25519 public key for {role}")
        identity = run(["ssh-keygen", "-lf", path]).split()[1]
        require(identity not in identities, "Reviewer, verifier and builder need separate identities")
        identities.add(identity)


def shared_account(environ):
    names = ("NATS_URL", "NATS_CREDS", "NATS_CA")
    require(all(environ.get(name) for name in names) and not environ.get("NATS_TLS_DISABLED"),
            "Shared releases require TLS, a trusted CA and an operator credentials file")
    for endpoint in environ["NATS_URL"].split(","):
        url = urlsplit(endpoint)
        require(url.scheme == "tls" and url.hostname and url.port and url.username is None
                and not url.query and not url.fragment and not url.path,
                "Use tls://host:port for every NATS server without embedded credentials")
    for name in ("NATS_CREDS", "NATS_CA"):
        path = Path(environ[name])
        require(path.is_absolute() and path.is_file(), f"Set {name} to a mounted file")
    return {name: environ[name] for name in names}


class DesignUnavailable(ValueError):
    """Safe recovery guidance for the operator and repository CLI."""


def journal_config(session, project, store):
    manifest = session / "journal.json"
    advice = "Restore the original journal, pinned scheduler-journal receipt and matching inputs before resuming."
    try:
        if session.is_symlink():
            raise ValueError
        try:
            manifest.lstat()
        except FileNotFoundError:
            if any((session / path).exists() for path in ("data", "target", "reviews")):
                raise ValueError
            advice = ('Collect current scheduler-journal evidence with '
                      'mise run --skip-tools verification:prepare-dashboard "$ATLAS_CHECKOUT" --signed')
            return {"project": project, "design": diagnostics.current_scheduler_design(store, None)}
        config = json.loads(read(manifest, 16384), object_pairs_hook=unique)
        if config["project"] != project or not isinstance(config["incarnation"], str) or not config["incarnation"]:
            raise ValueError
        diagnostics.current_scheduler_design(store, config)
        return config
    except diagnostics.INVALID:
        raise DesignUnavailable(advice) from None


def launch(args):
    session = args.release_dir
    config = journal_config(session, args.project, args.evidence)
    restarting = "incarnation" in config
    shared = args.shared_incarnation
    transport = shared_account(os.environ) if shared else {}
    # Only the trusted journal clients receive the operator connection settings.
    for name in list(os.environ):
        if name.startswith(("NATS_", "SSH_")):
            os.environ.pop(name)
    script = [sys.executable, "-B", ADAPTER / "products.py"]
    design = json.loads(run([*script, "design", "--state", session / "products", "--project", args.project,
                             "--atlas", args.atlas, "--model-file", args.model_file, "--bundle",
                             session / "atlas.json", "--issuer", session / "issuer.pem"]))
    require(design["issuer_digest"] == (session / "issuer.sha256").read_text().strip(),
            "The Atlas export does not match the approved issuer")
    manifest = session / "journal.json"
    data = session / "data"
    if restarting:
        require(config.get("shared") == shared and (not shared or config["incarnation"] == shared)
                and config["project"] == args.project and (not shared) == data.is_dir()
                and (session / "target").is_dir(),
                "Restore the previous session and original project")
    else:
        require(not data.exists() and not (session / "target").exists(), "Missing original journal pin")
        if shared:
            config.update(shared=shared, incarnation=shared)
        else:
            data.mkdir()
        (session / "target").mkdir()
        (session / "reviews").mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith(("NATS_", "SSH_"))}
    verify = [CLI, "--project", args.project]
    with ExitStack() as stack:
        ports = stack.enter_context(tempfile.TemporaryDirectory(dir=session))
        children = []

        def start(command):
            children.append(stack.enter_context(dashboard.child(command, env)))
            return children[-1]

        if shared:
            env.update(transport)
            verify.extend(["--replicas", "3"])
            prior = json.loads(run([*verify, "--incarnation", shared, "inspect"], env=env))
            require(restarting or prior["position"] == 0, "Shared release project already exists")
        else:
            broker = start(["nats-server", "-js", "-a", "127.0.0.1", "-p", "-1", "-sd", data,
                            "--ports_file_dir", ports])
            env.update(NATS_URL=dashboard.broker_url(broker, Path(ports)), NATS_TLS_DISABLED="true")
            if not restarting:
                config.update(json.loads(run([*verify, "init"], env=env)))
        if not restarting:
            record(manifest, json.dumps(config).encode())
        verify.extend(["--incarnation", config["incarnation"]])
        for role in (() if shared else ROLES):
            verifier = role == "verifier"
            actor = "workflow-verifier" if verifier else args.reviewer
            key = session / ("verifier.pub" if verifier else "reviewer.pub")
            start([*verify, "serve-review", role, actor, role, key])
        command = [*verify, "dashboard", "--port", str(args.port)]
        if args.providers:
            for name in ("wasmcloud", "kubernetes"):
                command.extend(["--report-archive", session / f"reports/{name}.json"])
        start([*command, "operate", "--root", session / "target", "--reviewer", args.reviewer, "--design",
               config["design"], "--products", session / "products", "--checkout", session / "candidate",
               "--evidence", args.evidence, "--release-dir", session])
        print(f"Signed release at http://127.0.0.1:{args.port}/", flush=True)
        operate(args, env, verify, config["incarnation"], children)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release-dir", required=True, type=Path)
    parser.add_argument("--project", required=True)
    parser.add_argument("--reviewer", required=True)
    parser.add_argument("--atlas", required=True, type=Path)
    parser.add_argument("--model-file", required=True, type=Path)
    parser.add_argument("--evidence", type=Path, default=HERE.parents[1] / ".trogonai/verification/evidence")
    parser.add_argument("--port", type=int, default=9151)
    parser.add_argument("--providers", action="store_true")
    parser.add_argument("--shared-incarnation", help="Use an existing three-replica account and external review writers")
    args = parser.parse_args()
    require(re.fullmatch("[a-z][a-z0-9-]{0,62}", args.project) and not args.project.startswith("rehearsal-")
            and 1024 <= args.port <= 65535, "Use a release project and an unprivileged port")
    require(re.fullmatch("[a-z0-9_][a-z0-9_-]{0,95}", args.reviewer)
            and args.reviewer != "operator" and not args.reviewer.startswith(("workflow-", "rehearsal-")),
            "Use the independent reviewer's account name")
    require(args.shared_incarnation is None or
            (args.shared_incarnation.strip() and not args.providers and args.project != "signed-test"),
            "Use an existing journal pin, a dedicated project and no local provider fixtures in shared mode")
    os.umask(0o077)
    session = args.release_dir.absolute()
    args.release_dir = session
    args.evidence = args.evidence.absolute()
    require(not session.is_symlink() and session.is_dir() and session.stat().st_uid == os.getuid()
            and not session.stat().st_mode & 0o077 and not any(p.is_symlink() for p in session.iterdir()),
            "Use a private release directory without links")
    for name in ("atlas.json", "issuer.pem", "issuer.sha256", "reviewer.pub", "verifier.pub", "builder.pub"):
        require((session / name).is_file(), f"Missing trusted release input {name}")
    validate_trust(session)
    with (session / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        launch(args)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, dashboard.stop)
    try:
        main()
    except KeyboardInterrupt:
        pass
    except DesignUnavailable as error:
        sys.exit(str(error))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"Release paused ({type(error).__name__}). Preserve this directory for inspection.")
