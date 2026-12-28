"""Isolated JetStream quorum and leader-loss checks. Run via run-replicated-gate.sh."""

import asyncio
import base64
import json
import socket
import subprocess
import sys
import time
import uuid
from contextlib import AsyncExitStack, contextmanager
from pathlib import Path

import httpx
import nats
from nats.js import api
from testcontainers.core.container import DockerContainer
from testcontainers.core.network import Network

BROKERS = ("anchor", "east", "west")
STATE = "KV_WORKFLOW_STATE"
REQUESTS = "WORKFLOW"
VERSION = "2026-04-01"


def now_ms():
    return time.time_ns() // 1_000_000


def key(origin):
    return base64.urlsafe_b64encode(origin.encode()).decode().rstrip("=")


def require(ok, detail):
    if not ok:
        raise AssertionError(detail)


async def eventually(description, read, accept, seconds=30):
    deadline = time.monotonic() + seconds
    while True:
        try:
            value = await read()
            if accept(value):
                return value
            reason = "condition unmet"
        except (
            httpx.TransportError,
            nats.errors.Error,
            nats.js.errors.Error,
            TimeoutError,
        ) as exc:
            reason = type(exc).__name__
        if time.monotonic() >= deadline:
            raise TimeoutError(f"{description}: {reason}")
        await asyncio.sleep(0.2)


@contextmanager
def paused(node):
    container = node.get_wrapped_container()
    container.pause()
    try:
        yield
    finally:
        container.unpause()


def start_broker(stack, network, name):
    config = {
        "server_name": name,
        "listen": "0.0.0.0:4222",
        "jetstream": {"store_dir": "/data"},
        "cluster": {
            "name": "isolated",
            "listen": "0.0.0.0:6222",
            "no_advertise": True,
            "routes": [f"nats://{peer}:6222" for peer in BROKERS if name != peer],
        },
    }
    node = (
        DockerContainer("nats:2.14.6")
        .with_network(network)
        .with_network_aliases(name)
        .with_copy_into_container(json.dumps(config).encode(), "cluster.conf")
        .with_command(["--config", "/cluster.conf"])
    )
    if name == "anchor":
        node.ports["4222/tcp"] = ("127.0.0.1", None)
    return stack.enter_context(node)


def prepare_guest(stack, image, volume):
    """Boot an isolated Linux host with no checkout or home directory mounted."""
    name = "durable-" + uuid.uuid4().hex[:12]
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    subprocess.run(
        [
            "limactl",
            "create",
            "--tty=false",
            f"--name={name}",
            "--mount-none",
            "--containerd=none",
            "--memory=1",
            "--cpus=1",
            "--disk=5",
            f"--port-forward={port}:{port},static=true",
            "template:debian-13",
        ],
        check=True,
    )
    stack.callback(subprocess.run, ["limactl", "delete", "--force", name], check=True)
    subprocess.run(["limactl", "start", "--tty=false", name], check=True, timeout=240)
    shell = ["limactl", "shell", "--workdir=/tmp", name]
    archive = subprocess.check_output(
        [
            "docker",
            "run",
            "--rm",
            "-v",
            f"{volume}:/build:ro",
            image,
            "tar",
            "cf",
            "-",
            "-C",
            "/build",
            "libfaketime.so.1",
            "-C",
            "target/debug",
            "durable-nats",
        ]
    )
    subprocess.run([*shell, "tar", "xf", "-"], input=archive, check=True)
    boot = subprocess.check_output(
        [*shell, "cat", "/proc/sys/kernel/random/boot_id"]
    ).strip()
    return shell, port, boot


async def start_vm_engine(stack, guest, broker_port, skew):
    shell, port, _ = guest
    env = [
        "env",
        "LD_PRELOAD=/tmp/libfaketime.so.1",
        f"FAKETIME={skew:+d}s",
        "FAKETIME_DONT_FAKE_MONOTONIC=1",
    ]
    await asyncio.to_thread(
        subprocess.run,
        [
            *shell,
            *env,
            "sh",
            "-c",
            (
                f"nohup ./durable-nats connect-serve --nats-url nats://host.lima.internal:{broker_port} "
                f"--http-addr 127.0.0.1:{port} --partitions 1 --replicas 3 --debug >engine.log 2>&1 </dev/null &"
            ),
        ],
        check=True,
    )
    try:
        return await verify_engine(
            stack,
            port,
            skew,
            lambda: subprocess.check_output([*shell, *env, "date", "+%s"]),
        )
    except Exception:
        await asyncio.to_thread(
            subprocess.run, [*shell, "tail", "engine.log"], check=False
        )
        raise


