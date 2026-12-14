"""Kill real workers at deterministic boundaries in the recovery quickstart."""

import base64
import hashlib
import itertools
import json
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
from contextlib import contextmanager
from pathlib import Path


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def provider_key(origin, order):
    # Calculate the expected reference independently of the SDK and ledger.
    digest = hashlib.sha256(b"durable-nats-sdk/provider-key/v1")
    for part in (origin, order, order + "/0"):
        encoded = part.encode()
        digest.update(len(encoded).to_bytes(8, "big"))
        digest.update(encoded)
    return "dn1_" + digest.hexdigest()


def records(directory, name):
    path = directory / (name + ".jsonl")
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines()]


@contextmanager
def worker(command, log):
    with log.open("w") as output:
        proc = subprocess.Popen(command, stdout=output, stderr=subprocess.STDOUT)
        try:
            yield proc
        except Exception:
            print(log.read_text(), file=sys.stderr)
            raise
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=10)


def wait(proc, description, probe):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        require(proc.poll() is None, f"worker exited while waiting for {description}")
        result = probe()
        if result:
            return result
        time.sleep(0.1)
    raise TimeoutError(f"timed out waiting for {description}")


def rpc(http, method, origin, promise_id, **fields):
    request = urllib.request.Request(
        http + "/durable_nats.v1." + method,
        data=json.dumps({"origin": origin, "id": promise_id, **fields}).encode(),
        headers={"Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            return json.load(response)["promise"]
    except urllib.error.HTTPError as error:
        if error.code == 404 and method == "PromiseService/Get":
            return None
        raise


def scenario(binary, root, nats, http, transport, mode, pause, terminal=None):
    origin = f"recovery-{transport}-{mode}-{pause}"
    if terminal:
        origin += "-" + terminal
    print(f"Running {origin}", flush=True)
    directory = root / origin
    directory.mkdir()
    order = "order-42"
    child = order + "/0"
    marker = child + "/inflight/0"
    approval = order + "-approval"
    common = [
        "--nats-url",
        nats,
        "--http-url",
        http,
        "--group",
        origin,
        "--transport",
        transport,
    ]
    options = [*common, "--order-id", order, "--ledger", directory, "--ttl-ms", "3000"]
    first = [binary, "worker", "worker-a", *options, "--start-order", "--pause", pause]
    if terminal == "timeout":
        # WorkflowClient.start uses an infinite deadline. Create the same root
        # with a finite deadline and let the broker clock expire it.
        first.remove("--start-order")
        rpc(
            http,
            "PromiseService/Create",
            origin,
            order,
            timeoutAt=str(time.time_ns() // 1_000_000 + 15000),
            param={"data": base64.b64encode(json.dumps(order).encode()).decode()},
            tags={
                "workflow:target": "nats://workers." + origin,
                "workflow:fn": "order-workflow",
            },
        )
    if mode == "queued":
        first.append("--queued")

    def read(promise_id):
        return rpc(http, "PromiseService/Get", origin, promise_id)

    ack_lost = pause == "before-ack"
    before_dispatch = pause == "before-dispatch"
    no_commit = before_dispatch or pause == "after-dispatch"
    barrier = directory / ("settled" if ack_lost else "paused")
    with worker(first, directory / "first.log") as a:
        wait(a, pause, barrier.exists)
        if ack_lost:
            require(barrier.read_text() == child, "wrong settlement reply")
        a.kill()
        require(a.wait(timeout=10) == -signal.SIGKILL, "first worker was not killed")

    prior = read(child)
    require(
        prior["state"] == ("resolved" if ack_lost else "pending"), "wrong crash point"
    )
    require(read(order)["state"] == "pending", "root finished before replacement")
    if mode == "queued":
        require(read(marker)["state"] == "pending", "missing open attempt marker")
    else:
        require(read(marker) is None, "inline step unexpectedly had a task marker")

    key = {"orderId": order, "providerKey": provider_key(origin, order)}
    receipt = dict(
        key, reservationId=order + "-reservation", workerId="worker-a", pid=a.pid
    )
    expected = [] if no_commit else [receipt]
    expected_attempts = [] if before_dispatch else [key]
    require(
        records(directory, "attempts") == expected_attempts, "wrong attempts at crash"
    )
    require(
        records(directory, "reservations") == expected, "wrong provider state at crash"
    )
    require(not records(directory, "lookups"), "unexpected lookup before replacement")

    second = [binary, "worker", "worker-b", *options]
    if terminal:
        # Simulate a lookup outage after the provider accepted the order.
        # Keep the independent receipt and attempt logs for the final assertions.
        (directory / "reservations.jsonl").rename(directory / "offline.jsonl")
        second.extend(["--pause", "before-lookup-ack"])
    with worker(second, directory / "second.log") as b:
        require(a.pid != b.pid, "expected a replacement process")
        if terminal:
            wait(b, "lookup settlement", (directory / "settled").exists)
            require((directory / "settled").read_text() == order + "/1", "wrong lookup")
            require(read(order)["state"] == "pending", "root ended before lookup")
            evidence = read(order + "/1")
            if terminal == "cancel":
                rpc(
                    http,
                    "CancelService/Request",
                    origin,
                    order,
                    cancelId="stop-order",
                    reason={"code": "user", "version": 1},
                )
                state = "rejected_canceled"
            else:
                state = "rejected_timedout"
            wait(b, state, lambda: read(order)["state"] == state)
            require(
                read(order + "/1") == evidence, "terminal root changed lookup evidence"
            )
            require(read(approval) is None, "unknown reservation reached approval")
            require(not records(directory, "reservations"), "recovery reserved again")
            (directory / "offline.jsonl").rename(directory / "reservations.jsonl")
        elif no_commit:
            wait(b, "unknown outcome", lambda: read(order)["state"] == "rejected")
            require(
                read(order)["value"]["data"] == "reservation outcome unknown",
                "absence was treated as a definitive outcome",
            )
            require(read(approval) is None, "unverified order reached approval")
        else:
            wait(b, "approval", lambda: read(approval))
            subprocess.run(
                [binary, "approve", approval, *common], check=True, timeout=10
            )
            wait(b, "confirmation", lambda: read(order)["state"] == "resolved")
            result = json.loads(base64.b64decode(read(order)["value"]["data"]))
            require(
                result
                == {
                    "orderId": order,
                    "reservationId": receipt["reservationId"],
                    "reservedBy": "worker-a",
                    "approvedBy": "release-manager",
                },
                "confirmation did not use the original reservation",
            )
        retained = read(child)
        if ack_lost:
            require(retained == prior, "a lost reply changed the committed child")
            require(read(order + "/1") is None, "a settled result was reconciled")
        else:
            require(
                retained["state"] == "rejected"
                and retained["value"]["headers"]["workflow:error"] == "interrupted",
                "original child lost its interruption evidence",
            )
            lookup = read(order + "/1")
            require(
                lookup["state"] == "resolved"
                and lookup["tags"]["workflow:fn"] == "lookup-reservation",
                "missing durable lookup",
            )
            decision = json.loads(base64.b64decode(lookup["value"]["data"]))
            require(
                decision
                == ("Unknown" if no_commit or terminal else {"Committed": receipt}),
                "stored reconciliation disagrees with the ledger",
            )
        if mode == "queued" and not ack_lost:
            wait(
                b, "attempt marker cleanup", lambda: read(marker)["state"] == "resolved"
            )

    attempts = records(directory, "attempts")
    lookups = records(directory, "lookups")
    commits = records(directory, "reservations")
    require(attempts == expected_attempts, "wrong provider attempts")
    require(commits == expected, "provider state changed during recovery")
    require(
        lookups == ([] if ack_lost else [key]), "wrong lookup count or provider key"
    )
    evidence = read(marker) if mode == "queued" else retained
    if mode == "queued" and ack_lost:
        require(evidence["state"] == "pending", "unacknowledged marker was cleared")
    print(
        json.dumps(
            {
                "case": origin,
                "attempts": len(attempts),
                "commits": len(commits),
                "lookups": len(lookups),
                "marker": evidence["state"],
                "child": retained["state"],
                "caller": read(order)["state"],
            }
        ),
        flush=True,
    )


if __name__ == "__main__":
    example, tmp, broker, api = sys.argv[1:]
    for case in itertools.product(
        ("connect", "nats"),
        ("inline", "queued"),
        ("before-dispatch", "after-dispatch", "after-commit", "before-ack"),
    ):
        scenario(example, Path(tmp), broker, api, *case)
    for outcome in ("cancel", "timeout"):
        scenario(
            example,
            Path(tmp),
            broker,
            api,
            "connect",
            "inline",
            "after-commit",
            outcome,
        )
