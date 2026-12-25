"""Run agents on a task suite through OpenEnv's capture proxy.

The suite is the local real-repo tasks (the default) or a pinned registry
dataset such as ``terminal-bench/terminal-bench@5``, chosen with ``--suite``;
see ``suites.py``. A registry suite is downloaded into a git-ignored cache on
first use.

Every model request goes through one ``CaptureServer`` that holds the
upstream key, so the agents only ever see a per-rollout session id, and
every arm's traffic is recorded the same way. Each trial allowlists only the
capture host for the agent. The real-repo tasks give the agent no network, so
it cannot fetch the upstream fix. A registry task keeps its own network
settings and its own CPU, memory and disk limits: Terminal-Bench tasks leave
the network open, so there the allowlist changes nothing.

The native agent needs HTTPS for a non-loopback endpoint, so the same
capture app is also served over TLS with a per-run CA. The other agents use
plain HTTP.

Usage (the upstream key comes from ``OPENENV_LLM_API_KEY``)::

    python realrepo/bench.py --host-ip <address the sandbox reaches> \\
        --llm-url <OpenAI-compatible base URL> --model <model> \\
        --artifact trogonai-linux-x86_64.tar.gz --attempts 3 --out runs/<name>

    python realrepo/bench.py --suite terminal-bench/terminal-bench@5 --limit 3 ...

``--only`` and ``--limit`` pick a subset: ``--only`` names tasks, then
``--limit`` keeps the first N in name order. ``--keep-sessions`` saves the
native agent's session events under each trial's logs, including on timeout.

``--harness trogonai-agent trogonai-agent-scripts`` compares the native agent
with itself, offered ``run_script`` in the second arm only.

The ``oracle`` and ``nop`` harnesses are Harbor's own reference agents. They
make no model call, so a run of only those needs no endpoint, key or
artifact; they check that a suite's tasks and verifiers work.

Each run writes ``<out>/suite.json``, the suite's manifest (reference, task
versions and digests) and the flags that shaped the run, for ``run.json``.
"""

from __future__ import annotations

import argparse
import asyncio
import contextvars
import dataclasses
import ipaddress
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path
from typing import Any

import suites

HERE = Path(__file__).resolve().parent
NATIVE = "trogonai-agent"
# Harbor's reference agents: no model call, so no capture proxy.
MODEL_FREE = frozenset({"oracle", "nop"})
AGENT_TIMEOUT = 2400
# The native agent's adapter defaults suit the scripted smoke; a real task
# needs the model's real limits and the task's own time budget.
NATIVE_LIMITS = {
    "context_window": 262144,
    "max_output_tokens": 65536,
}
# A compose project Harbor starts for one trial: ``trial_name`` plus
# ``__env``, or ``__verifier__<key>`` for a separate verifier environment.
TRIAL_PROJECT = re.compile(r"^.+-a\d+-.+-[0-9a-f]{8}__.+$")


def docker_networks(run: Any = subprocess.run) -> list[dict[str, Any]]:
    """Every Docker network as ``docker network inspect`` reports it."""

    def docker(*argv: str) -> str:
        try:
            return run(
                ["docker", *argv], capture_output=True, text=True, check=True
            ).stdout
        except subprocess.CalledProcessError as error:
            reason = (error.stderr or "").strip() or str(error)
            raise SystemExit(f"docker {argv[0]} {argv[1]}: {reason}") from None
        except OSError as error:
            raise SystemExit(f"docker {argv[0]} {argv[1]}: {error}") from None

    ids = docker("network", "ls", "--quiet").split()
    return json.loads(docker("network", "inspect", *ids)) if ids else []


def leaked_networks(networks: list[dict[str, Any]]) -> list[str]:
    """Names of networks a trial's compose project left behind, as a killed
    run does. Another run on the same host may still be using them."""
    return sorted(
        n["Name"]
        for n in networks
        if TRIAL_PROJECT.match(
            (n.get("Labels") or {}).get("com.docker.compose.project", "")
        )
    )