async def start_engine(stack, network, image, volume, skew):
    node = (
        DockerContainer(image)
        .with_network(network)
        .with_volume_mapping(volume, "/build", "ro")
        .with_envs(
            LD_PRELOAD="/build/libfaketime.so.1",
            FAKETIME=f"{skew:+d}s",
            FAKETIME_DONT_FAKE_MONOTONIC="1",
        )
        .with_command(
            [
                "/build/target/debug/durable-nats",
                "connect-serve",
                "--nats-url",
                "nats://anchor:4222",
                "--partitions",
                "1",
                "--replicas",
                "3",
                "--debug",
            ]
        )
    )
    node.ports["8080/tcp"] = ("127.0.0.1", None)
    stack.enter_context(node)

    def read_clock():
        clock = node.exec(["date", "+%s"])
        require(clock.exit_code == 0, "unable to measure engine clock")
        return clock.output

    return await verify_engine(stack, node.get_exposed_port(8080), skew, read_clock)


async def verify_engine(stack, port, skew, read_clock):
    url = f"http://127.0.0.1:{port}"
    client = await stack.enter_async_context(
        httpx.AsyncClient(base_url=url, timeout=10, trust_env=False)
    )
    await eventually(
        "engine listening",
        lambda: client.post("/durable_nats.v1.EngineService/Info", json={}),
        lambda r: r.is_success,
    )
    offset = int(read_clock()) - int(time.time())
    require(abs(offset - skew) < 3, f"expected {skew}s skew, measured {offset}s")
    print(
        f"engine measured wall skew {offset}s",
        flush=True,
    )
    return client


async def connect(client, op, origin, **data):
    r = await client.post(
        f"/durable_nats.v1.PromiseService/{op}", json={"origin": origin, **data}
    )
    r.raise_for_status()
    return r.json()


async def request(nc, origin, kind, data, *, discard=False):
    corr = uuid.uuid4().hex
    head = {"corrId": corr, "version": VERSION, "workflow:origin": origin}
    body = json.dumps({"kind": kind, "head": head, "data": data}).encode()
    inbox = nc.new_inbox()
    sub = None if discard else await nc.subscribe(inbox)
    try:
        ack = await nc.jetstream().publish(
            "workflow.requests." + key(origin),
            body,
            headers={"Workflow-Reply-To": inbox},
            timeout=10,
        )
        if discard:
            return ack.seq
        if sub:
            reply = json.loads((await sub.next_msg(timeout=15)).data)
            require(
                reply["head"]["corrId"] == corr and reply["head"]["status"] == 200,
                f"{kind} failed: {reply['head']['status']}",
            )
            return reply["data"]
    finally:
        if sub:
            await sub.unsubscribe()


async def cluster(js, stream, *, previous=None, healthy=False):
    def ready(info):
        c = info.cluster
        return (
            info.config.num_replicas == 3
            and c
            and c.leader in BROKERS
            and c.leader != previous
            and len(c.replicas or []) == 2
            and (not healthy or all(r.current and not r.offline for r in c.replicas))
        )

    info = await eventually(f"{stream} election", lambda: js.stream_info(stream), ready)
    print(
        f"{stream} replicas={info.config.num_replicas} leader={info.cluster.leader}",
        flush=True,
    )
    return info.cluster


async def cut_target(nc, js, stream):
    current = await cluster(js, stream, healthy=True)
    if current.leader == "anchor":
        # Keep the clients' socket endpoint available throughout the fault.
        msg = await nc.request(
            f"$JS.API.STREAM.LEADER.STEPDOWN.{stream}", b"{}", timeout=5
        )
        require(json.loads(msg.data).get("success"), "unable to relocate leader")
        current = await cluster(js, stream, previous="anchor", healthy=True)
    return current.leader


