"""Drive a signed Scheduler release through its existing loopback operator."""

import json
import os
import re
import sys
import tempfile
import time
from dataclasses import dataclass
from http.client import HTTPConnection, HTTPException
from pathlib import Path

import release
from integrations.local import Rejected, run
from repository_project import digest, encode, read, require, unique

TOOLS = {
    "PATH",
    "HOME",
    "TMPDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "AENEAS_DIR",
    "CARGO_BUILD_JOBS",
    "CI",
    "GITHUB_ACTIONS",
    "BUILD_WORKSPACE_DIRECTORY",
    "DOCKER_HOST",
}


def environment(*extra):
    return {k: v for k, v in os.environ.items() if k in TOOLS or k in extra}


def verify_signature(public, document, signature):
    key = read(public, 8192).strip()
    require(
        re.fullmatch(rb"ssh-ed25519 [A-Za-z0-9+/=]+(?: [^\r\n]*)?", key), "Expected a single Ed25519 public key"
    )
    require(0 < len(signature) <= 4096, "Invalid signature size")
    with tempfile.TemporaryDirectory() as folder:
        allow = Path(folder) / "allowed"
        detached = Path(folder) / "signature"
        allow.write_bytes(b"approver " + b" ".join(key.split()[:2]) + b"\n")
        detached.write_bytes(signature)
        try:
            run(
                [
                    "ssh-keygen",
                    "-Y",
                    "verify",
                    "-n",
                    "trogon-verification-review-v1",
                    "-f",
                    allow,
                    "-I",
                    "approver",
                    "-s",
                    detached,
                ],
                env={"PATH": os.environ["PATH"], "HOME": folder},
                data=document,
            )
        except Rejected as error:
            raise Rejected("The signature does not match this role and request") from error


def review_path(session, view):
    step = view["progress"]
    request = json.loads(step["review"], object_pairs_hook=unique)
    name = request["command"]["id"]
    require(
        step["role"] in release.ROLES
        and request["role"] == step["role"]
        and request["actor"] == step["reviewer"]
        and request["command"]["project"] == view["project"]
        and request["incarnation"] == view["incarnation"]
        and request["policy"] == view["policy"]
        and type(request["head"]) is int
        and request["head"] == view["head"] > 0
        and re.fullmatch("wf-[a-z-]+", name),
        "Review does not match this project, role and head",
    )
    directory = session / "reviews"
    require(directory.is_dir() and not directory.is_symlink(), "Missing private review directory")
    return directory / f"{name}-{request['head']}.json"


def qualify(checkout, store, request, tree):
    def git(*args):
        return (
            run(
                ["git", "--no-replace-objects", "-c", "core.fsmonitor=false", *args],
                cwd=checkout,
                env=environment(),
            )
            .decode()
            .strip()
        )

    require(
        Path(git("rev-parse", "--show-toplevel")).resolve() == checkout
        and git("rev-parse", "HEAD^{tree}") == tree
        and not git("status", "--porcelain=v1", "--untracked-files=normal")
        and all(line.startswith("H ") for line in git("ls-files", "-v").splitlines()),
        "Use a clean merged checkout of the signed build tree",
    )
    commit = git("rev-parse", "HEAD")
    script = Path("projects/verification-platform/merged.py")
    require(
        read(checkout / script, 256 << 10) == read(release.ROOT / script, 256 << 10),
        "Merged qualification runner has changed",
    )
    report = json.loads(
        run(
            [
                sys.executable,
                "-B",
                script,
                "run",
                "--base",
                request["revision"],
                "--merged",
                commit,
                "--candidate",
                request["candidate_digest"],
                "--store",
                store,
            ],
            cwd=checkout,
            env=environment(),
            timeout=10800,
        ),
        object_pairs_hook=unique,
    )
    receipt = report.pop("receipt")
    require(
        report["base"] == request["revision"]
        and report["merged"] == commit
        and report["candidate"] == request["candidate_digest"]
        and report["tree"] == tree
        and digest(encode(report)) == receipt
        and read(store / receipt, 32768) == encode(report),
        "Merged qualification does not match this release",
    )
    return {"merged": commit, "receipt": receipt}


def check_scheduler_inputs():
    for name, relative in (("ATLAS_CHECKOUT", "rsworkspace"), ("AENEAS_DIR", ""), ("VERIFY_MODEL_FILE", None)):
        path = Path(os.environ.get(name, ""))
        require(
            path.is_absolute() and ((path / relative).is_dir() if relative is not None else path.is_file()),
            f"Set {name} to an existing absolute path",
        )
    require(
        not (
            os.environ.get("VERIFY_SHARED_INCARNATION") and os.environ.get("VERIFY_DASHBOARD_PROVIDERS") == "1"
        ),
        "Provider exercises require an isolated release",
    )