def check_host_ip(host_ip: str, networks: list[dict[str, Any]]) -> None:
    """Refuse a ``--host-ip`` that falls in a Docker network's subnet.

    A container's traffic to an address inside one of Docker's own subnets
    is routed to that network instead of the host, so every request to the
    capture server is reset. Rootless Docker's default address pool reaches
    ``192.168.0.0/20`` once a host has about 15 networks, which can cover the
    host's LAN address. Leaked trial networks are listed either way, since
    they are what pushes the pool that far.
    """
    try:
        address = ipaddress.ip_address(host_ip)
    except ValueError:
        raise SystemExit(f"--host-ip {host_ip!r} is not an IP address") from None
    covering = [
        f"{n['Name']} ({config['Subnet']})"
        for n in networks
        for config in (n.get("IPAM") or {}).get("Config") or []
        if config.get("Subnet")
        and address in ipaddress.ip_network(config["Subnet"], strict=False)
    ]
    leaked = leaked_networks(networks)
    note = (
        f"{len(leaked)} network(s) from earlier trials remain; if no other run "
        f"is active, remove them with: docker network rm {' '.join(leaked)}"
        if leaked
        else ""
    )
    if covering:
        raise SystemExit(
            f"--host-ip {host_ip} is inside Docker network subnet(s) "
            f"{', '.join(covering)}, so containers cannot reach the capture "
            "server there. Pass a host address outside every Docker subnet, or "
            "set default-address-pools in the Docker daemon config to keep "
            "Docker off this range." + (f"\n{note}" if note else "")
        )
    if note:
        print(note, file=sys.stderr, flush=True)


def serve(app: Any, port: int, cert: Path, key: Path, timeout_s: float = 30.0) -> None:
    """Serve the capture app over HTTP on ``port`` and HTTPS on ``port + 1``.

    Both listeners share one event loop: the app's upstream client is bound
    to the loop that first uses it, so a second loop would break it. Returns
    once both sockets accept connections.
    """
    import uvicorn

    def server(port: int, **tls: Any) -> uvicorn.Server:
        return uvicorn.Server(
            uvicorn.Config(app, host="0.0.0.0", port=port, log_level="warning", **tls)
        )

    plain = server(port)
    secure = server(
        port + 1, ssl_certfile=str(cert), ssl_keyfile=str(key), lifespan="off"
    )

    async def both() -> None:
        await asyncio.gather(plain.serve(), secure.serve())

    thread = threading.Thread(target=asyncio.run, args=(both(),), daemon=True)
    thread.start()
    deadline = time.monotonic() + timeout_s
    while not (plain.started and secure.started):
        if not thread.is_alive():
            raise RuntimeError(f"capture server could not bind :{port} and :{port + 1}")
        if time.monotonic() > deadline:
            raise RuntimeError(
                f"capture server did not come up on :{port} and :{port + 1}"
            )
        time.sleep(0.1)


# The upstream 429 seen while serving the current request, if any. A fresh
# dict per request, so a copied context (a task the app spawns) still writes
# into the request's own record.
_RATE_LIMITED: contextvars.ContextVar[dict[str, Any] | None] = contextvars.ContextVar(
    "bench_rate_limited", default=None
)