async def stored(js, origin):
    msg = await js.get_msg(
        STATE, subject="$KV.WORKFLOW_STATE." + key(origin), direct=False
    )
    return json.loads(msg.data)


def outcome(p):
    return (
        p["id"],
        p["state"],
        int(p["timeoutAt"]),
        int(p["settledAt"]),
        int(p["settlementSeq"]),
        p["value"]["data"],
    )


async def check_reader(client, origin, deadline, expected):
    def ready(response):
        # A probe write can be observed before sample installation.
        if response.status_code == 503 and response.json().get("code") == "unavailable":
            return False
        response.raise_for_status()
        promise = response.json()["promise"]
        if expected is None:
            require(
                promise["id"] == "p"
                and promise["state"] == "pending"
                and int(promise["timeoutAt"]) == deadline,
                "lost pending promise during election",
            )
        else:
            require(outcome(promise) == expected, "read after election disagrees")
        return True

    await eventually(
        "read after election",
        lambda: client.post(
            "/durable_nats.v1.PromiseService/Get", json={"origin": origin, "id": "p"}
        ),
        ready,
        40,  # Allow one full 30 s probe interval plus the 5 s timeout.
    )


async def state_failover(nodes, nc, js, fast, slow):
    origin = "state-cut"
    deadline = now_ms() + 150_000
    p = (
        await connect(
            fast,
            "Create",
            origin,
            id="p",
            timeoutAt=deadline,
            tags={"workflow:external": "true"},
        )
    )["promise"]
    require(p["state"] == "pending", "fast engine expired a live promise")
    cached = await request(nc, origin, "promise.get", {"id": "p"})
    require(cached["promise"]["state"] == "pending", "pending read missing")
    old = await cut_target(nc, js, STATE)
    follower = next(n for n in BROKERS if n not in ("anchor", old))
    with paused(nodes[old]):
        with paused(nodes[follower]):
            await asyncio.sleep(5)
            # A timed-out write has unknown outcome. Use a read to avoid ambiguity.
            try:
                r = await slow.post(
                    "/durable_nats.v1.PromiseService/Get",
                    json={"origin": origin, "id": "p"},
                )
            except httpx.TimeoutException:
                print("KV quorum absent: read timed out", flush=True)
            else:
                require(
                    (r.status_code, r.json().get("code"))
                    in {(500, "internal"), (503, "unavailable")},
                    f"no quorum returned {r.status_code}",
                )
                print(f"KV quorum absent: HTTP {r.status_code}", flush=True)
        await cluster(js, STATE, previous=old)
        probes = await nc.subscribe("$KV.WORKFLOW_STATE.clock.*")
        await nc.flush()
        observed = set()
        async with asyncio.timeout(45):
            while len(observed) < 2:
                probe = await probes.next_msg(timeout=43)
                if probe.data == b"1":
                    observed.add(probe.subject)
        await probes.unsubscribe()
        # The new leader can be visible before the resumed voter catches up.
        # Require fresh probes and actual reads before issuing a single write.
        for client in (fast, slow):
            await check_reader(client, origin, deadline, None)
        print("Both readers ready on successor before settlement", flush=True)
        winner = (
            await connect(
                slow,
                "Settle",
                origin,
                id="p",
                state="resolved",
                value={"data": "winner"},
            )
        )["promise"]
        result = outcome(winner)
        require(
            result[:3] == ("p", "resolved", deadline) and result[4:] == (1, "winner"),
            "incorrect first settlement",
        )
        lagging = await cluster(js, STATE, previous=old)
        require(
            any(r.name == old and not r.current for r in lagging.replicas),
            "no lagging follower observed",
        )
        require(
            outcome((await request(nc, origin, "promise.get", {"id": "p"}))["promise"])
            == result,
            "cached NATS read lost the terminal outcome",
        )
        for client in (fast, slow):
            await check_reader(client, origin, deadline, result)
    await cluster(js, STATE, healthy=True)
    final = await eventually("read after rejoin", lambda: stored(js, origin), bool)
    require(
        outcome(final["promises"]["p"]) == result,
        "rejoining follower changed the winner",
    )


