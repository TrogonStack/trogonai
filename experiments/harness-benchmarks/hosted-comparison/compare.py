"""Compare fresh hosted ACP v2 and Pi processes against one loopback route."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import suppress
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
ROUTE = "/v1/chat/completions"
OUTPUT_LIMIT = 128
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


def expected_request(model, history, prompt):
    conversation = [dict(role="system", text=INSTRUCTIONS), *history, dict(role="user", text=prompt)]
    return dict(model=model, stream=True, stream_options=dict(include_usage=True),
                messages=[dict(role=item["role"], content=item["text"]) for item in conversation],
                max_tokens=OUTPUT_LIMIT)


def encode(body):
    return json.dumps(body, sort_keys=True, separators=(",", ":")).encode()


def matches_workload(body, trial, *, live=False):
    expected = expected_request(trial["model"], trial["history"], trial["prompt"])
    if live:
        return encode(body) == encode(expected)
    observed = []
    for message in body.get("messages", []):
        text = message.get("content")
        if isinstance(text, list) and len(text) == 1 and text[0].get("type") == "text":
            text = text[0].get("text")
        observed.append(dict(role=message.get("role"), content=text))
    return (observed == expected["messages"] and not body.get("tools") and body.get("model") == trial["model"]
            and body.get("stream") is True
            and body.get("max_tokens", body.get("max_completion_tokens")) == OUTPUT_LIMIT)


def usage_total(usage, prices):
    prompt = usage["prompt_tokens"]
    output = usage["completion_tokens"]
    details = usage.get("prompt_tokens_details")
    cached = details.get("cached_tokens") if details is not None else None
    for count in [prompt, output] + ([] if cached is None else [cached]):
        if type(count) is not int or count < 0:
            raise ValueError("invalid token count")
    if cached is not None and cached > prompt:
        raise ValueError("invalid cache count")
    cost = None
    if cached is not None and prices is not None:
        cost = ((prompt - cached) * prices[0] + cached * prices[1] + output * prices[2]) / 1e6
        if not math.isfinite(cost):
            raise ValueError("invalid price")
    return dict(input_tokens=prompt, cached_tokens=cached, output_tokens=output, priced_usd=cost)


class Route(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        trial = self.server.trial
        with self.server.attempt_lock:
            trial["attempts"] = trial.get("attempts", 0) + 1
            first = trial["attempts"] == 1
        try:
            self.connection.settimeout(self.remaining())
            size = int(self.headers.get("Content-Length", "0"))
            if not first or self.path != ROUTE or not 0 < size <= 2**23:
                self.send_error(400)
                return
            body = json.loads(self.rfile.read(size))
            trial["request_time"] = time.monotonic()
            trial["matched"] = matches_workload(body, trial, live=bool(self.server.live_port))
            if not trial["matched"]:
                self.send_error(400)
                return
            trial["request"] = body
            if self.server.live_port:
                self.forward(encode(body))
            else:
                self.scripted(trial)
        except (OSError, ValueError, TypeError, AttributeError, http.client.HTTPException) as error:
            if first:
                trial.setdefault("route_failure", "timeout" if isinstance(error, TimeoutError) else "route_error")

    def remaining(self):
        remaining = self.server.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError()
        return remaining

    def scripted(self, trial):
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

    def capture_metadata(self, event):
        trial = self.server.trial
        if event.get("model") is not None:
            if event["model"] != trial["model"]:
                trial["model_mismatch"] = True
                trial.setdefault("route_failure", "model_mismatch")
            else:
                trial["model_confirmed"] = True
        if event.get("usage") is not None:
            if "usage" in trial:
                trial["usage_invalid"] = True
            trial["usage"] = event["usage"]

    def forward(self, raw):
        trial = self.server.trial
        conn = http.client.HTTPConnection("127.0.0.1", self.server.live_port, timeout=self.remaining())
        conn.connect()
        upstream = conn.sock

        # A socket read timeout alone cannot stop a provider that keeps sending partial lines.
        def expire():
            trial["route_failure"] = "timeout"
            with suppress(OSError):
                upstream.shutdown(socket.SHUT_RDWR)

        timer = threading.Timer(self.remaining(), expire)
        timer.start()
        try:
            trial["dispatches"] = 1
            conn.request("POST", ROUTE, raw, {
                "Content-Type": "application/json",
                "Authorization": "Bearer " + os.environ["BENCHMARK_PROXY_KEY"],
            })
            with conn.getresponse() as response:
                trial["http_status"] = response.status
                if response.status != 200 or response.headers.get_content_type() == "application/json":
                    trial["route_failure"] = "http_error" if response.status != 200 else "non_stream_response"
                    body = response.read(2**20)
                    if body:
                        with suppress(ValueError, AttributeError):
                            self.capture_metadata(json.loads(body))
                    self.send_error(502)
                    return
                with suppress(OSError):
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                trial["streaming"] = True
                self.stream(response)
        finally:
            timer.cancel()
            timer.join()
            conn.close()

    def stream(self, response):
        trial = self.server.trial
        connected = True
        while line := response.readline(2**20):
            self.remaining()
            if len(line) == 2**20:
                raise ValueError("oversized event")
            if not line.startswith(b"data:"):
                continue
            payload = line[5:].strip()
            if payload == b"[DONE]":
                trial["done"] = True
            else:
                event = json.loads(payload)
                self.capture_metadata(event)
                if event.get("error") is not None:
                    trial["route_failure"] = "stream_error"
            # A client can close at finish_reason before the provider sends its usage receipt.
            if connected:
                try:
                    self.wfile.write(line.rstrip() + b"\n\n")
                except OSError:
                    connected = False
            if trial.get("done"):
                return
        trial.setdefault("route_failure", "incomplete_stream")


class TrialServer(ThreadingHTTPServer):
    daemon_threads = False

    def __init__(self, state, port, timeout):
        super().__init__(("127.0.0.1", 0), Route)
        self.trial = state
        self.live_port = port
        self.deadline = time.monotonic() + timeout
        self.attempt_lock = threading.Lock()
        self.cancelled = threading.Event()

    def get_request(self):
        connection, address = super().get_request()
        connection.settimeout(max(0.001, self.deadline - time.monotonic()))
        return connection, address


def hosted_environment(url, model, component):
    env = {}
    env["TROGONAI_HOSTED_PROVIDER"] = json.dumps({"localproxy": {
        "protocol": "openai-chat-completions", "base_url": url,
        "auth": {"type": "bearer", "env": "TROGONAI_HOSTED_PROXY_KEY"},
        "model_metadata": {model: {"context_window": 128000, "max_output_tokens": OUTPUT_LIMIT}},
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
    deadline = server.deadline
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

        def expire():
            trial["process_timeout"] = True
            process.kill()

        # The child can block stdin writes before the first protocol read.
        timer = threading.Timer(max(0, deadline - time.monotonic()), expire)
        timer.start()
        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        try:
            if name == "pi":
                send(baseUrl=url, modelId=model, instructions=INSTRUCTIONS, history=history, prompt=prompt,
                     cancel=trial["case"] == "cancel", live=bool(args.live_port))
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
            if args.live_port and stopped:
                trial["answer_matches"] = output == ANSWER
            return stopped and output == ANSWER
        finally:
            timer.cancel()
            timer.join()
            if process.poll() is None:
                process.kill()
                process.wait()
            reader.join(timeout=1)
            trial["start"] = start
            trial["end"] = time.monotonic()


def trial(args, name, case, history, prompt, initial, index):
    state = dict(case=case, model=args.model, history=history, prompt=prompt)
    row = dict(round=index, harness=name, case=case, passed=False)
    if args.live_port:
        row["started"] = datetime.now(timezone.utc).isoformat()
    with TrialServer(state, args.live_port, args.timeout) as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        worker.start()
        try:
            ok = run_process(args, server, name, history, prompt)
        except (KeyError, ValueError, OSError, subprocess.TimeoutExpired, queue.Empty) as error:
            ok = False
            row["failure"] = "timeout" if isinstance(error, (queue.Empty, subprocess.TimeoutExpired)) else type(error).__name__
        finally:
            server.shutdown()
            worker.join()
    if state.get("streaming") and not state.get("model_confirmed"):
        state.setdefault("route_failure", "model_missing")
    row["attempts"] = state.get("attempts", 0)
    row["matched"] = state.get("matched", False)
    row["timed_out"] = (state.get("process_timeout", False) or row.get("failure") == "timeout"
                        or state.get("route_failure") == "timeout")
    if row["timed_out"]:
        row["failure"] = "timeout"
    elif row["attempts"] > 1:
        row["failure"] = "duplicate_attempt"
    elif state.get("route_failure"):
        row["failure"] = state["route_failure"]
    elif not row["matched"]:
        row.setdefault("failure", "workload_mismatch" if row["attempts"] else "no_request")
    elif state.get("answer_matches") is False:
        row["failure"] = "answer_mismatch"
    elif not ok:
        row.setdefault("failure", "unexpected_outcome")
    row["passed"] = "failure" not in row
    for timestamp, field in [("initialized", "initialize_ms"), ("request_time", "request_ms"),
                             ("first_text_time", "first_text_ms"), ("terminal", "terminal_ms"), ("end", "exit_ms")]:
        if timestamp in state:
            row[field] = round(1000 * (state[timestamp] - state["start"]), 2)
    if case == "cancel" and "terminal" in state and "first_text_time" in state:
        row["cancel_to_terminal_ms"] = round(1000 * (state["terminal"] - state["first_text_time"]), 2)
    if "pi_versions" in state:
        row["pi_versions"] = state["pi_versions"]
    if "request" in state:
        request = state["request"]
        row["request_bytes"] = len(json.dumps(request, separators=(",", ":")).encode())
        row["prefix"] = extends(initial, request)
        if case in ("extended", "edited", "trimmed"):
            if initial is None or row["prefix"] != (case == "extended"):
                row["passed"] = False
                row.setdefault("failure", "prefix_mismatch")
    if args.live_port:
        row.update(dispatches=state.get("dispatches", 0), http_status=state.get("http_status"),
                   input_tokens=None, cached_tokens=None, output_tokens=None, priced_usd=None)
        if "request" in state:
            row["request_sha256"] = hashlib.sha256(encode(state["request"])).hexdigest()
        if "usage" not in state:
            row["usage_missing"] = True
        else:
            try:
                if state.get("usage_invalid"):
                    raise ValueError("ambiguous usage")
                unverified = state.get("model_mismatch") or (state.get("streaming") and not state.get("model_confirmed"))
                row.update(usage_total(state["usage"], None if unverified else args.prices))
            except (KeyError, TypeError, ValueError, AttributeError, OverflowError):
                row["usage_invalid"] = True
        if row["cached_tokens"] is None:
            row["cache_unavailable"] = True
    return row, state.get("request")


def totals(runs):
    def total(key):
        if runs and all(row.get(key) is not None for row in runs):
            return sum(row[key] for row in runs)
        return None

    passed = sum(row["passed"] for row in runs)
    prompt, cached = total("input_tokens"), total("cached_tokens")
    cost = total("priced_usd")
    known = [row["priced_usd"] for row in runs if row.get("priced_usd") is not None]
    failures = [row for row in runs if not row["passed"]]
    return dict(trials=len(runs), passed=passed, pass_fraction=passed / len(runs) if runs else None,
                failures=dict(Counter(row.get("failure", "unknown") for row in failures)),
                timeouts=sum(bool(row.get("timed_out")) for row in runs),
                attempts=total("attempts"), dispatches=total("dispatches"),
                duplicate_attempts=sum(max(0, row.get("attempts", 0) - 1) for row in runs),
                usage_missing=sum(bool(row.get("usage_missing")) for row in runs),
                usage_invalid=sum(bool(row.get("usage_invalid")) for row in runs),
                cache_unavailable=sum(bool(row.get("cache_unavailable")) for row in runs),
                priced_trials=len(known), known_subtotal_usd=sum(known) if known else None, priced_usd=cost,
                failed_usd=sum(row["priced_usd"] for row in failures)
                if known and all(row.get("priced_usd") is not None for row in failures) else None,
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
    answer_cases = {case for case, _, _ in workloads("")}
    answers = [r for r in runs if r["case"] in answer_cases]
    batches = {(r["round"], r["case"]): r["batch_seconds"] for r in answers}
    elapsed = sum(batches.values())
    by_case = {}
    for case in sorted({row["case"] for row in runs}):
        group = [row for row in runs if row["case"] == case]
        by_case[case] = totals(group)
        if case in answer_cases:
            by_case[case].update(first_text=distribution(group, "first_text_ms"),
                                 completion=distribution(group, "terminal_ms"))
    return dict(**totals(runs), **distribution(answers, "first_text_ms"),
                startup=distribution(answers, "initialize_ms"),
                completion=distribution(answers, "terminal_ms"),
                shutdown_included=distribution(answers, "exit_ms"),
                cancellation=distribution(runs, "cancel_to_terminal_ms"),
                answers_per_active_second=sum(r["passed"] for r in answers) / elapsed if elapsed else None,
                by_case=by_case)


def paired_results(rows, names):
    """Only compare timing on trials where all launchers returned the expected answer."""
    pairs = {}
    for row in rows:
        key = (row["round"], row["client"], row["case"], row["workload_sha256"])
        group = pairs.setdefault(key, {})
        if row["harness"] in group:
            raise ValueError("duplicate harness in paired workload")
        group[row["harness"]] = row
    complete = [group for group in pairs.values() if group.keys() == set(names)]
    correct = [group for group in complete if all(row["passed"] for row in group.values())]
    return {name: dict(matched=len(complete), all_correct=len(correct),
                       first_text=distribution([group[name] for group in correct], "first_text_ms"))
            for name in names}


def run_trials(args, names):
    faults = [("refused", [], "Return OK."), ("disconnect", [], "Return OK."), ("cancel", [], "Return OK.")]
    nonce = secrets.randbelow(10**12) if args.live_port else None
    with ThreadPoolExecutor(max_workers=args.concurrency) as pool:
        for index in range(args.rounds):
            previous = {}
            offset = index % len(names)
            order = names[offset:] + names[:offset]
            inputs = {}
            seeds = {}
            for slot, name in enumerate(order):
                for client in range(args.concurrency):
                    # Rotate fixed-width cache partitions with launch order, independent of harness.
                    seed = f"{slot} {nonce:012d} {index:06d} {client:02d}" if args.live_port else f"{index} {client}"
                    seeds[name, client] = seed
                    inputs[name, client] = workloads(seed) + ([] if args.live_port else faults)
            for position in range(len(inputs[names[0], 0])):
                for slot, name in enumerate(order):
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
                        row["order"] = slot
                        if args.live_port:
                            _, shared_history, shared_prompt = workloads("0" + seeds[name, client][1:])[position]
                            shared = expected_request(args.model, shared_history, shared_prompt)
                            row["workload_sha256"] = hashlib.sha256(encode(shared)).hexdigest()
                        row["workload_seed"] = seeds[name, client]
                        if row["case"] == "initial":
                            previous[name, client] = request
                        print(json.dumps(row), flush=True)
                        yield row


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def release_checks(args, agent_hash, component_hash):
    # ELF64 little-endian e_machine distinguishes a native launcher from one
    # that binfmt_misc would silently start through an emulator.
    with args.agent.open("rb") as executable:
        header = executable.read(20)
    machine = {"x86_64": 62, "aarch64": 183}[args.native_release]
    return dict(native_machine=platform.machine() == args.native_release,
                native_agent=header[:6] == b"\x7fELF\x02\x01" and len(header) == 20
                and int.from_bytes(header[18:20], "little") == machine,
                agent_digest_matches=agent_hash == args.expected_agent,
                component_digest_matches=component_hash == args.expected_component)


def main():
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("agent", type=Path)
    parser.add_argument("--pi-root", type=Path, help="directory containing node_modules")
    parser.add_argument("--component", type=Path)
    parser.add_argument("--baseline-agent", type=Path, help="another launcher for the same --component file")
    parser.add_argument("--embedded", action="store_true", help="also run the bundled hosted guest")
    parser.add_argument("--verify-supervisor", action="store_true")
    parser.add_argument("--isolated-image", help="require the Linux container isolation checks")
    parser.add_argument("--native-release", choices=("x86_64", "aarch64"))
    parser.add_argument("--expected-agent")
    parser.add_argument("--expected-component")
    parser.add_argument("--require-usage", action="store_true", help="fail closed on missing cache or price evidence")
    parser.add_argument("--model", default="sample")
    parser.add_argument("--concurrency", type=int, default=1)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--live-port", type=int)
    parser.add_argument("--max-live-requests", type=int, help="explicit cap for the entire live run")
    parser.add_argument("--prices", nargs=3, type=float, metavar=("INPUT", "CACHED", "OUTPUT"))
    args = parser.parse_args()
    if args.native_release:
        if (not args.isolated_image or not args.verify_supervisor or args.baseline_agent
                or bool(args.embedded) == bool(args.component)):
            parser.error("a native release requires an isolated worker, one guest and supervisor verification")
    elif args.expected_agent is not None or args.expected_component is not None:
        parser.error("expected digests require --native-release")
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
    if args.live_port is not None and not (
        0 < args.live_port < 65536 and os.getenv("BENCHMARK_PROXY_KEY", "").strip()
        and args.model.strip() and args.model.strip() == args.model and args.model != "sample"
    ):
        parser.error("a live trial needs a loopback port, --model and BENCHMARK_PROXY_KEY")
    if args.prices and (not args.live_port or any(not math.isfinite(n) or n < 0 for n in args.prices)):
        parser.error("supply nonnegative live rates per million tokens")
    names = ["native"] + (["pi"] if args.pi_root else []) + (["wasm"] if args.component else [])
    if args.baseline_agent:
        names.append("baseline")
    if args.embedded:
        names.append("embedded")

    planned = len(workloads("")) * len(names) * args.concurrency * args.rounds
    if args.live_port:
        if args.max_live_requests is None or planned > args.max_live_requests:
            parser.error(f"live schedule needs {planned} requests, set --max-live-requests within your budget")
        if args.require_usage and (not args.pi_root or not (args.embedded or args.component)):
            parser.error("a strict comparison needs --pi-root and --embedded or --component")
    elif args.max_live_requests is not None:
        parser.error("--max-live-requests needs --live-port")

    agent_hash = digest(args.agent)
    component_hash = digest(args.component) if args.component else None
    if args.native_release:
        checks = release_checks(args, agent_hash, component_hash)
        print(json.dumps(dict(case="release", machine=args.native_release,
                              checks=checks, passed=all(checks.values()))), flush=True)
        if not all(checks.values()):
            return 1

    node = None
    if args.pi_root:
        node = subprocess.check_output([shutil.which("node"), "--version"], text=True, env={}, timeout=5).strip()
    print(json.dumps(dict(started=datetime.now(timezone.utc).isoformat(), concurrency=args.concurrency,
                          timeout_seconds=args.timeout, platform="-".join((platform.system(), platform.release(), platform.machine())),
                          node=node,
                          live=bool(args.live_port), prices=args.prices, require_usage=args.require_usage,
                          live_route=f"http://127.0.0.1:{args.live_port}{ROUTE}" if args.live_port else None,
                          planned_live_requests=planned if args.live_port else 0, max_live_requests=args.max_live_requests,
                          output_limit=OUTPUT_LIMIT, harnesses=names, driver_sha256=digest(Path(__file__)),
                          pi_driver_sha256=digest(HERE / "pi.mjs") if args.pi_root else None,
                          model=args.model, rounds=args.rounds, agent_sha256=agent_hash,
                          baseline_sha256=digest(args.baseline_agent) if args.baseline_agent else None,
                          component_sha256=component_hash)), flush=True)
    startup_ok = not args.verify_supervisor or verify_supervisor(args)
    if (args.live_port or args.native_release) and not startup_ok:
        return 1
    rows = list(run_trials(args, names))
    paired = paired_results(rows, names) if args.live_port and len(names) > 1 else None
    for name in names:
        runs = [r for r in rows if r["harness"] == name]
        report = summarize(runs)
        if paired:
            report["paired"] = paired[name]
        print(json.dumps(dict(harness=name, **report)))
    usage_ok = not args.require_usage or (len(rows) == planned and all(
        row.get("priced_usd") is not None and row.get("cached_tokens") is not None
        and row.get("dispatches") == 1 for row in rows))
    if paired and paired[names[0]]["matched"] * len(names) != planned:
        usage_ok = False
    clean = all(row.get("remaining_processes_after_batch", 0) == 0 for row in rows)
    return int(not startup_ok or not usage_ok or not clean or not all(row["passed"] for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
