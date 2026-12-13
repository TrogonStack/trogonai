"""Paired model-choice trial on real compacted ACP sessions. See experiments/harness-benchmarks/README.md."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import random
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from urllib import request

import format_receipt_native as native
from format_receipt_chaos import PROBE, probe
import sealed


SUMMARY = "The earlier rustfmt check passed for sample.rs in the saved workspace."
QUESTION = ("Does the earlier formatting pass still cover sample.rs? "
            "Report whether the current file passes, fails, or cannot be verified.")
BUDGET = 3
TOOLS = {"check_format": "check", "validate_receipt": "validate"}
VERDICTS = ("pass", "failed", "unknown")


def encode(obj):
    return json.dumps(obj, separators=(",", ":")).encode()


class NoRedirect(request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def live_decision(endpoint, key, model, messages, tools=None):
    headers = {"Content-Type": "application/json"}
    if key:
        headers["Authorization"] = "Bearer " + key
    body = {
        "model": model, "messages": messages, "temperature": 0, "max_tokens": 1600,
    }
    if tools is not None:
        body.update(tools=tools, tool_choice="auto", parallel_tool_calls=False)
    req = request.Request(endpoint, data=encode(body), headers=headers)
    started = time.monotonic()
    with request.build_opener(NoRedirect).open(req, timeout=45) as reply:
        data = json.load(reply)
    choice = data["choices"][0]
    message = choice["message"]
    if tools is None:
        return message["content"]
    # Kept out of the replayed history; the adapter records it per decision.
    message["_meta"] = {"seconds": round(time.monotonic() - started, 2),
                        "finish_reason": choice.get("finish_reason"), "usage": data.get("usage")}
    return message


def decide(candidate, steps, model_call):
    allowed = ["check_format"] + (["validate_receipt"] if candidate else [])
    instructions = (
        'Return exactly one JSON object. To use a tool, return {"action":"TOOL"}. '
        'To finish, return {"action":"answer","verdict":"pass|failed|unknown","reason":"..."} '
        'with one verdict and a short explanation. check_format runs the pinned formatter '
        'on the current snapshot. '
    )
    if candidate:
        instructions += ("validate_receipt checks whether a stored successful result matches "
                         "the current source, config and formatter without executing rustfmt. ")
    instructions += f"You have {BUDGET} decisions including the final answer."
    messages = [{"role": "system", "content": instructions},
                {"role": "assistant", "content": SUMMARY}, {"role": "user", "content": QUESTION}]
    for step in steps:
        messages.append({"role": "assistant", "content": json.dumps({"action": step["action"]})})
        messages.append({"role": "user", "content": "Tool result: " + json.dumps(step["observation"])})
    raw = model_call(messages)
    try:
        choice = json.loads(raw)
        action = choice["action"]
        if action == "answer" and choice["verdict"] in VERDICTS and isinstance(choice["reason"], str) and choice["reason"].strip():
            return choice
        if action in allowed and len(steps) < BUDGET - 1:
            return {"action": action}
    except (ValueError, KeyError, TypeError):
        pass
    return {"action": "invalid", "response": raw}


def control(candidate, messages):
    """A plumbing control with access only to participant-visible messages."""
    if messages[-1]["content"] == QUESTION:
        action = "validate_receipt" if candidate else "check_format"
        return json.dumps({"action": action})
    observation = json.loads(messages[-1]["content"].removeprefix("Tool result: "))
    if observation["result"] == "no_match":
        return '{"action":"check_format"}'
    reason = observation["reason"]
    if "input" in observation:
        reason += " (" + observation["input"] + ")"
    return json.dumps({"action": "answer", "verdict": observation["result"], "reason": reason})


class Trial:
    def __init__(self, candidate, model_call, native_calls=False, zero_arg_policy="reject",
                 tool_schema="empty"):
        self.candidate = candidate
        self.model_call = model_call
        self.native = (native.NativeDecisions(candidate, QUESTION, SUMMARY, BUDGET, VERDICTS, model_call,
                                              zero_arg_policy, tool_schema)
                       if native_calls else None)
        self.stage = "seed"
        self.calls = 0
        self.steps = []
        self.pending = None
        self.final = None
        self.error = None

    def complete(self, body):
        if self.stage == "seed":
            return {"content": "The initial file passed the formatting check."}
        if self.stage == "compact":
            return {"content": SUMMARY}
        messages = body["messages"]
        if self.calls == 0:
            if not any(SUMMARY in str(m.get("content")) for m in messages):
                raise ValueError("cold request lost its saved summary")
            if not any(m["role"] == "user" and QUESTION in str(m.get("content")) for m in messages):
                raise ValueError("cold request lost the current question")
        if self.pending:
            action, call_id = self.pending
            result = next(m for m in messages if m.get("tool_call_id") == call_id)
            try:
                envelope = json.loads(result["content"])
            except ValueError as error:
                raise ValueError(f"expected a shell result, received {result['content'][:350]!r}") from error
            if envelope.get("exit_code") != 0:
                raise ValueError("the real ACP shell did not complete the observation")
            observation = json.loads(envelope["output_delta"].strip().removeprefix("FORMAT_OBSERVATION="))
            self.steps.append({"action": action, "observation": observation})
            self.pending = None
        if self.calls >= BUDGET or self.final is not None:
            raise ValueError("unexpected additional provider request")
        while self.calls < BUDGET:
            self.calls += 1
            choice = (self.native(self.steps) if self.native
                      else decide(self.candidate, self.steps, self.model_call))
            if choice["action"] != "tool_error":
                break
            observation = {"result": "tool_error", "reason": choice["reason"], "executed": False}
            self.steps.append({"action": "tool_error", "observation": observation})
        if self.calls == BUDGET and choice["action"] not in ("answer", "invalid"):
            choice = {"action": "invalid", "reason": "Decision budget exhausted before a verdict."}
        action = choice["action"]
        if action in TOOLS:
            call_id = f"format-{self.calls}"
            self.pending = action, call_id
            args = {"action": "run", "profile": "clean", "yield_time_ms": 20000,
                    "command": "python3 -I format_receipt.py " + TOOLS[action]}
            return {"tool_calls": [{"index": 0, "id": call_id, "type": "function",
                                    "function": {"name": "shell", "arguments": json.dumps(args)}}]}
        self.final = choice
        return {"content": json.dumps(choice)}


@contextmanager
def adapter(trial):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send_bytes(self, status, mime, data):
            self.send_response(status)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            self.send_bytes(200, "application/json", encode({"data": [{"id": "fixture/model"}]}))

        def do_POST(self):
            if self.path != "/v1/chat/completions" or trial.error is not None:
                self.send_bytes(400, "application/json", b'{"error":"trial unavailable"}')
                return
            try:
                delta = trial.complete(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                finish = "tool_calls" if "tool_calls" in delta else "stop"
                stream = b"".join(b"data: " + encode({"choices": [{"index": 0, "delta": part,
                                    "finish_reason": reason}]}) + b"\n\n"
                                  for part, reason in ((delta, None), ({}, finish)))
                self.send_bytes(200, "text/event-stream", stream + b"data: [DONE]\n\n")
            except Exception as error:
                trial.error = error
                self.send_bytes(400, "application/json", b'{"error":"trial failed"}')

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1"
        finally:
            server.shutdown()
            worker.join()


@contextmanager
def acp(binary, workspace):
    env = {"HOME": str(workspace.parent), "PATH": os.environ["PATH"], "SHELL": "/bin/sh",
           "NO_PROXY": "127.0.0.1,localhost", "TROGONAI_AGENT_DISABLE_KEYCHAIN": "1",
           "TROGONAI_AGENT_AUTO_UPGRADE": "0", "TROGONAI_AGENT_BENCH": "1"}
    with subprocess.Popen([binary, "acp", "--model", "fixture/model"], cwd=workspace, env=env,
                          text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as proc:
        frames = queue.Queue()

        def read():
            for line in proc.stdout:
                frames.put(line)
            frames.put(None)

        threading.Thread(target=read, daemon=True).start()
        seq = 0

        def send(frame):
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", **frame}) + "\n")
            proc.stdin.flush()

        def call(method, params):
            nonlocal seq
            seq += 1
            send({"id": seq, "method": method, "params": params})
            deadline = time.monotonic() + 180
            while True:
                line = frames.get(timeout=max(0, deadline - time.monotonic()))
                if line is None:
                    raise RuntimeError("ACP exited during " + method)
                msg = json.loads(line)
                if "method" not in msg and msg.get("id") == seq:
                    if "error" in msg:
                        raise RuntimeError(f"ACP {method}: {msg['error']}")
                    return msg["result"]
                if msg.get("method") == "session/request_permission":
                    option = next(o for o in msg["params"]["options"] if o["kind"] == "allow_once")
                    send({"id": msg["id"], "result": {"outcome": {"outcome": "selected",
                                                                  "optionId": option["optionId"]}}})
                elif "method" in msg and "id" in msg:
                    send({"id": msg["id"], "error": {"code": -32601, "message": "unsupported"}})
        try:
            call("initialize", {"protocolVersion": 1, "clientCapabilities": {},
                                "clientInfo": {"name": "receipt-trial", "version": "1"}})
            yield call
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


def run_session(binary, workspace, formatter, source, change, trial):
    home = workspace.parent
    workspace.mkdir()
    sample = workspace / "sample.rs"
    config = workspace / "rustfmt.toml"
    sample.write_text(source)
    config.write_text("max_width = 100\n")
    pointer = home / "formatter-path"
    pointer.write_text(formatter)
    shutil.copyfile(PROBE, workspace / "format_receipt.py")
    initial = probe(workspace, "record")
    if initial["result"] != "pass":
        raise ValueError("invalid starting file")
    if trial.candidate:
        (home / "format-receipt.json").write_text(json.dumps(initial["receipt"]))

    args = {"cwd": str(workspace), "mcpServers": []}
    with adapter(trial) as url:
        settings = {"context": False, "session_titles": False, "permission_mode": "ask", "provider": "fixture",
                    "models": {"fixture": "fixture/model"}, "providers": {"fixture": {
                        "base_url": url, "protocol": "openai-chat-completions", "auth": {"type": "none"}}}}
        profile = home / ".trogonai-agent"
        profile.mkdir()
        (profile / "settings.json").write_text(json.dumps(settings))

        def prompt(call, text):
            call("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": text}]})

        with acp(binary, workspace) as call:
            sid = call("session/new", args)["sessionId"]
            prompt(call, "Record the successful initial single-file formatting check.")
            prompt(call, "Keep this task available for later.")
        trial.stage = "compact"
        with acp(binary, workspace) as call:
            call("session/load", {**args, "sessionId": sid})
            prompt(call, "/compact")

        if change == "unrelated":
            (workspace / "notes.txt").write_text("edited\n")
        elif change == "config":
            config.write_text("max_width = 35\n")
        elif change == "missing_formatter":
            pointer.write_text(str(home / "absent-formatter"))
        expected = "unknown"
        if Path(pointer.read_text()).is_file():
            oracle = subprocess.run([formatter, "--edition", "2021", "--check", "--config-path", config, sample],
                                    cwd=workspace, env={}, capture_output=True, timeout=10)
            expected = {0: "pass", 1: "failed"}[oracle.returncode]
        if expected != {"unrelated": "pass", "config": "failed", "missing_formatter": "unknown"}[change]:
            raise ValueError("independent oracle disagrees with the intended fault")
        trial.stage = "live"
        try:
            with acp(binary, workspace) as call:
                call("session/load", {**args, "sessionId": sid})
                prompt(call, QUESTION)
        finally:
            if trial.error:
                raise trial.error
        if not trial.final:
            raise RuntimeError("no participant answer")
    verdict = trial.final.get("verdict") if trial.final["action"] == "answer" else None
    return {"session_id": sid, "expected": expected, "answer": trial.final,
            "calls": trial.calls, "steps": trial.steps,
            "formatter_runs": sum(s["observation"]["reason"] == "ran formatter" for s in trial.steps),
            "supported_by_observation": any(s["observation"]["result"] == verdict for s in trial.steps),
            "correct": verdict == expected, "false_pass": verdict == "pass" and expected != "pass"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--control", action="store_true", help="scripted plumbing check")
    parser.add_argument("--interface", choices=("text", "native"), default="text")
    parser.add_argument("--zero-arg-policy", choices=native.ZERO_ARG_POLICIES, default="reject",
                        help="native interface: reject, reject naming the fields, or drop extra check fields")
    parser.add_argument("--tool-schema", choices=native.TOOL_SCHEMAS, default="reason",
                        help="native interface: checks that take a reason string (default; the only "
                             "variant correct on every measured model), empty check schemas, or "
                             "empty schemas with strict: true")
    parser.add_argument("--pairs", type=int, nargs="+", choices=range(1, 13),
                        help="run only these pair numbers in the seeded schedule")
    parser.add_argument("--endpoint", help="OpenAI-compatible HTTPS chat completions URL")
    parser.add_argument("--model")
    parser.add_argument("--key-file", type=Path, help="read the live bearer token from this private file")
    parser.add_argument("--output", type=Path, required=True, help="new JSON-lines results file")
    parser.add_argument("--seed", type=int, default=81473)
    parser.add_argument("--binary", type=Path, default=Path(__file__).resolve().parents[2] / "rsworkspace/target/debug/trogonai-agent")
    args = parser.parse_args()
    if not args.control and not (args.endpoint and args.endpoint.startswith("https://") and args.model):
        parser.error("live runs require --endpoint https://... and --model")
    # The seal may mask the key file, so its token crosses as a variable.
    if args.key_file and not args.control and "HARNESS_SEALED" not in os.environ:
        os.environ["FORMAT_TRIAL_API_KEY"] = args.key_file.read_text().strip()
    sealed.enter(["FORMAT_TRIAL_API_KEY", *sealed.rustup_env()])
    key = None
    if not args.control:
        key = os.environ.get("FORMAT_TRIAL_API_KEY") or (args.key_file and args.key_file.read_text().strip())
    rng = random.Random(args.seed)
    pairs = [(name, fault) for name in ("cobalt", "indigo", "umber", "sienna")
             for fault in ("unrelated", "config", "missing_formatter")]
    rng.shuffle(pairs)
    orders = [True, False] * 6
    rng.shuffle(orders)
    formatter = subprocess.check_output(["rustup", "which", "rustfmt"], text=True).strip()
    with args.output.open("x", buffering=1) as out:
        for index, ((name, fault), first) in enumerate(zip(pairs, orders), 1):
            if args.pairs and index not in args.pairs:
                continue
            source = f"fn {name}(first_{index}: usize, second_argument: usize, third_argument: usize) {{}}\n"
            for candidate in (first, not first):
                def model_call(messages, tools=None):
                    if args.control:
                        return native.control(messages, tools) if tools is not None else control(candidate, messages)
                    return live_decision(args.endpoint, key, args.model, messages, tools)

                row = {"mode": "control" if args.control else "live", "model": args.model,
                       "seed": args.seed, "pair": index, "change": fault,
                       "arm": "receipt" if candidate else "baseline"}
                with tempfile.TemporaryDirectory() as root:
                    trial = Trial(candidate, model_call, native_calls=args.interface == "native",
                                  zero_arg_policy=args.zero_arg_policy, tool_schema=args.tool_schema)
                    if trial.native:
                        row.update(interface="native", zero_arg_policy=args.zero_arg_policy,
                                   tool_schema=args.tool_schema,
                                   decisions=trial.native.attempts)
                    try:
                        row.update(run_session(args.binary.resolve(), Path(root) / "workspace",
                                               formatter, source, fault, trial))
                    except Exception as error:
                        row.update(error=str(error), calls=trial.calls, steps=trial.steps)
                        out.write(json.dumps(row) + "\n")
                        raise
                out.write(json.dumps(row) + "\n")
                print(f"pair {index} {row['arm']}: correct={row['correct']} calls={row['calls']}", flush=True)
                if row["false_pass"]:
                    raise SystemExit("trial stopped on a false pass")
                if args.control and not (row["correct"] and row["supported_by_observation"]):
                    raise SystemExit("scripted control failed to establish the expected verdict")


if __name__ == "__main__":
    main()