async def request_failover(nodes, nc, js, fast, slow):
    fixture = (
        Path(__file__).resolve().parents[1]
        / "tests/fixtures/simulation/pipeline/held_delivery.json"
    )
    case = json.loads(fixture.read_bytes())
    held, delivery = case["schedule"]["events"]
    require(
        case["expected"] is None and case["schedule"]["mode"] == "Normal",
        "unsafe fixture mode",
    )
    require(
        held == [0, {"Outbox": "Held"}] and delivery[0] == 1,
        "unsupported outbox schedule",
    )
    timing = delivery[1]["Delivery"]
    require(
        timing["late"] and 0 < timing["delay"] < 1500, "expected delayed redelivery"
    )
    print(
        f"Replaying {fixture.name} with {timing['delay']} ms minimum delay", flush=True
    )
    old = await cut_target(nc, js, REQUESTS)
    origin = "request-cut"
    notifications = await nc.subscribe("listener")
    deadline = now_ms() + 150_000
    await connect(
        fast,
        "Create",
        origin,
        id="p",
        timeoutAt=deadline,
        tags={"workflow:external": "true"},
    )
    await connect(
        slow, "RegisterListener", origin, awaited="p", address="nats://listener"
    )
    task_origin = "lease-cut"
    action = {
        "kind": "promise.create",
        "head": {"corrId": "create", "version": VERSION},
        "data": {
            "id": "task",
            "timeoutAt": deadline,
            "tags": {"workflow:target": "nats://worker"},
        },
    }
    created = await request(
        nc, task_origin, "task.create", {"pid": "first", "ttl": 5000, "action": action}
    )
    task = (await stored(js, task_origin))["tasks"]["task"]
    require(
        task["state"] == "acquired" and task["version"] == created["task"]["version"],
        "expected a committed acquisition",
    )
    wake = {
        "id": "task",
        "version": task["version"],
        "type": 1,
        "timeoutAt": task["timeoutAt"],
    }

    # Hold the outbox using the engine's debug barrier. The lease timer is already on JetStream.
    await request(nc, origin, "debug.start", {})
    await request(
        nc,
        origin,
        "promise.settle",
        {"id": "p", "state": "resolved", "value": {"data": "kept"}},
        discard=True,
    )
    retained = await eventually(
        "commit despite discarded reply",
        lambda: stored(js, origin),
        lambda state: state["promises"]["p"]["state"] == "resolved",
    )
    require(
        len(retained["messages"]) == 1 and not retained["listeners"],
        "missing notification intent",
    )
    winner = outcome(retained["promises"]["p"])
    require(winner[4:] == (1, "kept"), "unexpected settlement")
    require(
        (await cluster(js, REQUESTS)).leader == old, "request leader moved before fault"
    )
    require(now_ms() < wake["timeoutAt"], "lease expired before leader loss")
    with paused(nodes[old]):
        await cluster(js, REQUESTS, previous=old)
        expired = await eventually(
            "scheduled lease delivery",
            lambda: stored(js, task_origin),
            lambda s: s["tasks"]["task"]["state"] == "pending",
        )
        require(now_ms() >= wake["timeoutAt"], "early revocation")
        require(
            expired["tasks"]["task"]["version"] == task["version"],
            "revocation advanced version",
        )
    await cluster(js, REQUESTS, healthy=True)
    # The paused peer also hosted KV and may still be catching up.
    await cluster(js, STATE, healthy=True)
    await request(nc, origin, "debug.stop", {})
    # A watch normally drains immediately. Allow one full 60 s recovery
    # sweep and lease handoff without sending any more requests to the origin.
    started = time.monotonic()
    try:
        notification = await notifications.next_msg(timeout=75)
    except nats.errors.TimeoutError as exc:
        state = await stored(js, origin)
        raise AssertionError(
            f"no unblock after 75s, retained messages={len(state.get('messages', []))}, "
            f"settlement counter={state.get('lastSettlementSeq')}"
        ) from exc
    print(
        f"Received recovered unblock in {time.monotonic() - started:.2f}s", flush=True
    )
    msg = json.loads(notification.data)
    require(
        msg["kind"] == "unblock" and outcome(msg["data"]["promise"]) == winner,
        "recovery notification differs from settlement",
    )
    cleared = await eventually(
        "clear recovered outbox",
        lambda: stored(js, origin),
        lambda s: not s["messages"] and not s["timeouts"],
    )
    require(cleared["lastSettlementSeq"] == 1, "second settlement during recovery")
    retry = await connect(
        slow, "Settle", origin, id="p", state="resolved", value={"data": "retry"}
    )
    require(outcome(retry["promise"]) == winner, "retry replaced original settlement")
    acquired = await request(
        nc,
        task_origin,
        "task.acquire",
        {"id": "task", "version": task["version"], "pid": "second", "ttl": 60000},
    )
    version = acquired["task"]["version"]
    require(version > task["version"], "replacement failed to advance version")
    # Replay the saved late delivery as duplicate wakes after takeover.
    await asyncio.sleep(max(0, wake["timeoutAt"] + timing["delay"] - now_ms()) / 1000)
    for _ in range(2):
        seq = await request(nc, task_origin, "task.timeout", wake, discard=True)
    await eventually(
        "consumer acknowledged duplicate wakes",
        lambda: js.consumer_info(REQUESTS, "workflow-consumer-0"),
        lambda info: info.ack_floor.stream_seq >= seq,
    )
    observed = (await request(nc, task_origin, "task.get", {"id": "task"}))["task"]
    require(
        observed["state"] == "acquired"
        and observed["version"] == version
        and observed["pid"] == "second",
        "stale lease wake revoked replacement",
    )
    print(
        "Recovered queued unblock, retained first outcome, fenced duplicate lease wakes",
        flush=True,
    )


