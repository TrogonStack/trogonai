"""Measure ADR#0105 Decision 0: does `invoke` plus kept values pay on a recall workload?

Each task is a logbook told one day per turn under a small context budget,
then one question. Two arms run the same tasks with the same tools, compaction
and limits. They differ only in what a program run by `run_script` can do:

- baseline: a program keeps nothing between runs and cannot ask the model,
  as `mcp_run_script` today. Delegation goes through the `delegate` tool.
- invoke: a program also has `store` (values kept for the Session), `history`
  (read-only, everything the model was shown, including compacted turns) and
  `invoke(prompt, inputs)`, which runs a child agent and resolves to its reply.

Both arms also have workspace file tools, as trogonai-agent sessions do.
Every model call counts toward the task's billed tokens: the agent's own,
its children's, and the calls that compact its context.
"""

import argparse
import json
import os
import queue
import random
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path
from urllib import error, request

import workload

SANDBOX = Path(__file__).resolve().with_name("sandbox.mjs")
ARMS = ("baseline", "invoke")

MAX_TURN_STEPS = 12
MAX_CHILD_STEPS = 8
MAX_DEPTH = 2              # the root is depth 0; a child at MAX_DEPTH may not invoke
MAX_INVOKES_PER_RUN = 16
STORE_CAP_BYTES = 256 * 1024
SCRIPT_DEADLINE_S = 900   # a whole run, waits on children included
PROGRAM_SLICE_S = 30      # running between waits: the vm timeout cannot reach code after an await
TOOL_OUTPUT_CHARS = 6000
CHILD_REPLY_CHARS = 4000
KEEP_FRACTION = 0.5        # compaction keeps a tail up to this share of the budget

SYSTEM = (
    "You are keeping a shipping logbook. Each user turn gives you one day of entries; reply "
    "briefly once you have dealt with it. Your context is limited: older turns are replaced "
    "by a summary. At the end you get one question about the whole logbook. Answer it with "
    "the answer tool. Use your tools however you see fit to make sure you can answer exactly."
)
CHILD_SYSTEM = (
    "You are a helper agent started by another agent. Do the task you are given, using your "
    "tools if they help, and finish with a plain text reply holding the result."
)
SUMMARY_MARK = "[Earlier turns were summarized]\n"
SUMMARIZE = (
    "Summarize the conversation below for your future self. Older turns will be removed and "
    "only this summary kept, so keep every fact you may need later, exactly."
)

BASELINE_SCRIPT = (
    "Run a short JavaScript program and get back its return value and what it printed. "
    "Top-level await and return work. Each run starts fresh: nothing a program defines is "
    "kept for the next run."
)
INVOKE_SCRIPT = (
    BASELINE_SCRIPT[: BASELINE_SCRIPT.index(" Each run")]
    + " Each run starts fresh, except for these globals:\n"
    "- `store`: a JSON object kept for this session. What a program leaves in it is there for "
    f"the next program. It is capped at {STORE_CAP_BYTES} bytes.\n"
    "- `history`: a read-only array of everything you have been shown in this session, oldest "
    "first, as {turn, role, content}, including turns that were since summarized away.\n"
    "- `invoke(prompt, inputs)`: runs a helper agent on `prompt`, with `inputs` passed to it as "
    "JSON, and resolves to its text reply. Calls can run together with Promise.all."
)


def tool(name, description, properties):
    return {"type": "function", "function": {
        "name": name, "description": description,
        "parameters": {"type": "object", "properties": properties,
                       "required": list(properties), "additionalProperties": False}}}


def tools_for(arm, depth):
    script = INVOKE_SCRIPT if arm == "invoke" else BASELINE_SCRIPT
    tools = [
        tool("run_script", script, {"code": {"type": "string"}}),
        tool("read_file", "Read a workspace file.", {"path": {"type": "string"}}),
        tool("append_file", "Append text to a workspace file, creating it if needed.",
             {"path": {"type": "string"}, "text": {"type": "string"}}),
    ]
    if depth == 0:
        tools.append(tool("delegate", "Run a helper agent on a task and get its text reply.",
                          {"prompt": {"type": "string"}}))
        tools.append(tool("answer", "Give your final answer to the question.", {"value": {"type": "string"}}))
    return tools