def pass_rate_limits_through(app: Any) -> Any:
    """Answer the agent with the provider's 429 and ``Retry-After``.

    OpenEnv's capture proxy retries an upstream 429 itself (2 s backoff,
    doubling, three attempts) and then answers 502 with no ``Retry-After``.
    The agent then reads a busy provider as a server error, spends its request
    budget on it and gives up, so the bench measures the proxy instead of the
    agent. This stops the proxy's own 429 retries, keeps every other retry,
    and turns the 502 that a 429 became back into a 429 carrying the
    provider's ``Retry-After``, so the agent's own backoff decides.
    """
    from openenv.core.harness.capture.upstream import InferenceClient

    if not getattr(InferenceClient, "_bench_passes_429", False):
        InferenceClient._RETRY_STATUSES = InferenceClient._RETRY_STATUSES - {429}
        raise_for_status = InferenceClient._raise_for_status

        async def noting_429(self: Any, response: Any) -> None:
            seen = _RATE_LIMITED.get()
            if response.status_code == 429 and seen is not None:
                seen["retry_after"] = response.headers.get("retry-after")
            await raise_for_status(self, response)

        InferenceClient._raise_for_status = noting_429
        InferenceClient._bench_passes_429 = True

    async def wrapped(scope: dict[str, Any], receive: Any, send: Any) -> None:
        if scope["type"] != "http":
            await app(scope, receive, send)
            return
        seen: dict[str, Any] = {}
        token = _RATE_LIMITED.set(seen)

        async def rewrite(message: dict[str, Any]) -> None:
            if (
                message["type"] == "http.response.start"
                and message["status"] == 502
                and "retry_after" in seen
            ):
                headers = [
                    (k, v)
                    for k, v in message.get("headers", [])
                    if k.lower() != b"retry-after"
                ]
                if seen["retry_after"]:
                    headers.append((b"retry-after", seen["retry_after"].encode()))
                message = {**message, "status": 429, "headers": headers}
            await send(message)

        try:
            await app(scope, receive, rewrite)
        finally:
            _RATE_LIMITED.reset(token)

    return wrapped


def seal_trials(host_ip: str, ignore_cpu_limit: bool) -> None:
    """Allowlist the capture host for the agent phase.

    Harbor turns the allowlist into the agent phase's egress policy: a task
    that sets no network keeps the public network and Harbor ignores the
    extra host, and a task that closes it opens exactly this host. The task's
    own CPU, memory and disk limits stay as written. ``ignore_cpu_limit``
    drops only the CPU cap, which needs a cgroup CPU controller that a
    rootless Docker host may not delegate.
    """
    from harbor.models.trial.config import ResourceMode
    from openenv.harbor import rollout

    build = rollout.build_trial_config

    def sealed(*args: Any, **kwargs: Any) -> Any:
        config = build(*args, **kwargs)
        config.agent.extra_allowed_hosts = [host_ip]
        if ignore_cpu_limit:
            config.environment.cpu_enforcement_policy = ResourceMode.IGNORE
        return config

    rollout.build_trial_config = sealed


def native_limits(timeout: int = AGENT_TIMEOUT, keep_sessions: bool = False) -> None:
    """Give the native agent the model's limits and the run's own time budget,
    the same ``--agent-timeout`` Harbor enforces, and optionally keep its
    session events under each trial's logs."""
    from openenv.harbor import seams

    from trogonai_harbor.seam import ARMS, build_seam

    extra = NATIVE_LIMITS | {"max_duration_seconds": timeout}
    if keep_sessions:
        extra["keep_sessions"] = True
    for arm in ARMS:
        seam = build_seam(arm)
        seams.SEAMS[arm] = dataclasses.replace(
            seam,
            kwargs=lambda *a, seam=seam: seam.kwargs(*a) | extra,
        )


async def run_model_free(
    task_dir: Path,
    harness: str,
    trials_dir: Path,
    trial_name: str,
    timeout: float,
    ignore_cpu_limit: bool,
) -> dict[str, Any]:
    """Run Harbor's ``oracle`` or ``nop`` agent on one task, with no model.

    Returns the fields of a ``results.jsonl`` row that come from the trial.
    """
    from harbor.models.trial.config import (
        AgentConfig,
        EnvironmentConfig,
        ResourceMode,
        TaskConfig,
        TrialConfig,
        VerifierConfig,
    )
    from harbor.trial.trial import Trial

    environment = EnvironmentConfig(type="docker", delete=True)
    if ignore_cpu_limit:
        environment.cpu_enforcement_policy = ResourceMode.IGNORE
    config = TrialConfig(
        task=TaskConfig(path=task_dir),
        agent=AgentConfig(name=harness, override_timeout_sec=timeout),
        environment=environment,
        verifier=VerifierConfig(),
        trial_name=trial_name,
        trials_dir=trials_dir,
    )
    exception = None
    reward = None
    try:
        trial = await Trial.create(config)
        result = await trial.run()
        rewards = (
            result.verifier_result.rewards if result.verifier_result else None
        ) or {}
        reward = rewards.get("reward")
        if result.exception_info is not None:
            exception = result.exception_info.exception_type
    except Exception as error:  # noqa: BLE001 - a trial failure is a row, not a crash
        exception = type(error).__name__
    return {
        "reward": reward,
        "ok": reward is not None and exception is None,
        "exception": exception,
        "turns": None,
    }


