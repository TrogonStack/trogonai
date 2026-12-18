"""Opt-in promotion of a real signed test release, using disposable identities and loopback only."""

import json
import subprocess
import sys
import time
from contextlib import ExitStack
from urllib.request import urlopen

from local import BIN, ROOT, digest, port, require, run

sys.path.insert(0, str(ROOT / "projects/verification-platform"))
try:
    import dashboard
finally:
    sys.path.pop(0)


def wait_for(process, predicate, seconds=60):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        require(process.poll() is None, "service stopped before readiness")
        try:
            if value := predicate():
                return value
        except (OSError, ValueError):
            pass
        time.sleep(0.25)
    raise TimeoutError("service did not become ready")


def promote(test, pin):
    session = test.session
    checkout = session / "candidate"
    request = json.loads((session / "request.json").read_bytes())
    output = session / "merged"
    print("Checking the committed tree with all merged producers", flush=True)
    report = json.loads(subprocess.run([
        sys.executable, "-B", "projects/verification-platform/merged.py", "run",
        "--base", request["revision"], "--merged", request["commit"],
        "--candidate", request["candidate_digest"], "--store", output,
    ], cwd=checkout, env=test.env, check=True, stdout=subprocess.PIPE, timeout=10800).stdout)
    with ExitStack() as stack:
        env = test.env.copy()

        def start(*args, environment=env):
            return stack.enter_context(dashboard.child(list(args), environment))

        server = start("nats-server", "-js", "-a", "127.0.0.1", "-p", "-1", "-sd",
                       session / "data", "--ports_file_dir", session)
        env.update(NATS_URL=dashboard.broker_url(server, session), NATS_TLS_DISABLED="true")
        cli = [BIN / "trogon-verification", "--project", "signed-test", "--incarnation", pin["incarnation"]]
        directory = session / "verified"
        directory.mkdir()
        route = directory / "route.json"
        address = port()
        sidecar = [*cli, "serve-route", "--port", str(address), "--directory", directory, "--trust", session]
        public = session / "publisher.pub"
        writer = start(*cli, "serve-review", "publisher", "route-publisher", "publisher", public)

        def sign(expiry):
            document = session / f"promotion-{expiry}.json"
            subprocess.run([*cli, "prepare-route", "--trust", session, "--target", "scheduler-test",
                            "--merged", request["commit"], "--store", output, "--receipt", report["receipt"],
                            "--expires-at", str(expiry), "--output", document],
                           cwd=checkout, env=env, check=True, timeout=1800)
            signature = document.with_suffix(".sig")
            signature.write_bytes(run(["ssh-keygen", "-Y", "sign", "-n", "trogon-verification-review-v1",
                                       "-f", public], data=document.read_bytes(),
                                      env=dict(env, SSH_AUTH_SOCK=test.agents["publisher"])))
            submit = [*cli, "submit-review", "publisher", document, signature]
            receipt = json.loads(run(submit, env=env))
            test.assertEqual(receipt["event"], "RouteAuthorized")
            test.assertEqual(receipt, json.loads(run(submit, env=env)))
            test.assertIsNone(writer.poll())

        expires = int(time.time()) + 3600
        sign(expires)
        invalid = subprocess.run([*sidecar, "--target", "wrong"], env=env, check=False, timeout=60,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        test.assertNotEqual(invalid.returncode, 0)
        test.assertFalse(route.exists())

        def start_route():
            process = start(*sidecar, "--target", "scheduler-test")
            config = wait_for(process, lambda: json.loads(route.read_bytes()))
            test.assertEqual(config["pin"], dict(pin, expires_at=expires))
            test.assertEqual(digest((directory / "scheduler" / (pin["artifact"] + ".wasm")).read_bytes()),
                             pin["artifact"])
            return process

        first = start_route()
        first.terminate()
        first.wait(timeout=15)
        route.unlink(missing_ok=True)
        (directory / "scheduler" / (pin["artifact"] + ".wasm")).unlink()
        current = start_route()
        marker = session / "ready"
        scheduler = start(BIN / "t3code-scheduler", "--verified-route", route,
                          environment=dict(env, TROGON_SCHEDULER_REQUIRE_VERIFIED_ROUTE="true",
                                           TROGON_SCHEDULER_READY_FILE=str(marker)))
        wait_for(scheduler, marker.is_file)
        inspect = port()
        view = start(*cli, "dashboard", "--port", str(inspect), "--runtime-directory", directory,
                     "--scheduler-ready", marker)

        def status():
            with urlopen(f"http://127.0.0.1:{inspect}/api/project", timeout=10) as response:
                return json.load(response)["runtime_status"]

        wait_for(view, lambda: status() == "ready")
        sign(expires + 3600)
        wait_for(current, lambda: json.loads(route.read_bytes())["pin"]["expires_at"] == expires + 3600)
        run(["node", "tsworkspace/packages/proto/test/scheduler.e2e.mjs"], env=dict(
            env, SCHEDULER_PREFIX="t3code.scheduler.v1", SCHEDULER_PRINCIPAL_KIND="agent",
            SCHEDULER_PRINCIPAL_ID="alice", SCHEDULER_TARGET="t3code.due.v1.agent.alice.task1"))
        print("Signed route restored, renewed and delivered", flush=True)
        owner = start(*cli, "serve", "owner", "owner", "owner")
        withdrawal = session / "withdraw.json"
        withdrawal.write_text(json.dumps({
            "project": "signed-test", "kind": "project", "key": "scope", "expected_version": 1,
            "id": "withdraw-test", "cause": "test", "correlation": "test",
            "action": {"withdraw_evidence": {"target": pin["artifact"], "reason": "withdraw test build"}},
        }))
        wait_for(owner, lambda: subprocess.run([*cli, "submit", "owner", withdrawal], env=env, check=False, timeout=40,
                                               capture_output=True).returncode == 0)
        test.assertNotEqual(current.wait(timeout=30), 0)
        test.assertNotEqual(scheduler.wait(timeout=30), 0)
        test.assertFalse(marker.exists())
        test.assertFalse(route.exists())
        test.assertEqual(status(), "blocked")
        print("Signed route withdrawal stopped the Scheduler", flush=True)
