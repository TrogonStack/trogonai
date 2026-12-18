"""Drive the local owner adapters only after the corresponding decision commits."""

import json
import os
import subprocess
import sys
from http.client import HTTPConnection, HTTPException
from pathlib import Path

HERE = Path(__file__).resolve().parent


def products(operation, state, project, atlas):
    command = [
        sys.executable,
        "-B",
        HERE / "integrations/products.py",
        operation,
        "--state",
        state,
        "--project",
        project,
        "--atlas",
        atlas,
    ]
    result = subprocess.run(command, stdout=subprocess.PIPE, check=False)
    if result.returncode:
        raise SystemExit(
            "Product adapter stopped. Preserve the session and check the recorded step."
        )
    return json.loads(result.stdout)


def request(port, action=None):
    """Only the local reconciliation command is automated. Reviews always need a decision."""
    conn = HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        if action is None:
            conn.request("GET", "/api/project")
        else:
            conn.request(
                "POST",
                "/api/action",
                json.dumps(
                    {
                        "intent": "resume",
                        "project": action["project"],
                        "incarnation": action["incarnation"],
                        "stage": action["progress"]["stage"],
                        "position": action["position"],
                    }
                ),
                {
                    "Content-Type": "application/json",
                    "Origin": f"http://127.0.0.1:{port}",
                    "X-Verification-Action": "review",
                },
            )
        response = conn.getresponse()
        if action is not None:
            return response.status == 204
        if response.status == 200:
            return json.load(response)
        return None
    except (HTTPException, OSError, ValueError):
        return None
    finally:
        conn.close()


def permitted(view, stage, project):
    event = {
        "implementation": "ImplementationRequested",
        "complete": "DeploymentCompleted",
    }[stage]
    step = view.get("progress") or {}
    return (
        view.get("mode") == "rehearsal"
        and view.get("project") == project
        and not view.get("busy")
        and step.get("stage") == stage
        and step.get("position") == view["position"]
        and not view["withdrawn"]
        and not any(row["held"] for row in view["lifecycle"])
        and bool(view["receipts"])
        and view["receipts"][-1]["event"] == event
        and not view["receipts"][-1]["refusal"]
        and (
            stage == "implementation"
            or (
                not view.get("route_expired")
                and (view.get("target") or {}).get("phase") == "routed"
            )
        )
    )


class Adapters:
    def __init__(self, args, session, project, packets):
        self.project = project
        self.args = args
        self.packets = packets
        self.reports = session / "reports"
        self.pending = False
        if args.atlas:
            design = products("design", packets, project, args.atlas)
            self.pending = not design["complete"]
        if args.providers:
            args.report_archive.extend(
                self.reports / f"{name}.json" for name in ("wasmcloud", "kubernetes")
            )
        self.dispatch = args.providers and not self.reports.exists()

    def reconcile(self, incarnation):
        if not (self.pending or self.dispatch):
            return
        view = request(self.args.port)
        if not view or view.get("incarnation") != incarnation:
            return
        if self.pending and permitted(view, "implementation", self.project):
            print(
                "Design approved. Running Board, Harness and Scheduler controls.",
                flush=True,
            )
            products("run", self.packets, self.project, self.args.atlas)
            self.pending = False
            request(self.args.port, view)
        elif self.dispatch and permitted(view, "complete", self.project):
            # A crash after provider dispatch is ambiguous. A restart reads retained
            # receipts only and never substitutes a fresh schedule for the old one.
            self.reports.mkdir(mode=0o700)
            self.dispatch = False
            env = dict(
                os.environ,
                REPORT_ARCHIVE_DIR=str(self.reports),
                REPORT_REHEARSAL_PORT=str(self.args.port),
                REPORT_PROJECT=self.project,
                REPORT_INCARNATION=incarnation,
            )
            env.pop("REPORT_DASHBOARD_PORT", None)
            result = subprocess.run(
                ["bash", HERE / "integrations/report-live.sh", "both"],
                env=env,
                check=False,
            )
            if result.returncode:
                print(
                    "Provider outcome incomplete. Inspect the retained reports before running another session.",
                    file=sys.stderr,
                )
