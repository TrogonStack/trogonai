"""Supervise one local verification journal and its dashboard per checkout."""

import json
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from http.client import HTTPConnection, HTTPException
from pathlib import Path

import dashboard
import repository_gap_plan
from integrations import harness_failure
from repository_project import HERE, TOOL, encode, lock, private, read, require, save
from repository_scheduler import Scheduler, environment, verify_signature


def native(command, env):
    response = subprocess.run(command, cwd=TOOL, env=env, capture_output=True, check=False, timeout=120)
    if response.returncode:
        raise ValueError("Verification service refused the operation. Check trust, evidence and journal state")
    return json.loads(response.stdout)


def broker_environment(url):
    require(re.fullmatch(r"nats://127\.0\.0\.1:[0-9]+", url), "Expected the private loopback broker")
    return dict(environment(), NATS_URL=url, NATS_TLS_DISABLED="true")


class Repository:
    def __init__(self, project, service):
        self.repo = project
        self.session = project.session
        self.service = service
        self.env = broker_environment(service["broker"])
        self.cli = [dashboard.CLI, "--project", project.project, "--incarnation", service["incarnation"]]

    def view(self):
        connection = HTTPConnection("127.0.0.1", self.service["port"], timeout=8)
        try:
            connection.request("GET", "/api/project")
            response = connection.getresponse()
            require(response.status == 200, "Dashboard cannot read the project")
            view = json.load(response)
        finally:
            connection.close()
        require(
            view["mode"] == "observe"
            and view["project"] == self.repo.project
            and view["incarnation"] == self.service["incarnation"],
            "Dashboard identity changed",
        )
        return view

    def status(self):
        view = self.view()
        summary = {
            "position": view["position"],
            "head": view["head"],
            "role": None,
            "claims": {k: v["status"] for k, v in view["proof"]["claims"].items()},
        }
        if view["withdrawn"] or any(row["refusal"] for row in view["receipts"]):
            return dict(summary, stage="blocked")
        current = self.session / "pending.json"
        if current.is_file():
            saved = json.loads(read(current))
            if saved["head"] == view["head"] and saved["incarnation"] == view["incarnation"]:
                return {**summary, **saved["step"]}
        return dict(summary, stage="resume" if view["position"] else "ready")

    def submit(self):
        self.repo.report()
        command = [
            *self.cli,
            "repository",
            "--report",
            self.session / "submission/report.json",
            "--reviewer",
            self.service["reviewer"],
        ]
        if self.service["trusted"]:
            command.extend(["--trust", self.session])
        step = native(command, self.env)
        view = self.view()
        require(view["position"] == step["position"], "Journal advanced during verification. Recheck status")
        if step.get("review"):
            request = json.loads(step["review"])
            require(
                request["head"] == view["head"]
                and request["role"] == step["role"]
                and request["policy"] == view["policy"]
                and request["incarnation"] == view["incarnation"]
                and request["command"]["project"] == self.repo.project,
                "Review does not match the live project",
            )
        save(
            self.session / "pending.json",
            encode({"step": step, "incarnation": view["incarnation"], "head": view["head"]}),
        )
        return self.status()

    def approve(self, document, signature):
        current = self.submit()
        role = current["role"]
        require(
            role in ("reviewer", "verifier") and current["review"].encode() == document,
            "Review changed. Inspect the latest request",
        )
        verify_signature(self.session / f"{role}.pub", document, signature)
        with tempfile.TemporaryDirectory(dir=self.session) as folder:
            request = Path(folder) / "review.json"
            detached = Path(folder) / "review.sig"
            request.write_bytes(document)
            detached.write_bytes(signature)
            native([*self.cli, "submit-review", role, request, detached], self.env)
        return self.submit()

    def release(self, merged=None):
        require(merged is None, "Merged Scheduler qualification requires the scheduler profile")
        status = self.submit()
        require(status["stage"] == "complete" and self.service["trusted"], "Independent review is incomplete")
        view = self.view()
        claims = view["proof"]["claims"]
        require(
            view["head"] == status["head"]
            and not view["withdrawn"]
            and set(claims) == {row["id"] for row in self.repo.checks}
            and all(row["reusable"] for row in claims.values()),
            "Missing reusable guarantee",
        )
        return {
            "stage": "complete",
            "scope": "published-guarantees",
            "project": self.repo.project,
            "commit": self.repo.commit,
            "tree": self.repo.tree,
            "head": view["head"],
            "position": view["position"],
            "incarnation": view["incarnation"],
            "policy": view["policy"],
            "guarantees": {k: v["publication"] for k, v in claims.items()},
            "report": self.repo.report(),
        }


def client(repo, service):
    require(
        service["commit"] == repo.commit and service["project"] == repo.project,
        "Dashboard belongs to a different commit. Stop it before switching revisions",
    )
    if repo.profile == "scheduler":
        return Scheduler(repo.root, repo.session, repo.project, service["reviewer"], service["port"])
    return Repository(repo, service)


def active(state):
    # The lock, not a PID from a previous boot, determines service ownership.
    try:
        with lock(state / "server.lock"):
            return None
    except ValueError:
        return json.loads(read(state / "server.json"))