def trial_name(task: str, attempt: int) -> str:
    """The name OpenEnv gives a trial: prefix, task cut to 28 characters, hex."""
    return f"{task}-a{attempt}-{task[:28]}-{uuid.uuid4().hex[:8]}"


def write_settings(path: Path, saved: dict[str, Any]) -> None:
    """Record the run's suite and settings, or confirm an earlier run of the
    same ``--out`` used the same ones. Trials under another suite or budget
    would otherwise pool as one run. A resume may select other tasks, as when
    rerunning one with ``--only``, so ``selected`` accumulates."""
    if path.exists():
        before = json.loads(path.read_text())
        if {k: v for k, v in before.items() if k != "selected"} != {
            k: v for k, v in saved.items() if k != "selected"
        }:
            raise SystemExit(
                f"{path.parent.name}: an earlier run here used a different suite "
                "or settings; use a new --out"
            )
        saved = {**saved, "selected": sorted({*before["selected"], *saved["selected"]})}
    path.write_text(json.dumps(saved, indent=2) + "\n")


def schedule(
    tasks: list[Path], harnesses: list[str], attempts: int
) -> list[tuple[str, Path, int]]:
    """Every trial, in the order they start.

    The arms of one task run next to each other, and the arm that goes first
    changes from task to task and from attempt to attempt. Otherwise one arm
    would always meet the model server as the other left it.
    """
    jobs = []
    for attempt in range(1, attempts + 1):
        for index, task in enumerate(tasks):
            first = (index + attempt - 1) % len(harnesses)
            order = harnesses[first:] + harnesses[:first]
            jobs += [(harness, task, attempt) for harness in order]
    return jobs


