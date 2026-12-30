"""Compare fresh hosted ACP v2 and Pi processes against one loopback route."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import errno
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import platform
import queue
import secrets
import shutil
import socket
import statistics
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

INSTRUCTIONS = "Reply with exactly OK."
ANSWER = "OK"
HERE = Path(__file__).resolve().parent


def workloads(seed):
    first = f"Sample {seed}. " + "fixed context " * 1024 + "Return OK."
    history = [{"role": "user", "text": first}, {"role": "assistant", "text": ANSWER}]
    edited = [{"role": "user", "text": first + " Edited."}, history[1]]
    return [
        ("initial", [], first),
        ("extended", history, "Return OK again."),
        ("edited", edited, "Return OK again."),
        ("trimmed", [], "Return OK again."),
    ]


def extends(previous, current):
    if not previous or len(current["messages"]) <= len(previous["messages"]):
        return False
    prefix = dict(current, messages=current["messages"][:len(previous["messages"])])
    return json.dumps(previous, separators=(",", ":")) == json.dumps(prefix, separators=(",", ":"))


def matches_workload(body, trial):
    expected = [dict(role="system", text=INSTRUCTIONS), *trial["history"], dict(role="user", text=trial["prompt"])]
    observed = []
    for message in body.get("messages", []):
        text = message.get("content")
        if isinstance(text, list) and len(text) == 1 and text[0].get("type") == "text":
            text = text[0].get("text")
        observed.append(dict(role=message.get("role"), text=text))
    return (observed == expected and not body.get("tools") and body.get("model") == trial["model"]
            and body.get("stream") is True and body.get("max_tokens", body.get("max_completion_tokens")) == 128)


def usage_total(usage, prices):
    prompt = usage["prompt_tokens"]
    output = usage["completion_tokens"]
    cached = (usage.get("prompt_tokens_details") or {}).get("cached_tokens")
    for count in [prompt, output] + ([] if cached is None else [cached]):
        if type(count) is not int or count < 0:
            raise ValueError("invalid token count")
    if cached is not None and cached > prompt:
        raise ValueError("invalid cache count")
    cost = None
    if cached is not None and prices is not None:
        cost = ((prompt - cached) * prices[0] + cached * prices[1] + output * prices[2]) / 1e6
    return dict(input_tokens=prompt, cached_tokens=cached, output_tokens=output, priced_usd=cost)


class Route(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        trial = self.server.trial
        trial["attempts"] = trial.get("attempts", 0) + 1
        size = int(self.headers.get("Content-Length", "0"))
        if self.path != "/v1/chat/completions" or not 0 < size <= 2**23 or trial.get("request"):
            self.send_error(400)
            return
        raw = self.rfile.read(size)
        body = json.loads(raw)
        trial["request"] = body
        trial["request_time"] = time.monotonic()
        trial["matched"] = matches_workload(body, trial)
        if not trial["matched"]:
            self.send_error(400)
            return
        if self.server.live_port:
            self.forward(raw)
            return
        if trial["case"] == "refused":
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for text in ("O", "K", ""):
            event = dict(id="chatcmpl-sample", object="chat.completion.chunk", created=1,
                         model=trial["model"], choices=[dict(index=0, delta=dict(role="assistant", content=text),
                                                           finish_reason=None if text else "stop")])
            self.wfile.write(b"data: " + json.dumps(event).encode() + b"\n\n")
            if trial["case"] == "cancel":
                self.connection.settimeout(8)
                try:
                    trial["closed"] = not self.connection.recv(1)
                except ConnectionResetError:
                    trial["closed"] = True
                except socket.timeout:
                    trial["closed"] = False
                finally:
                    self.server.cancelled.set()
                return
            if trial["case"] == "disconnect":
                return
        self.wfile.write(b"data: [DONE]\n\n")

    def forward(self, raw):
        # The upstream credential never enters either harness or its transcript.
        conn = http.client.HTTPConnection("127.0.0.1", self.server.live_port, timeout=45)
        try:
            conn.request("POST", self.path, raw, {
                "Content-Type": "application/json",
                "Authorization": "Bearer " + os.environ["BENCHMARK_PROXY_KEY"],
            })
            response = conn.getresponse()
            if response.status != 200:
                self.send_error(502)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for line in response:
                if line.startswith(b"data:") and line[5:].strip() != b"[DONE]":
                    event = json.loads(line[5:])
                    if event.get("usage"):
                        self.server.trial["usage"] = event["usage"]
                self.wfile.write(line)
        finally:
            conn.close()


def hosted_environment(url, model, component):
    env = {}
    env["TROGONAI_HOSTED_PROVIDER"] = json.dumps({"localproxy": {
        "protocol": "openai-chat-completions", "base_url": url,
        "auth": {"type": "bearer", "env": "TROGONAI_HOSTED_PROXY_KEY"},
        "model_metadata": {model: {"context_window": 128000, "max_output_tokens": 128}},
    }})
    env["TROGONAI_HOSTED_PROXY_KEY"] = "loopback-test"
    if component:
        env["TROGONAI_HOSTED_COMPONENT"] = "embedded" if component == "embedded" else str(component.resolve())
    return env


def isolated_worker():
    status = dict(line.split(":", 1) for line in Path("/proc/self/status").read_text().splitlines())
    loopback = {name for _, name in socket.if_nameindex()} == {"lo"}
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.settimeout(1)
        # TEST-NET-1 has no public service. Only a local routing refusal counts.
        try:
            blocked = loopback and probe.connect_ex(("192.0.2.1", 443)) == errno.ENETUNREACH
        except OSError:
            blocked = False
    return dict(non_root=os.geteuid() != 0, no_capabilities=int(status["CapEff"], 16) == 0,
                no_new_privileges=status["NoNewPrivs"].strip() == "1",
                read_only_root=bool(os.statvfs("/").f_flag & os.ST_RDONLY),
                loopback_only=loopback,
                outbound_unreachable=blocked)


def remaining_worker_processes():
    # The private PID namespace contains only Docker init and the driver between batches.
    deadline = time.monotonic() + 1
    while True:
        remaining = sum(entry.name.isdecimal() and int(entry.name) not in (1, os.getpid())
                        for entry in Path("/proc").iterdir())
        if not remaining or time.monotonic() >= deadline:
            return remaining
        time.sleep(0.01)


def verify_supervisor(args):
    env = hosted_environment("http://127.0.0.1:1/v1", args.model, args.component or "embedded")
    budget_ms = 100
    env["TROGONAI_HOSTED_PROCESS_TIMEOUT_MS"] = str(budget_ms)
    start = time.monotonic()
    with tempfile.TemporaryDirectory() as home, subprocess.Popen(
        [args.agent.resolve(), "hosted-acp"], env=dict(env, HOME=home), cwd=home,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ) as process:
        # A precompiled guest may reach its first read before the deadline.
        try:
            code = process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            process.kill()
            code = process.wait()
        elapsed_ms = (time.monotonic() - start) * 1000
        passed = (code == 124 and budget_ms <= elapsed_ms <= budget_ms + 400
                  and not process.stdout.read() and not list(Path(home).iterdir()))
        print(json.dumps(dict(case="startup_deadline", passed=passed, exit_code=code,
                              elapsed_ms=round(elapsed_ms, 2), budget_ms=budget_ms)))
        return passed


def run_process(args, server, name, history, prompt):
    url = f"http://127.0.0.1:{server.server_port}/v1"
    model = args.model
    env = {}
    if name == "pi":
        command = [shutil.which("node"), HERE / "pi.mjs", args.pi_root.resolve()]
    else:
        agent = args.baseline_agent if name == "baseline" else args.agent
        command = [agent.resolve(), "hosted-acp"]
        component = {"wasm": args.component, "baseline": args.component, "embedded": "embedded"}.get(name)
        env = hosted_environment(url, model, component)
    trial = server.trial
    start = time.monotonic()
    deadline = start + args.timeout
    with tempfile.TemporaryDirectory() as home, subprocess.Popen(
        command, env=dict(env, HOME=home), cwd=home,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, stdin=subprocess.PIPE,
    ) as process:
        frames = queue.Queue()

        def read():
            for line in process.stdout:
                frames.put(line)
            frames.put(None)

        def send(**data):
            process.stdin.write(json.dumps(data).encode() + b"\n")
            process.stdin.flush()

        def call(number, method, **params):
            send(jsonrpc="2.0", id=number, method=method, params=params)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        try:
            if name == "pi":
                send(baseUrl=url, modelId=model, instructions=INSTRUCTIONS, history=history, prompt=prompt,
                     cancel=trial["case"] == "cancel")
                process.stdin.close()
            else:
                options = dict(version=1, maxSteps=1, history=history, exportHistory=True, callUsage=True)
                metadata = dict(instructions=INSTRUCTIONS, tools=[], hosted=options)
                call(1, "initialize", protocolVersion=2, info=dict(name="host", version="1"),
                     capabilities={"_meta": {"libtrogonai": metadata}})
            output = ""
            while True:
                line = frames.get(timeout=max(0, deadline - time.monotonic()))
                if not line:
                    raise ValueError("early exit")
                frame = json.loads(line)
                if name == "pi":
                    if "versions" in frame:
                        trial["pi_versions"] = frame["versions"]
                    if "stop" in frame:
                        stopped = frame["stop"] == "stop"
                        cancelled = frame["stop"] == "aborted"
                        break
                    text = frame.get("text")
                elif frame.get("method") == "_libtrogonai/before_model_call":
                    send(jsonrpc="2.0", id=frame["id"], result={"messages": []})
                    continue
                elif frame.get("method") == "session/update":
                    update = frame["params"]["update"]
                    if update.get("state") == "idle":
                        stopped = update.get("stopReason") == "end_turn"
                        cancelled = update.get("stopReason") == "cancelled"
                        break
                    text = update["content"]["text"] if update.get("sessionUpdate") == "agent_message_chunk" else None
                elif frame.get("id") == 1 and "result" in frame:
                    if frame["result"]["protocolVersion"] != 2:
                        raise ValueError("wrong protocol")
                    trial["initialized"] = time.monotonic()
                    call(2, "session/new", cwd="/", mcpServers=[])
                    continue
                elif frame.get("id") == 2 and "result" in frame:
                    session = frame["result"]["sessionId"]
                    call(3, "session/prompt", sessionId=session,
                         prompt=[dict(type="text", text=prompt)])
                    continue
                elif frame.get("id") == 3 and "result" in frame:
                    continue
                else:
                    raise ValueError("unexpected protocol frame")
                if text:
                    trial.setdefault("first_text_time", time.monotonic())
                    if trial["case"] == "cancel" and name != "pi" and not output:
                        send(jsonrpc="2.0", method="session/cancel", params=dict(sessionId=session))
                    output += text
            trial["terminal"] = time.monotonic()
            if not process.stdin.closed:
                process.stdin.close()
            if process.wait(timeout=max(0, deadline - time.monotonic())) or list(Path(home).iterdir()):
                raise ValueError("unclean shutdown")
            if trial["case"] == "cancel":
                return cancelled and output == "O" and server.cancelled.wait(2) and trial["closed"]
            if trial["case"] in ("disconnect", "refused"):
                return not stopped and output != ANSWER
            return stopped and output == ANSWER
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
            reader.join(timeout=1)
            trial["start"] = start
            trial["end"] = time.monotonic()


def trial(args, name, case, history, prompt, initial, index):
    state = dict(case=case, model=args.model, history=history, prompt=prompt)
    row = dict(round=index, harness=name, case=case, passed=False)
    with ThreadingHTTPServer(("127.0.0.1", 0), Route) as server:
        server.trial = state
        server.live_port = args.live_port
        server.cancelled = threading.Event()
        worker = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        worker.start()
        try:
            ok = run_process(args, server, name, history, prompt)
            row["passed"] = ok and state.get("matched", False) and state["attempts"] == 1
        except (KeyError, ValueError, OSError, subprocess.TimeoutExpired, queue.Empty) as error:
            row["failure"] = "timeout" if isinstance(error, (queue.Empty, subprocess.TimeoutExpired)) else type(error).__name__
        finally:
            server.shutdown()
            worker.join()
    for timestamp, field in [("initialized", "initialize_ms"), ("request_time", "request_ms"),
                             ("first_text_time", "first_text_ms"), ("terminal", "terminal_ms"), ("end", "exit_ms")]:
        if timestamp in state:
            row[field] = round(1000 * (state[timestamp] - state["start"]), 2)
    row["attempts"] = state.get("attempts", 0)
    if case == "cancel" and "terminal" in state and "first_text_time" in state:
        row["cancel_to_terminal_ms"] = round(1000 * (state["terminal"] - state["first_text_time"]), 2)
    if "pi_versions" in state:
        row["pi_versions"] = state["pi_versions"]
    if "request" in state:
        request = state["request"]
        row["request_bytes"] = len(json.dumps(request, separators=(",", ":")).encode())
        row["prefix"] = extends(initial, request)
        if case in ("extended", "edited", "trimmed"):
            row["passed"] &= initial is not None and row["prefix"] == (case == "extended")
    if args.live_port and "usage" not in state:
        row["usage_missing"] = True
    if "usage" in state:
        try:
            row.update(usage_total(state["usage"], args.prices))
        except (KeyError, TypeError, ValueError, AttributeError):
            row["usage_invalid"] = True
    return row, state.get("request")


def totals(runs):
    def total(key):
        if all(row.get(key) is not None for row in runs):
            return sum(row[key] for row in runs)
        return None

    passed = sum(row["passed"] for row in runs)
    prompt, cached = total("input_tokens"), total("cached_tokens")
    cost = total("priced_usd")
    return dict(trials=len(runs), passed=passed,
                input_tokens=prompt, cached_tokens=cached,
                uncached_tokens=prompt - cached if prompt is not None and cached is not None else None,
                cache_read_fraction=cached / prompt if prompt and cached is not None else None,
                output_tokens=total("output_tokens"),
                usd_per_success=cost / passed if cost is not None and passed else None)


def distribution(rows, field):
    values = sorted(row[field] for row in rows if field in row and row["passed"])
    return dict(samples=len(values), median_ms=statistics.median(values) if values else None,
                p95_ms=values[math.ceil(len(values) * 0.95) - 1] if values else None)


def summarize(runs):
    answers = [r for r in runs if r["case"] in ("initial", "extended", "edited", "trimmed")]
    batches = {(r["round"], r["case"]): r["batch_seconds"] for r in answers}
    elapsed = sum(batches.values())
    return dict(**totals(runs), **distribution(answers, "first_text_ms"),
                startup=distribution(answers, "initialize_ms"),
                completion=distribution(answers, "terminal_ms"),
                shutdown_included=distribution(answers, "exit_ms"),
                cancellation=distribution(runs, "cancel_to_terminal_ms"),
                answers_per_active_second=sum(r["passed"] for r in answers) / elapsed if elapsed else None,
                by_case={case: totals([r for r in runs if r["case"] == case])
                         for case in sorted({r["case"] for r in runs})})


def run_trials(args, names):
    faults = [("refused", [], "Return OK."), ("disconnect", [], "Return OK."), ("cancel", [], "Return OK.")]
    with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        for index in range(args.rounds):
            previous = {}
            offset = index % len(names)
            order = names[offset:] + names[:offset]
            inputs = {}
            seeds = {}
            for condition, name in enumerate(names):
                for client in range(args.concurrency):
                    # Distinct equal-length labels keep one live client's long prefix out of another's trial.
                    seed = f"{condition} {secrets.randbelow(10**9):09d}" if args.live_port else f"{index} {client}"
                    seeds[name, client] = seed
                    inputs[name, client] = workloads(seed) + ([] if args.live_port else faults)
            for position in range(len(inputs[names[0], 0])):
                for name in order:
                    batch_start = time.monotonic()
                    futures = []
                    for client in range(args.concurrency):
                        case, history, prompt = inputs[name, client][position]
                        futures.append(pool.submit(trial, args, name, case, history, prompt,
                                                   previous.get((name, client)), index))
                    results = [future.result() for future in futures]
                    batch_seconds = time.monotonic() - batch_start
                    remaining = remaining_worker_processes() if args.isolated_image else None
                    for client, (row, request) in enumerate(results):
                        if remaining is not None:
                            row["remaining_processes_after_batch"] = remaining
                        row["batch_seconds"] = batch_seconds
                        row["client"] = client
                        row["workload_seed"] = seeds[name, client]
                        if row["case"] == "initial":
                            previous[name, client] = request
                        print(json.dumps(row), flush=True)
                        yield row


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("agent", type=Path)
    parser.add_argument("--pi-root", type=Path, help="directory containing node_modules")
    parser.add_argument("--component", type=Path)
    parser.add_argument("--baseline-agent", type=Path, help="another launcher for the same --component file")
    parser.add_argument("--embedded", action="store_true", help="also run the bundled hosted guest")
    parser.add_argument("--verify-supervisor", action="store_true")
    parser.add_argument("--isolated-image", help="require the Linux container isolation checks")
    parser.add_argument("--require-usage", action="store_true", help="fail closed on missing cache or price evidence")
    parser.add_argument("--model", default="sample")
    parser.add_argument("--concurrency", type=int, default=1)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--live-port", type=int)
    parser.add_argument("--prices", nargs=3, type=float, metavar=("INPUT", "CACHED", "OUTPUT"))
    args = parser.parse_args()
    if args.isolated_image:
        if args.live_port is not None:
            parser.error("isolated workers cannot use a live route")
        checks = isolated_worker()
        print(json.dumps(dict(case="isolation", image=args.isolated_image, checks=checks, passed=all(checks.values()))), flush=True)
        if not all(checks.values()):
            return 1
    if args.require_usage and (not args.live_port or not args.prices):
        parser.error("--require-usage needs a live route and prices")
    if args.pi_root and not shutil.which("node"):
        parser.error("Pi requires Node on PATH")
    if not 1 <= args.concurrency <= 32:
        parser.error("use between 1 and 32 concurrent clients")
    if args.baseline_agent and not args.component:
        parser.error("a baseline agent needs --component")
    if args.verify_supervisor and not (args.component or args.embedded):
        parser.error("supervisor verification needs a guest component")
    if args.rounds < 1 or args.timeout < 1:
        parser.error("use positive rounds and timeout")
    if args.live_port is not None and not (0 < args.live_port < 65536 and os.getenv("BENCHMARK_PROXY_KEY") and args.model != "sample"):
        parser.error("a live trial needs a loopback port, --model and BENCHMARK_PROXY_KEY")
    if args.prices and (not args.live_port or any(not math.isfinite(n) or n < 0 for n in args.prices)):
        parser.error("supply nonnegative live rates per million tokens")
    names = ["native"] + (["pi"] if args.pi_root else []) + (["wasm"] if args.component else [])
    if args.baseline_agent:
        names.append("baseline")
    if args.embedded:
        names.append("embedded")

    def digest(path):
        with path.open("rb") as file:
            return hashlib.file_digest(file, "sha256").hexdigest()

    print(json.dumps(dict(started=datetime.now(timezone.utc).isoformat(), concurrency=args.concurrency,
                          timeout_seconds=args.timeout, platform=platform.platform(),
                          node=subprocess.check_output(["node", "--version"], text=True).strip() if args.pi_root else None,
                          live=bool(args.live_port), prices=args.prices,
                          model=args.model, rounds=args.rounds, agent_sha256=digest(args.agent),
                          baseline_sha256=digest(args.baseline_agent) if args.baseline_agent else None,
                          component_sha256=digest(args.component) if args.component else None)))
    startup_ok = not args.verify_supervisor or verify_supervisor(args)
    rows = list(run_trials(args, names))
    for name in names:
        runs = [r for r in rows if r["harness"] == name]
        print(json.dumps(dict(harness=name, **summarize(runs))))
    usage_ok = not args.require_usage or all(row.get("priced_usd") is not None for row in rows)
    clean = all(row.get("remaining_processes_after_batch", 0) == 0 for row in rows)
    return int(not startup_ok or not usage_ok or not clean or not all(row["passed"] for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