def launch_problem(repo):
    if repo.profile != "scheduler":
        return None
    products = repo.session / "products"
    if not harness_failure.interrupted(products):
        return None
    reason = "Harness started but no candidate was recorded."
    if (products / "candidate.rs").exists():
        reason = "Harness left incomplete candidate receipts."
    try:
        launch = json.loads(read(products / "launch.json", 96))
        report = read(products / harness_failure.REPORT, 256)
        if isinstance(launch, str) and re.fullmatch(r"resume-[0-9a-f]{64}", launch):
            for phase in harness_failure.Phase:
                if report == encode(phase.record(launch)):
                    reason = phase.value
                    break
    except (OSError, ValueError):
        pass
    return (
        f"{reason} Preserve the session and investigate the Board assignment before starting a new project. "
        "Do not replay this launch."
    )


def stopped_message(repo):
    if repo.profile == "scheduler" and (repo.session / "candidate").exists():
        if not (repo.session / "source.receipt").exists():
            return (
                "The candidate has no source proof receipt. Run trogon verify submit to recover a completed proof. "
                "If proof collection was interrupted, inspect the retained checkout and controls."
            )
    elif problem := launch_problem(repo):
        return problem
    return "The dashboard is stopped. Run trogon verify submit to resume the saved journal"


def stop(state):
    info = active(state)
    if info:
        (state / "stop").touch()
        end = time.monotonic() + 40
        while time.monotonic() < end:
            if not active(state):
                return
            time.sleep(0.15)
        raise ValueError("The verification service is still shutting down")


def supervise(repo, port):
    session = repo.session
    settings = json.loads(read(session / "settings.json"))
    service = {**settings, "commit": repo.commit, "project": repo.project, "port": port}
    with lock(repo.state / "server.lock"), ExitStack() as stack:
        shutdown = repo.state / "stop"
        shutdown.unlink(missing_ok=True)
        processes = []

        def start(args, env):
            proc = stack.enter_context(dashboard.child(list(args), env))
            processes.append(proc)
            return proc

        if repo.profile == "scheduler":
            start(
                [
                    sys.executable,
                    "-IB",
                    HERE / "repository_cli.py",
                    repo.root,
                    "verify",
                    "_operator",
                    "--port",
                    str(port),
                ],
                dict(os.environ),
            )
        else:
            env = environment()
            path = session / "journal.json"
            data = session / "data"
            if path.exists():
                require((data / "jetstream").is_dir(), "Restore the original journal")
            else:
                require(not data.exists() and not (session / "pending.json").exists(), "Missing journal pin")
                private(data)
            ports = stack.enter_context(tempfile.TemporaryDirectory(dir=session))
            server = start(
                ["nats-server", "-js", "-a", "127.0.0.1", "-p", "-1", "-sd", data, "--ports_file_dir", ports],
                env,
            )
            service["broker"] = dashboard.broker_url(server, Path(ports))
            env = broker_environment(service["broker"])
            cli = [dashboard.CLI, "--project", repo.project]
            if not path.exists():
                save(path, encode(native([*cli, "init"], env)))
            service["incarnation"] = json.loads(read(path))["incarnation"]
            cli.extend(["--incarnation", service["incarnation"]])
            if settings["trusted"]:
                for role, actor in (("reviewer", settings["reviewer"]), ("verifier", "workflow-verifier")):
                    start([*cli, "serve-review", role, actor, role, session / f"{role}.pub"], env)
            command = [*cli, "dashboard", "--port", str(port)]
            if work := repository_gap_plan.dashboard_summary(repo):
                command.extend(["--repository-work", encode(work).decode()])
            start(command, env)

        instance = client(repo, service)
        deadline = time.monotonic() + 170
        while time.monotonic() < deadline and all(p.poll() is None for p in processes):
            if shutdown.exists():
                return
            try:
                instance.status()
                break
            except (OSError, ValueError, HTTPException):
                time.sleep(0.15)
        else:
            raise ValueError("Dashboard could not open the pinned journal")
        save(repo.state / "server.json", encode(service))
        while not shutdown.exists() and all(p.poll() is None for p in processes):
            time.sleep(0.25)


def check_service(repo, port):
    current = active(repo.state)
    if current:
        require(current["commit"] == repo.commit, "Run trogon verify stop before changing the active revision")
        require(port is None or port == current["port"], "Stop the running dashboard before changing ports")
        return current
    port = port or 9152
    with socket.socket() as probe:
        try:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            probe.bind(("127.0.0.1", port))
            probe.listen()
        except OSError as error:
            raise ValueError(f"Port {port} is in use. Stop the other dashboard or choose --port") from error
    return None


def start_service(repo, port):
    current = check_service(repo, port)
    if current:
        return current
    if problem := launch_problem(repo):
        raise ValueError(problem)
    port = port or 9152
    metadata = repo.state / "server.json"
    metadata.unlink(missing_ok=True)
    env = environment(
        "ATLAS_CHECKOUT", "VERIFY_MODEL_FILE", "VERIFY_SHARED_INCARNATION", "VERIFY_DASHBOARD_PROVIDERS"
    )
    if repo.profile == "scheduler" and env.get("VERIFY_SHARED_INCARNATION"):
        env.update({key: value for key, value in os.environ.items() if key.startswith("NATS_")})
    service = subprocess.Popen(
        [sys.executable, "-IB", HERE / "repository_cli.py", repo.root, "verify", "_serve", "--port", str(port)],
        cwd=TOOL,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    end = time.monotonic() + 180
    while time.monotonic() < end and service.poll() is None:
        if metadata.is_file():
            live = active(repo.state)
            if live:
                return live
        time.sleep(0.15)
    if service.poll() is None:
        service.send_signal(signal.SIGTERM)
        service.wait(timeout=45)
    raise ValueError(
        "Service startup failed. Check the original journal, proof tools and enrolled public files"
    )