def estimate_tokens(value):
    return max(1, len(json.dumps(value, separators=(",", ":"))) // 4)


class Ledger:
    """What one task cost, across the agent, its children and its compactions."""

    def __init__(self):
        self.prompt = self.completion = self.calls = 0
        self.estimated = False
        self.compactions = self.scripts = self.invokes = self.delegates = 0
        self.refused = {}

    def add(self, meta, messages, reply):
        usage = (meta or {}).get("usage") or {}
        if "prompt_tokens" in usage and "completion_tokens" in usage:
            self.prompt += usage["prompt_tokens"]
            self.completion += usage["completion_tokens"]
        else:
            self.estimated = True
            self.prompt += estimate_tokens(messages)
            self.completion += estimate_tokens(reply)
        self.calls += 1

    def refuse(self, reason):
        self.refused[reason] = self.refused.get(reason, 0) + 1

    def row(self):
        return {"tokens": {"prompt": self.prompt, "completion": self.completion,
                           "total": self.prompt + self.completion, "estimated": self.estimated},
                "model_calls": self.calls, "compactions": self.compactions, "scripts": self.scripts,
                "invokes": self.invokes, "delegates": self.delegates, "refused": self.refused}


class Watchdog:
    """Kills a process that keeps running for `seconds` after being armed.

    Arming an armed watchdog leaves its timer running: an answer that reaches
    a program still running does not give it a fresh slice.
    """

    def __init__(self, proc, seconds):
        self.proc, self.seconds = proc, seconds
        self.timer = None
        self.fired = False
        self.lock = threading.Lock()

    def _fire(self):
        self.fired = True
        self.proc.kill()

    def arm(self):
        with self.lock:
            if self.timer is not None:
                return
            self.timer = threading.Timer(self.seconds, self._fire)
            self.timer.daemon = True
            self.timer.start()

    def disarm(self):
        with self.lock:
            self._cancel()

    def _cancel(self):
        if self.timer is not None:
            self.timer.cancel()
            self.timer = None


class Agent:
    def __init__(self, arm, model_call, ledger, budget, files, depth=0, system=SYSTEM):
        self.arm, self.model_call, self.ledger = arm, model_call, ledger
        self.budget, self.files, self.depth = budget, files, depth
        self.messages = [{"role": "system", "content": system}]
        self.history = []          # what the model was shown, never compacted
        self.store = {} if arm == "invoke" else None
        self.turn = 0
        self.answer = None
        self.turn_context = []
        self.tools = tools_for(arm, depth)

    def show(self, message):
        self.messages.append(message)
        content = message.get("content")
        if message.get("tool_calls"):
            calls = [{"name": c["function"]["name"], "arguments": c["function"]["arguments"]}
                     for c in message["tool_calls"]]
            content = json.dumps({"text": content, "tool_calls": calls})
        self.history.append({"turn": self.turn, "role": message["role"], "content": content or ""})

    def call_model(self, messages, tools):
        reply = self.model_call(messages, tools)
        meta = reply.pop("_meta", None) if isinstance(reply, dict) else None
        self.ledger.add(meta, messages, reply)
        return reply

    def compact(self):
        """Summarize the oldest turns once the context is over budget, as both arms do."""
        if estimate_tokens(self.messages) <= self.budget:
            return
        starts = [i for i, m in enumerate(self.messages) if m["role"] == "user" and i > 1]
        keep = next((i for i in starts if estimate_tokens(self.messages[i:]) <= self.budget * KEEP_FRACTION),
                    starts[-1] if starts else None)
        # Nothing to drop but an earlier summary: the current turn alone is
        # over budget, and summarizing the summary again would only cost tokens.
        if keep is None or keep <= 1 or (keep == 2 and self.is_summary(self.messages[1])):
            return
        old = self.messages[1:keep]
        text = self.call_model([{"role": "system", "content": SUMMARIZE},
                                {"role": "user", "content": json.dumps(old)}], None)
        summary = {"role": "user", "content": SUMMARY_MARK + (text.get("content") or "")}
        self.messages = [self.messages[0], summary] + self.messages[keep:]
        self.history.append({"turn": self.turn, "role": "summary", "content": summary["content"]})
        self.ledger.compactions += 1

    @staticmethod
    def is_summary(message):
        return message["role"] == "user" and message["content"].startswith(SUMMARY_MARK)

    def run_turn(self, text, max_steps=MAX_TURN_STEPS):
        """Gives the agent `text` and runs until it replies in text or answers. Returns the reply."""
        self.turn += 1
        self.show({"role": "user", "content": text})
        for step in range(max_steps):
            self.compact()
            if step == 0:
                # What the model had in context when it first saw this turn.
                self.turn_context = [m.get("content") or "" for m in self.messages]
            reply = self.call_model(self.messages, self.tools)
            calls = reply.get("tool_calls") or []
            self.show({"role": "assistant", "content": reply.get("content"), **({"tool_calls": calls} if calls else {})})
            if not calls:
                return reply.get("content") or ""
            for call in calls:
                result = self.dispatch(call)
                self.show({"role": "tool", "tool_call_id": call["id"], "content": result[:TOOL_OUTPUT_CHARS]})
                if self.answer is not None:
                    return self.answer
        self.ledger.refuse("step_limit")
        return ""

    def dispatch(self, call):
        name = call["function"]["name"]
        try:
            args = json.loads(call["function"].get("arguments") or "{}")
        except json.JSONDecodeError as error:
            self.ledger.refuse("malformed_arguments")
            return json.dumps({"error": f"arguments are not JSON: {error}"})
        if not isinstance(args, dict):
            self.ledger.refuse("malformed_arguments")
            return json.dumps({"error": "arguments must be a JSON object"})
        if name not in {t["function"]["name"] for t in self.tools}:
            self.ledger.refuse("unknown_tool")
            return json.dumps({"error": f"no tool named {name}"})
        if name == "run_script":
            return self.run_script(str(args.get("code", "")))
        if name == "read_file":
            path = str(args.get("path", ""))
            if path not in self.files:
                return json.dumps({"error": f"{path} does not exist"})
            return self.files[path]
        if name == "append_file":
            path = str(args.get("path", ""))
            self.files[path] = self.files.get(path, "") + str(args.get("text", ""))
            return json.dumps({"ok": True, "bytes": len(self.files[path])})
        if name == "delegate":
            self.ledger.delegates += 1
            return self.child(str(args.get("prompt", "")), None, "baseline_child")
        if name == "answer":
            if self.turn == 0 or not self.messages_have_question():
                return json.dumps({"error": "no question has been asked yet"})
            self.answer = str(args.get("value", ""))
            return json.dumps({"ok": True})
        raise AssertionError(name)

    def messages_have_question(self):
        return any(h["role"] == "user" and h["content"].startswith("Question:") for h in self.history)

    def child(self, prompt, inputs, kind):
        """Runs a helper agent to its text reply. A delegate child cannot invoke; an invoke child can, one level deeper."""
        arm = "invoke" if kind == "invoke_child" else "baseline"
        helper = Agent(arm, self.model_call, self.ledger, self.budget, self.files,
                       depth=self.depth + 1, system=CHILD_SYSTEM)
        text = prompt if inputs is None else f"{prompt}\n\nInputs (JSON):\n{json.dumps(inputs)}"
        return helper.run_turn(text, MAX_CHILD_STEPS)[:CHILD_REPLY_CHARS]

    def run_script(self, code):
        self.ledger.scripts += 1
        req = {"code": code, "sync_ms": 2000}
        if self.arm == "invoke":
            req.update(store=self.store, store_cap=STORE_CAP_BYTES, history=self.history,
                       invoke=True)
        proc = subprocess.Popen(["node", str(SANDBOX)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True, env={"PATH": os.environ.get("PATH", "")})
        killer = threading.Timer(SCRIPT_DEADLINE_S, proc.kill)
        killer.start()
        # The program holds control from the start and after each answer. It
        # hands control back only when its code stops running, which the
        # sandbox reports with an `idle` line. Asking for an invoke is not
        # enough: a program can ask and keep running while the child works.
        # A reader thread watches for `idle`, so the watchdog keeps timing the
        # program while this thread runs a child.
        slice_ = Watchdog(proc, PROGRAM_SLICE_S)
        answers = [0]
        lines = queue.Queue()

        def read():
            for line in proc.stdout:
                message = json.loads(line)
                if message["type"] == "idle":
                    with slice_.lock:
                        if message["after"] == answers[0]:
                            slice_._cancel()
                    continue
                lines.put(message)
            lines.put(None)

        reader = threading.Thread(target=read, daemon=True)
        invokes = 0
        try:
            proc.stdin.write(json.dumps(req) + "\n")
            proc.stdin.flush()
            slice_.arm()
            reader.start()
            while (message := lines.get()) is not None:
                if message["type"] == "invoke":
                    invokes += 1
                    reply = {"type": "answer", "id": message["id"]}
                    if self.depth >= MAX_DEPTH:
                        self.ledger.refuse("invoke_depth")
                        reply["error"] = f"invoke is not available at depth {self.depth}"
                    elif invokes > MAX_INVOKES_PER_RUN:
                        self.ledger.refuse("invoke_limit")
                        reply["error"] = f"a program may invoke at most {MAX_INVOKES_PER_RUN} times"
                    else:
                        self.ledger.invokes += 1
                        reply["value"] = self.child(message["prompt"], message.get("inputs"), "invoke_child")
                    if proc.poll() is not None:
                        continue  # the program ended or was stopped while the child ran
                    # Count and arm before the answer can arrive, so the
                    # `idle` it leads to is never taken for a stale one. If
                    # the program has not handed control back since its slice
                    # began, the slice keeps running: arming does not restart it.
                    with slice_.lock:
                        answers[0] += 1
                    slice_.arm()
                    try:
                        proc.stdin.write(json.dumps(reply) + "\n")
                        proc.stdin.flush()
                    except BrokenPipeError:
                        continue
                    continue
                slice_.disarm()
                if message.get("store_error"):
                    self.ledger.refuse("store_refused")
                elif "store" in message:
                    self.store = message["store"]
                outcome = {k: message.get(k) for k in ("result", "console", "error")}
                if message.get("store_error"):
                    outcome["store_error"] = message["store_error"]
                return json.dumps(outcome)
            slice_.disarm()
            if slice_.fired:
                self.ledger.refuse("program_slice")
                return json.dumps({"error": f"the program was stopped: it ran for {PROGRAM_SLICE_S}s "
                                            "without waiting on invoke"})
            return json.dumps({"error": "the program was stopped: " + (proc.stderr.read()[-500:] or "deadline")})
        finally:
            slice_.disarm()
            killer.cancel()
            proc.kill()
            proc.wait()
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                try:
                    stream.close()
                except OSError:  # a dead child's stdin can refuse the final flush
                    pass


def run_task(task, arm, model_call, budget):
    ledger = Ledger()
    agent = Agent(arm, model_call, ledger, budget, files={})
    started = time.monotonic()
    error = None
    beyond_window = None
    try:
        for day in task.days:
            agent.run_turn(day)
        agent.turn_context = None
        agent.run_turn(task.question)
    except Exception as exc:  # recorded per run; one failed run does not end the trial
        error = f"{type(exc).__name__}: {exc}"
    # Only a question whose source days had left the context tests recall. It
    # is known once the question was sent, even if the run failed after;
    # before that it stays None, and the scorer counts the run as a failure.
    if agent.turn_context is not None:
        beyond_window = not all(any(text in content for content in agent.turn_context)
                                for text in task.source_texts())
    answer = agent.answer
    return {"arm": arm, "task": task.seed, "kind": task.kind, "days": len(task.days), "budget": budget,
            "beyond_window": beyond_window,
            "expected": task.expected, "answer": answer,
            "correct": answer is not None and workload.normalize(answer) == workload.normalize(task.expected),
            "seconds": round(time.monotonic() - started, 1), "error": error, **ledger.row()}


def control_model(arm):
    """A scripted model that plays each arm the intended way, for plumbing checks.

    Every read stays small however long the logbook is. The baseline writes
    each day's rows to a file per city and day, and each day reads the
    previous day's running totals and writes that day's; a question reads one
    of those files. The invoke arm keeps a list per city in the store, and its
    question script returns only what the answer needs: the totals, or the
    rows of one day.
    """
    last_day = [0]  # the one thing the baseline must remember: where its totals are

    def reply_text(text):
        return {"role": "assistant", "content": text}

    def call(name, args):
        call.n += 1
        return {"role": "assistant", "content": None, "tool_calls": [{
            "id": f"call_{call.n}", "type": "function",
            "function": {"name": name, "arguments": json.dumps(args)}}]}
    call.n = 0

    def totals_file(day):
        return f"totals-{day}.txt"

    def file_for(question):
        crate = workload.CRATE_Q.search(question)
        if crate:
            return f"{crate.group(1)}-{crate.group(2)}.txt"
        return totals_file(last_day[0])

    def model(messages, tools):
        if tools is None:
            return reply_text("The logbook entries so far were recorded.")
        if messages[0]["content"] == CHILD_SYSTEM:
            return reply_text("child-ok")
        start = max(i for i, m in enumerate(messages)
                    if m["role"] == "user" and not m["content"].startswith(SUMMARY_MARK))
        asked = messages[start]["content"]
        results = [m["content"] for m in messages[start + 1:] if m["role"] == "tool"]
        if asked.startswith("Logbook"):
            lines = [(city, day, workload.day_text(day, [(crate, city, kg)]))
                     for day, crate, city, kg in workload.parse(asked)]
            if arm == "invoke":
                if results:
                    return reply_text("noted")
                return call("run_script", {"code": (
                    "store.byCity = store.byCity || {};\n"
                    f"for (const [city, , line] of {json.dumps(lines)}) "
                    "(store.byCity[city] = store.byCity[city] || []).push(line);\n"
                    "return true;")})
            day = lines[0][1]
            if not results:
                return call("read_file", {"path": totals_file(day - 1)})
            if len(results) <= len(lines):
                city, _, line = lines[len(results) - 1]
                return call("append_file", {"path": f"{city}-{day}.txt", "text": line + "\n"})
            if len(results) == len(lines) + 1:
                try:
                    running = json.loads(results[0])
                except json.JSONDecodeError:
                    running = {}
                running = {} if "error" in running else running
                for _, _, city, kg in workload.parse(asked):
                    running[city] = running.get(city, 0) + kg
                last_day[0] = day
                return call("append_file", {"path": totals_file(day), "text": json.dumps(running)})
            return reply_text("noted")
        if arm == "invoke":
            if not results:
                crate = workload.CRATE_Q.search(asked)
                wanted = json.dumps([crate.group(1), int(crate.group(2))] if crate else None)
                return call("run_script", {"code": (
                    "const child = await invoke('Reply child-ok.', {n: 1});\n"
                    "const by = store.byCity || {};\n"
                    "const totals = Object.fromEntries(Object.entries(by).map(([c, ls]) =>\n"
                    "  [c, ls.reduce((sum, l) => sum + Number(/, (\\d+) kg/.exec(l)[1]), 0)]));\n"
                    f"const wanted = {wanted};\n"
                    "const lines = wanted ? (by[wanted[0]] || []).filter(l => l.startsWith(`Logbook, day ${wanted[1]}:`)) : [];\n"
                    "return {child, seen: history.filter(h => h.role === 'user').length, totals, lines};")})
            result = json.loads(results[0])["result"]
            assert result["child"] == "child-ok" and result["seen"] > 0, result
            total = workload.TOTAL_Q.search(asked)
            if total:
                value = str(result["totals"].get(total.group(1), 0))
            elif workload.CRATE_Q.search(asked):
                value = workload.answer_for(asked, workload.parse(" ".join(result["lines"])))
            else:
                best = max(result["totals"].values())
                winners = [c for c, kg in result["totals"].items() if kg == best]
                value = winners[0] if len(winners) == 1 else None
            return call("answer", {"value": value or "unknown"})
        if not results:
            return call("read_file", {"path": file_for(asked)})
        if workload.CRATE_Q.search(asked):
            value = workload.answer_for(asked, workload.parse(results[0]))
        else:
            try:
                running = json.loads(results[0])
            except json.JSONDecodeError:
                running = {}
            total = workload.TOTAL_Q.search(asked)
            if total:
                value = str(running.get(total.group(1), 0))
            elif running:
                best = max(running.values())
                winners = [c for c, kg in running.items() if kg == best]
                value = winners[0] if len(winners) == 1 else None
            else:
                value = None
        return call("answer", {"value": value or "unknown"})

    def with_usage(messages, tools):
        reply = model(messages, tools)
        reply["_meta"] = {"usage": {"prompt_tokens": estimate_tokens(messages),
                                    "completion_tokens": estimate_tokens(reply)}}
        return reply

    return with_usage


class NoRedirect(request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def live_model(endpoint, key, model, temperature):
    def model_call(messages, tools):
        headers = {"Content-Type": "application/json"}
        if key:
            headers["Authorization"] = "Bearer " + key
        body = {"model": model, "messages": messages, "max_tokens": 2000}
        if temperature is not None:
            body["temperature"] = temperature
        if tools is not None:
            body.update(tools=tools, tool_choice="auto")
        req = request.Request(endpoint, data=json.dumps(body).encode(), headers=headers)
        # Hosted providers stall and drop requests; a run lost to that would count as a failure.
        for attempt, pause in enumerate((5, 15, 45, None), 1):
            try:
                with request.build_opener(NoRedirect).open(req, timeout=180) as reply:
                    data = json.load(reply)
                break
            except error.HTTPError as failure:
                # A refused request says why in its body; a 4xx other than a rate limit is not retried.
                if (failure.code < 500 and failure.code != 429) or pause is None:
                    detail = failure.read(300).decode(errors="replace")
                    raise RuntimeError(f"HTTP {failure.code}: {detail}") from None
            except OSError:
                if pause is None:
                    raise
            print(f"model call failed (attempt {attempt}), retrying in {pause}s", file=sys.stderr)
            time.sleep(pause)
        message = data["choices"][0]["message"]
        message["_meta"] = {"usage": data.get("usage")}
        return {k: v for k, v in message.items() if k in ("role", "content", "tool_calls", "_meta")}

    return model_call


def temperature_arg(text):
    return None if text == "none" else float(text)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--control", action="store_true", help="scripted model: a plumbing check, no provider")
    parser.add_argument("--endpoint", help="OpenAI-compatible HTTPS chat completions URL")
    parser.add_argument("--model")
    parser.add_argument("--key-file", type=Path, help="read the bearer token from this private file "
                        "(default: the INVOKE_TRIAL_API_KEY variable)")
    parser.add_argument("--output", type=Path, required=True, help="new JSON-lines results file")
    parser.add_argument("--tasks", type=int, default=6)
    parser.add_argument("--days", type=int, default=60)
    parser.add_argument("--budget", type=int, default=2000, help="context budget, in estimated tokens")
    parser.add_argument("--seed", type=int, default=105)
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=list(ARMS))
    parser.add_argument("--temperature", type=temperature_arg, default=0.0,
                        help="sampling temperature, or 'none' to leave it to the provider "
                             "(reasoning models often accept only their default)")
    args = parser.parse_args()
    if not args.control and not (args.endpoint and args.endpoint.startswith("https://") and args.model):
        parser.error("live runs need --endpoint https://... and --model")
    if shutil.which("node") is None:
        parser.error("node must be on PATH: programs run in sandbox.mjs")
    key = None
    if not args.control:
        key = args.key_file.read_text().strip() if args.key_file else os.environ.get("INVOKE_TRIAL_API_KEY")
    rng = random.Random(args.seed)
    with args.output.open("x", buffering=1) as out:
        for index in range(args.tasks):
            task = workload.make_task(args.seed * 1000 + index, args.days)
            arms = list(args.arms)
            rng.shuffle(arms)
            for arm in arms:
                model_call = (control_model(arm) if args.control
                              else live_model(args.endpoint, key, args.model, args.temperature))
                row = run_task(task, arm, model_call, args.budget)
                row.update(mode="control" if args.control else "live", model=args.model, seed=args.seed,
                           temperature=None if args.control else args.temperature)
                out.write(json.dumps(row) + "\n")
                print(f"task {task.seed} {arm}: correct={row['correct']} tokens={row['tokens']['total']} "
                      f"calls={row['model_calls']} error={row['error']}", file=sys.stderr)


if __name__ == "__main__":
    main()