@dataclass(frozen=True)
class Scheduler:
    root: Path
    session: Path
    project: str
    reviewer: str
    port: int

    def serve(self):
        require(self.root.resolve() == release.ROOT, "Launch from the trusted Scheduler checkout")
        check_scheduler_inputs()
        args = [
            sys.executable,
            "-Bu",
            str(release.HERE / "release.py"),
            "--release-dir",
            str(self.session),
            "--project",
            self.project,
            "--reviewer",
            self.reviewer,
            "--port",
            str(self.port),
            "--atlas",
            os.environ["ATLAS_CHECKOUT"],
            "--model-file",
            os.environ["VERIFY_MODEL_FILE"],
        ]
        shared = os.environ.get("VERIFY_SHARED_INCARNATION")
        if shared:
            args.extend(["--shared-incarnation", shared])
        if os.environ.get("VERIFY_DASHBOARD_PROVIDERS") == "1":
            require(not shared, "Provider exercises require an isolated release")
            args.append("--providers")
        os.chdir(self.root)
        os.execve(sys.executable, args, {k: v for k, v in os.environ.items() if not k.startswith("SSH_")})

    def _http(self, endpoint, data=None):
        connection = HTTPConnection("127.0.0.1", self.port, timeout=240 if data else 15)
        try:
            if data is None:
                connection.request("GET", endpoint)
            else:
                connection.request(
                    "POST",
                    endpoint,
                    encode(data),
                    headers={
                        "Content-Type": "application/json",
                        "Origin": f"http://127.0.0.1:{self.port}",
                        "X-Verification-Action": "review",
                    },
                )
            response = connection.getresponse()
            if data is None and response.status == 200:
                return json.load(response, object_pairs_hook=unique)
            require(
                data is not None and response.status == 204,
                "Operator refused this action. Check the current release and evidence",
            )
        except (HTTPException, OSError) as error:
            raise Rejected("Operator unavailable. Check status before retrying") from error
        finally:
            connection.close()

    def _view(self):
        journal = json.loads(read(self.session / "journal.json", 16384), object_pairs_hook=unique)
        view = self._http("/api/project")
        require(
            view["mode"] == "operator"
            and view["project"] == journal["project"] == self.project
            and view["incarnation"] == journal["incarnation"],
            "Wrong operator or journal",
        )
        return view

    def _request(self, view):
        request = json.loads(read(self.session / "request.json", 16384), object_pairs_hook=unique)
        require(
            request["project"] == self.project
            and request["incarnation"] == view["incarnation"]
            and request["policy"] == view["policy"],
            "Build request differs from the active journal",
        )
        return request

    def _status(self, view):
        step = view["progress"]
        blocked = (
            view["withdrawn"]
            or view["route_expired"]
            # The deployment event can arrive before the operator finishes installing the target.
            or (view["target_unavailable"] and not view["busy"])
            or any(row["held"] for row in view["lifecycle"])
            or (view["receipts"] and view["receipts"][-1]["refusal"])
        )
        state = {
            "project": self.project,
            "incarnation": view["incarnation"],
            "position": view["position"],
            "head": view["head"],
            "busy": view["busy"],
            "role": None,
            "review": None,
        }
        if blocked:
            return dict(state, stage="blocked")
        if view["busy"] or (step and step["position"] != view["position"]):
            return dict(state, stage="processing", busy=True)
        if not step:
            return dict(state, stage="resume" if view["position"] else "ready")
        if step["stage"] == "build":
            # The operator persists the request on its next pass after the journal advances.
            path = self.session / "request.json"
            if not path.exists() and not path.is_symlink():
                return dict(state, stage="processing", busy=True)
            require(self._request(view) == step["build"], "Operator build request changed")
        if step.get("review"):
            actor = "workflow-verifier" if step["role"] == "verifier" else self.reviewer
            require(step["reviewer"] == actor, "Unexpected reviewer")
            review_path(self.session, view)
        return {**state, **step}

    def status(self):
        return self._status(self._view())

    def submit(self):
        view = self._view()
        status = self._status(view)
        require(status["stage"] != "blocked" and not status["busy"], "Workflow blocked or in progress")
        if status["stage"] in ("ready", "resume"):
            self._http(
                "/api/action",
                {
                    "project": self.project,
                    "incarnation": view["incarnation"],
                    "intent": "resume",
                    "position": view["position"],
                    "stage": "",
                },
            )
            return self.status()
        return status

    def _advanced(self, head):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            current = self.status()
            if current["busy"] or current["head"] != head or current["stage"] == "blocked":
                return current
            time.sleep(0.2)
        raise Rejected("The operator has not advanced. Inspect its status before retrying")

    def approve(self, document: bytes, signature: bytes):
        view = self._view()
        status = self._status(view)
        require(status["review"] and status["review"].encode() == document, "No matching pending review")
        path = review_path(self.session, view)
        role = "verifier" if status["role"] == "verifier" else "reviewer"
        verify_signature(self.session / f"{role}.pub", document, signature)
        require(self.status() == status, "Review changed during signature verification")
        if path.exists() or path.is_symlink():
            require(read(path, 256 << 10) == document, "Operator review file changed")
        destination = path.with_suffix(".json.sig")
        with tempfile.NamedTemporaryFile(dir=path.parent) as temp:
            temp.write(signature)
            temp.flush()
            os.fsync(temp.fileno())
            try:
                os.link(temp.name, destination)
            except FileExistsError:
                require(read(destination, 4096) == signature, "Another signature is already pending")
        return self._advanced(view["head"])

    def _artifact(self, action, request, output):
        env = environment("SSH_AUTH_SOCK") if action == "compile" else environment()
        response = run(
            [
                sys.executable,
                "-B",
                release.ADAPTER / "build.py",
                action,
                "--products",
                self.session / "products",
                "--evidence",
                self.session / "candidate-evidence",
                "--checkout",
                self.session / "candidate",
                "--output",
                output,
                "--builder-key",
                self.session / "builder.pub",
                "--request",
                "-",
            ],
            cwd=self.root,
            env=env,
            data=encode(request),
            timeout=3000,
        )
        statement = json.loads(response, object_pairs_hook=unique)["statement"]
        require(statement["request"] == request, "Build substituted a different request")
        return statement

    def build(self):
        view = self._view()
        status = self._status(view)
        require(status["stage"] == "build" and status.get("build"), "No pending build")
        require(os.environ.get("SSH_AUTH_SOCK"), "Run build with the builder's SSH agent")
        request = status["build"]
        destination = self.session / "build"
        require(not destination.exists() and not destination.is_symlink(), "Inspect the existing build first")
        with tempfile.TemporaryDirectory(dir=self.session) as tmp:
            output = Path(tmp) / "output"
            self._artifact("compile", request, output)
            require(self.status() == status, "Build request changed. The result was not submitted")
            output.rename(destination)
        return self._advanced(view["head"])

    def release(self, merged: Path | None = None):
        view = self._view()
        status = self._status(view)
        target = view["target"]
        require(
            status["stage"] == "complete"
            and view["receipts"]
            and view["receipts"][-1]["event"] == "DeploymentCompleted"
            and target
            and target["passed"]
            and target["phase"] == "routed"
            and target["expires_at"] > time.time(),
            "An active, completed local qualification is required",
        )
        request = self._request(view)
        output = self.session / "build"
        statement = self._artifact("verify", request, output)
        pins = [
            p["digest"]
            for receipt, event in zip(view["receipts"], view["events"], strict=True)
            if receipt["event"] == "BuildRecorded"
            for p in event["pins"]
        ]
        require(
            statement["artifact"] == target["artifact_ref"]
            and pins == [statement["artifact"], digest(read(output / "provenance.json", 32768))],
            "Signed artifact differs from the recorded build",
        )
        qualification = {}
        if merged:
            checkout = merged.resolve()
            require(
                checkout not in (self.root.resolve(), (self.session / "candidate").resolve()),
                "Use a separate checkout for the merged revision",
            )
            qualification = qualify(checkout, self.session / "merged", request, statement["tree"])
        pin = {
            "project": self.project,
            "incarnation": view["incarnation"],
            "position": view["position"],
            "artifact": statement["artifact"],
            "generation": target["generation"],
            "deployment": target["deployment_ref"],
            "expires_at": target["expires_at"],
        }
        require(self.status() == status, "Project changed during release qualification")
        self._http("/api/scheduler/route", pin)
        return dict(
            pin,
            **qualification,
            stage="complete",
            scope="local-qualification",
            tree=statement["tree"],
            commit=request["commit"],
            base=request["revision"],
            candidate=request["candidate_digest"],
        )