async def main(image, volume, mode=None):
    async with AsyncExitStack() as stack:
        require(mode in (None, "--vm-hosts"), "expected optional --vm-hosts")
        if mode:
            guests = [prepare_guest(stack, image, volume) for _ in range(2)]
            require(guests[0][2] != guests[1][2], "engines share a kernel")
        network = stack.enter_context(Network())
        nodes = {name: start_broker(stack, network, name) for name in BROKERS}
        port = nodes["anchor"].get_exposed_port(4222)
        nc = await nats.connect(f"nats://127.0.0.1:{port}", max_reconnect_attempts=5)
        stack.push_async_callback(nc.close)
        js = nc.jetstream(timeout=5)
        await eventually("JetStream quorum", js.account_info, lambda _: True)
        kv_config = api.KeyValueConfig(bucket="WORKFLOW_STATE", replicas=3, direct=True)
        await eventually("three KV peers", lambda: js.create_key_value(kv_config), bool)
        await cluster(js, STATE, healthy=True)
        cfg = {
            "name": REQUESTS,
            "num_replicas": 3,
            "subjects": ["workflow.requests.*", "workflow.timeouts.>"],
            "subject_transform": {
                "src": "workflow.requests.*",
                "dest": "workflow.requests.{{partition(1,1)}}",
            },
            "allow_msg_schedules": True,
            "allow_direct": True,
        }
        reply = await nc.request(
            "$JS.API.STREAM.CREATE.WORKFLOW", json.dumps(cfg).encode(), timeout=10
        )
        require(
            "error" not in json.loads(reply.data),
            f"stream creation failed: {reply.data}",
        )
        await cluster(js, REQUESTS, healthy=True)
        print(
            f"NATS {nc.connected_server_version}, one partition on one Docker host",
            flush=True,
        )
        if mode:
            print(
                "Engine hosts: two independent Debian VMs on one hypervisor", flush=True
            )
            fast = await start_vm_engine(stack, guests[0], port, 180)
            slow = await start_vm_engine(stack, guests[1], port, -180)
        else:
            print("Engine hosts: two containers sharing a kernel", flush=True)
            fast = await start_engine(stack, network, image, volume, 180)
            slow = await start_engine(stack, network, image, volume, -180)
        try:
            await request_failover(nodes, nc, js, fast, slow)
            await state_failover(nodes, nc, js, fast, slow)
        except Exception:
            if mode:
                for shell, _, _ in guests:
                    await asyncio.to_thread(
                        subprocess.run, [*shell, "tail", "engine.log"], check=False
                    )
            raise
        print("Replicated gate passed", flush=True)


if __name__ == "__main__":
    asyncio.run(main(*sys.argv[1:]))