async def main(args: argparse.Namespace) -> None:
    suite = suites.resolve(args.suite)
    names = suites.select(suite, args.only, args.limit)
    tasks = [suite.path(name) for name in names]
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    # Registry tasks keep their own CPU limit unless the host cannot enforce it.
    ignore_cpu = args.ignore_cpu_limit
    if ignore_cpu is None:
        ignore_cpu = suite.ref is None
    keep_sessions = getattr(args, "keep_sessions", False)
    saved = {
        **suite.manifest(),
        "selected": names,
        "agent_timeout_seconds": args.agent_timeout,
        "cpu_limit_enforced": not ignore_cpu,
    }
    if keep_sessions:
        saved["keep_sessions"] = True
    write_settings(out / "suite.json", saved)
    needs_model = [h for h in args.harness if h not in MODEL_FREE]
    results = out / "results.jsonl"
    # A rerun skips what a previous run of the same --out finished.
    lines = results.read_text().splitlines() if results.exists() else []
    done = {(r["harness"], r["task"], r["attempt"]) for r in map(json.loads, lines)}
    jobs = [
        job
        for job in schedule(tasks, args.harness, args.attempts)
        if (job[0], job[1].name, job[2]) not in done
    ]
    gate = asyncio.Semaphore(args.concurrency)
    capture = None
    if needs_model:
        missing = [
            flag
            for flag in ("host_ip", "llm_url", "model", "artifact")
            if not getattr(args, flag)
        ]
        if missing:
            raise SystemExit(
                f"{', '.join(m.replace('_', '-') for m in missing)} required to run "
                f"{', '.join(needs_model)}"
            )
        check_host_ip(args.host_ip, docker_networks())
        from openenv.core.harness.capture import CaptureServer

        from trogonai_harbor.smoke import make_certificates

        certs = Path(tempfile.mkdtemp(prefix="certs-", dir=out))
        ca, cert, key = make_certificates(certs, f"IP:{args.host_ip}")
        capture = CaptureServer(
            llm_url=args.llm_url,
            model=args.model,
            port=args.port,
            api_key=os.environ["OPENENV_LLM_API_KEY"],
            capture_level="text",
            max_output_tokens=NATIVE_LIMITS["max_output_tokens"],
            admin_key=uuid.uuid4().hex,
        )
        serve(pass_rate_limits_through(capture.app), args.port, cert, key)
        os.environ["TROGONAI_AGENT_ARTIFACT"] = str(Path(args.artifact).resolve())
        os.environ["TROGONAI_HARBOR_EXTRA_CA_FILE"] = str(ca)
        seal_trials(args.host_ip, ignore_cpu)
        native_limits(args.agent_timeout, keep_sessions=keep_sessions)
        http_url = f"http://{args.host_ip}:{args.port}"
        https_url = f"https://{args.host_ip}:{args.port + 1}"

    async def one(harness: str, task: Path, attempt: int) -> None:
        async with gate:
            started = time.time()
            if harness in MODEL_FREE:
                name = trial_name(task.name, attempt)
                fields = await run_model_free(
                    task, harness, out / harness, name, args.agent_timeout, ignore_cpu
                )
            else:
                from trogonai_harbor.bootstrap import run_rollout
                from trogonai_harbor.seam import ARMS

                result = await run_rollout(
                    task_dir=task,
                    harness=harness,
                    sandbox="docker",
                    registry=capture.registry,
                    intercept_url=https_url if harness in ARMS else http_url,
                    model=args.model,
                    trials_dir=out / harness,
                    session_prefix=f"{task.name}-a{attempt}",
                    agent_timeout_sec=args.agent_timeout,
                    capture_level="text",
                    purpose="eval",
                )
                name = result.trial_name
                fields = {
                    "reward": result.reward,
                    "ok": result.ok,
                    "exception": result.exception_type,
                    "turns": result.n_turns,
                }
        row = {
            "harness": harness,
            "task": task.name,
            "attempt": attempt,
            "trial": name,
            **fields,
            "seconds": round(time.time() - started),
        }
        with results.open("a") as f:
            f.write(json.dumps(row) + "\n")
        print(json.dumps(row), flush=True)

    await asyncio.gather(*(one(*job) for job in jobs))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--host-ip", help="address the sandbox reaches the capture proxy on"
    )
    parser.add_argument("--llm-url")
    parser.add_argument("--model")
    parser.add_argument("--artifact", help="native agent release archive")
    parser.add_argument("--harness", nargs="+", default=[NATIVE, "opencode", "pi"])
    parser.add_argument(
        "--suite",
        "--tasks",
        dest="suite",
        default=suites.LOCAL,
        help="realrepo (default), a directory of Harbor tasks, or a registry "
        "reference such as terminal-bench/terminal-bench@5",
    )
    parser.add_argument("--only", nargs="*", help="task names to run")
    parser.add_argument("--limit", type=int, help="run only the first N tasks, by name")
    parser.add_argument("--attempts", type=int, default=1)
    parser.add_argument("--concurrency", type=int, default=6)
    parser.add_argument("--port", type=int, default=18710)
    parser.add_argument(
        "--agent-timeout",
        type=int,
        default=AGENT_TIMEOUT,
        help="whole seconds each agent phase may run, whatever the task declares "
        f"(default {AGENT_TIMEOUT})",
    )
    parser.add_argument(
        "--ignore-cpu-limit",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="do not enforce the task's CPU limit (default: not enforced for "
        "realrepo, enforced for a registry suite)",
    )
    parser.add_argument(
        "--keep-sessions",
        action="store_true",
        help="save the native agent's session events under each trial's logs, "
        "including on timeout (default: only the --json output and outcome)",
    )
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    try:
        asyncio.run(main(args))
    except suites.SuiteError as error:
        raise SystemExit(f"suite: {error}") from None
