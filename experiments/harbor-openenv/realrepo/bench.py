"""Run agents on the real-repo tasks through OpenEnv's capture proxy.

Every model request goes through one ``CaptureServer`` that holds the
upstream key, so the agents only ever see a per-rollout session id, and
every arm's traffic is recorded the same way. The tasks give the agent no
network; each trial allowlists only the capture host, so an agent cannot
fetch the upstream fix.

The native agent needs HTTPS for a non-loopback endpoint, so the same
capture app is also served over TLS with a per-run CA. The other agents use
plain HTTP.

Usage (the upstream key comes from ``OPENENV_LLM_API_KEY``)::

    python realrepo/bench.py --host-ip <address the sandbox reaches> \\
        --llm-url <OpenAI-compatible base URL> --model <model> \\
        --artifact trogonai-linux-x86_64.tar.gz --attempts 3 --out runs/<name>
"""

from __future__ import annotations

import argparse
import asyncio
import dataclasses
import json
import os
import tempfile
import threading
import time
import uuid
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
NATIVE = "trogonai-agent"
AGENT_TIMEOUT = 2400
# The native agent's adapter defaults suit the scripted smoke; a real task
# needs the model's real limits and the task's own time budget.
NATIVE_LIMITS = {
    "context_window": 262144,
    "max_output_tokens": 65536,
    "max_duration_seconds": AGENT_TIMEOUT,
}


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


def seal_trials(host_ip: str) -> None:
    """Allowlist the capture host for the agent phase and drop CPU limits.

    The tasks set the agent phase to no-network; Harbor turns that into an
    allowlist of exactly the run's extra hosts. CPU limits need a cgroup CPU
    controller, which a rootless Docker host may not delegate.
    """
    from harbor.models.trial.config import ResourceMode
    from openenv.harbor import rollout

    build = rollout.build_trial_config

    def sealed(*args: Any, **kwargs: Any) -> Any:
        config = build(*args, **kwargs)
        config.agent.extra_allowed_hosts = [host_ip]
        config.environment.cpu_enforcement_policy = ResourceMode.IGNORE
        return config

    rollout.build_trial_config = sealed


def native_limits() -> None:
    from openenv.harbor import seams

    from trogonai_harbor.seam import build_seam

    seam = build_seam()
    seams.SEAMS[NATIVE] = dataclasses.replace(
        seam, kwargs=lambda *a: seam.kwargs(*a) | NATIVE_LIMITS
    )


async def main(args: argparse.Namespace) -> None:
    from openenv.core.harness.capture import CaptureServer

    from trogonai_harbor.bootstrap import run_rollout
    from trogonai_harbor.smoke import make_certificates

    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    tasks = sorted(p for p in Path(args.tasks).iterdir() if (p / "task.toml").is_file())
    if args.only:
        tasks = [t for t in tasks if t.name in args.only]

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
    serve(capture.app, args.port, cert, key)
    os.environ["TROGONAI_AGENT_ARTIFACT"] = str(Path(args.artifact).resolve())
    os.environ["TROGONAI_HARBOR_EXTRA_CA_FILE"] = str(ca)
    seal_trials(args.host_ip)
    native_limits()

    http_url = f"http://{args.host_ip}:{args.port}"
    https_url = f"https://{args.host_ip}:{args.port + 1}"
    results = out / "results.jsonl"
    # A rerun skips what a previous run of the same --out finished.
    lines = results.read_text().splitlines() if results.exists() else []
    done = {(r["harness"], r["task"], r["attempt"]) for r in map(json.loads, lines)}
    jobs = [
        (harness, task, attempt)
        for attempt in range(1, args.attempts + 1)
        for task in tasks
        for harness in args.harness
        if (harness, task.name, attempt) not in done
    ]
    gate = asyncio.Semaphore(args.concurrency)

    async def one(harness: str, task: Path, attempt: int) -> None:
        async with gate:
            started = time.time()
            result = await run_rollout(
                task_dir=task,
                harness=harness,
                sandbox="docker",
                registry=capture.registry,
                intercept_url=https_url if harness == NATIVE else http_url,
                model=args.model,
                trials_dir=out / harness,
                session_prefix=f"{task.name}-a{attempt}",
                agent_timeout_sec=AGENT_TIMEOUT,
                capture_level="text",
                purpose="eval",
            )
        row = {
            "harness": harness,
            "task": task.name,
            "attempt": attempt,
            "trial": result.trial_name,
            "reward": result.reward,
            "ok": result.ok,
            "exception": result.exception_type,
            "turns": result.n_turns,
            "seconds": round(time.time() - started),
        }
        with results.open("a") as f:
            f.write(json.dumps(row) + "\n")
        print(json.dumps(row), flush=True)

    await asyncio.gather(*(one(*job) for job in jobs))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host-ip", required=True, help="address the sandbox reaches the capture proxy on")
    parser.add_argument("--llm-url", required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--artifact", required=True, help="native agent release archive")
    parser.add_argument("--harness", nargs="+", default=[NATIVE, "opencode", "pi"])
    parser.add_argument("--tasks", default=str(HERE / "tasks"))
    parser.add_argument("--only", nargs="*", help="task names to run")
    parser.add_argument("--attempts", type=int, default=1)
    parser.add_argument("--concurrency", type=int, default=6)
    parser.add_argument("--port", type=int, default=18710)
    parser.add_argument("--out", required=True)
    asyncio.run(main(parser.parse_args()))
