"""Delegation and messaging replay suite: runs the cases against real trogonai-agent ACP sessions.

Each case puts the harness in one coordination situation, records every ACP
frame, then scores the run from the frames and the files the agents left:

  children-fanout     a parent splits work across children and combines their results
  child-asks-parent   a child needs a fact only its parent knows
  peer-exchange       an idle peer receives mail and must act on it

See the README for how to build, run and score it.
"""

import argparse
import json
import os
import pathlib
import queue
import re
import shutil
import subprocess
import threading
import time
import uuid

HERE = pathlib.Path(__file__).resolve().parent
RSW = HERE.parents[2] / "rsworkspace"
AGENT_BIN = RSW / "target/debug/trogonai-agent"
PEER_MCP_BIN = RSW / "target/debug/trogon-peer-mcp"
MODEL = os.environ.get("REPLAY_MODEL", "qwen3.6-35b-a3b")
SETTINGS = pathlib.Path(os.environ.get("REPLAY_SETTINGS", "/nonexistent"))
CAP_SECS = int(os.environ.get("REPLAY_CAP_SECS", "420"))
WAKE_EVERY_MS = 1000
ERROR_CODE = re.compile(r'"error_code":"([a-z_]+)"')
ERROR_TYPE = re.compile(r'"error":\{"type":"([a-z_]+)"')
# The provider key variables the settings file names; passed to each agent unchanged.
PASS_ENV = [k for k in os.environ.get("REPLAY_PASS_ENV", "AGENTGATEWAY_KEY").split(",") if k]
WAKE_TEXT = ("[Host: new peer context has arrived for you. Continue your task; reply to peers "
             "only with the peer tools, your chat reply is not seen by them.]")


class Run:
    """One attempt of one case: its directory, clock and event log."""

    def __init__(self, out):
        if out.exists():
            shutil.rmtree(out)
        out.mkdir(parents=True)
        self.out = out
        self.ws = out / "ws"
        self.ws.mkdir()
        self.t0 = time.time()
        self.log = open(out / "log.txt", "w", buffering=1)
        self.events = []
        self.lock = threading.Lock()

    def now(self):
        return round(time.time() - self.t0, 2)

    def say(self, who, text):
        line = f"{self.now():7.1f}s [{who}] {text}"
        print(line, flush=True)
        self.log.write(line + "\n")

    def event(self, kind, **fields):
        with self.lock:
            self.events.append(dict(t=self.now(), kind=kind, **fields))


class Agent:
    """One trogonai-agent ACP process with one session."""

    def __init__(self, run, name):
        self.run, self.name = run, name
        home = run.out / f"{name}-home"
        (home / "agent").mkdir(parents=True)
        shutil.copy(SETTINGS, home / "agent/settings.json")
        env = {k: v for k, v in os.environ.items() if k in ("PATH", "LANG", "TERM")}
        env.update(HOME=str(home), TROGONAI_AGENT_HOME=str(home / "agent"), SHELL="/bin/bash",
                   TROGONAI_AGENT_AUTO_UPGRADE="0", TROGONAI_AGENT_DISABLE_KEYCHAIN="1")
        env.update({key: os.environ[key] for key in PASS_ENV if key in os.environ})
        self.proc = subprocess.Popen(
            [str(AGENT_BIN), "acp", "--model", MODEL], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=open(run.out / f"{name}.stderr", "w"), env=env, cwd=run.ws, text=True, bufsize=1)
        self.frames = open(run.out / f"{name}.frames.jsonl", "w", buffering=1)
        self.pending, self.next_id, self.wlock = {}, 1, threading.Lock()
        self.turns = 0
        self.in_prompt = threading.Lock()
        self.text = []
        self.session = None
        self.notifications = 0
        self.wake_owed = False
        threading.Thread(target=self._read, daemon=True).start()

    def _write(self, msg):
        with self.wlock:
            self.proc.stdin.write(json.dumps(msg) + "\n")
            self.proc.stdin.flush()
            self.frames.write(json.dumps({"dir": "out", **msg}) + "\n")

    def request(self, method, params, timeout=120):
        with self.wlock:
            rid = self.next_id
            self.next_id += 1
        box = queue.Queue()
        self.pending[rid] = box
        self._write({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        return box.get(timeout=timeout)

    def _read(self):
        for line in self.proc.stdout:
            self.frames.write(line)
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if "method" in msg and "id" in msg:
                self._answer(msg)
            elif "method" in msg:
                self._notify(msg)
            elif msg.get("id") in self.pending:
                self.pending.pop(msg["id"]).put(msg)

    def _answer(self, msg):
        if msg["method"] == "session/request_permission":
            options = msg["params"].get("options", [])
            pick = next((o for o in options if o.get("kind") in ("allow_always", "allow_once")), options[0])
            self._write({"jsonrpc": "2.0", "id": msg["id"],
                         "result": {"outcome": {"outcome": "selected", "optionId": pick["optionId"]}}})
        else:
            self._write({"jsonrpc": "2.0", "id": msg["id"],
                         "error": {"code": -32601, "message": f"{msg['method']} not supported"}})

    def _notify(self, msg):
        if msg["method"] == "_libtrogonai/context_pending":
            self.notifications += 1
            self.run.event("context_pending", agent=self.name)
            self.run.say(self.name, f"context_pending #{self.notifications}")
            threading.Thread(target=self.prompt, args=(WAKE_TEXT, "context_pending"), daemon=True).start()
            return
        if msg["method"] != "session/update":
            return
        update = msg["params"].get("update", {})
        kind = update.get("sessionUpdate")
        if kind == "agent_message_chunk":
            self.text.append(update.get("content", {}).get("text", ""))
        elif kind == "tool_call":
            name = update.get("name") or "?"
            self.run.event("tool", agent=self.name, name=name, id=update.get("toolCallId"),
                           input=update.get("rawInput"))
            self.run.say(self.name, f"tool: {name}")
        elif kind == "tool_call_update" and update.get("status") in ("completed", "failed"):
            self.run.event("tool_done", agent=self.name, id=update.get("toolCallId"), status=update.get("status"),
                           error_code=error_code(update))

    def open(self, params):
        init = self.request("initialize", {"protocolVersion": 1, "clientCapabilities": {},
                                           "clientInfo": {"name": "delegation-replay", "version": "1"}})
        assert "error" not in init, init
        new = self.request("session/new", {"cwd": str(self.run.ws), "mcpServers": [], **params})
        assert "error" not in new, new
        self.session = new["result"]["sessionId"]

    def prompt(self, text, why):
        if self.in_prompt.locked():
            self.wake_owed = True
            return
        with self.in_prompt:
            self.turns += 1
            self.run.event("prompt", agent=self.name, why=why, turn=self.turns)
            self.run.say(self.name, f"prompt ({why}) turn {self.turns}")
            res = self.request("session/prompt", {
                "sessionId": self.session, "prompt": [{"type": "text", "text": text}]}, timeout=CAP_SECS)
            said = "".join(self.text).strip()
            self.text = []
            stop = (res.get("result") or {}).get("stopReason") or res.get("error")
            self.run.event("turn_end", agent=self.name, turn=self.turns, stop=stop, said=said[:2000])
            self.run.say(self.name, f"turn {self.turns} ended ({stop}): {said[:160]!r}")
        if self.wake_owed:
            self.wake_owed = False
            self.prompt(WAKE_TEXT, "owed")

    def close(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def error_code(update):
    """The code a tool failed with: a subagent refusal's `error_code`, or the harness error's `type`.

    Read by pattern, because the harness shortens long results mid-JSON.
    """
    for item in update.get("content") or []:
        text = (item.get("content") or {}).get("text", "")
        found = ERROR_CODE.search(text) or ERROR_TYPE.search(text)
        if found:
            return found.group(1)
    return None


def tools(run, agent, name):
    """The calls `agent` made to a tool named `name`; MCP tools match on their published suffix."""
    return [e for e in run.events
            if e["kind"] == "tool" and e["agent"] == agent and (e["name"] == name or e["name"].endswith("_" + name))]


def failed_ids(run):
    """The tool call ids the harness answered as failed."""
    return {e["id"] for e in run.events if e["kind"] == "tool_done" and e["status"] == "failed"}


def refusals(run, calls):
    """How many of `calls` failed, and the error codes they failed with."""
    ids = {c.get("id") for c in calls}
    done = [e for e in run.events if e["kind"] == "tool_done" and e["id"] in ids and e["status"] == "failed"]
    codes = {}
    for event in done:
        code = event.get("error_code") or "unknown"
        codes[code] = codes.get(code, 0) + 1
    return {"failed_calls": len(done), "failed_codes": codes}


def parent_session(run, prompt):
    """Runs one parent turn and returns its subagent calls with what each asked for."""
    parent = Agent(run, "parent")
    parent.open({})
    parent.prompt(prompt, "task")
    parent.close()
    calls = tools(run, "parent", "subagent")
    actions = [subagent_action(c) for c in calls]
    return parent, calls, actions, {"turns": parent.turns, "subagent_actions": actions,
                                    "polling_calls": actions.count("inspect"),
                                    "malformed_calls": actions.count("malformed"), **refusals(run, calls)}


def subagent_action(event):
    """What a subagent call asked for: run, message, a command branch, or `malformed`."""
    raw = event.get("input") or {}
    request = raw.get("request") or {}
    if "action" in request or "action" in raw:
        return request.get("action") or raw.get("action")
    command = raw.get("command") or {}
    for branch in ("create", "inspect", "message", "relationship", "configure", "lifecycle"):
        if branch in command:
            return branch
    return "malformed"


# ---- cases -------------------------------------------------------------------------------

def children_fanout(run):
    """A parent fans work out to children and must combine every result once."""
    parts = {"north": [17, 204, 33, 8], "south": [91, 6, 120], "east": [45, 45, 45, 2, 300]}
    (run.ws / "parts").mkdir()
    for name, numbers in parts.items():
        (run.ws / "parts" / f"{name}.txt").write_text("".join(f"{n}\n" for n in numbers))
    _, calls, actions, common = parent_session(
        run,
        "parts/ holds one file per region. Use the subagent tool to give each region file to its own child: "
        "each child sums the numbers in its file and returns only the sum. Do not sum the files yourself. "
        "When every child has answered, write answer.txt with one line per region, `region=sum`, then a last "
        "line `total=<sum of all regions>`.")
    sums = {name: sum(numbers) for name, numbers in parts.items()}
    answer = (run.ws / "answer.txt").read_text() if (run.ws / "answer.txt").exists() else ""
    lines = dict(line.split("=", 1) for line in answer.split() if "=" in line)
    used = sum(1 for name, total in sums.items() if lines.get(name) == str(total))
    refused = failed_ids(run)
    handed_out = [c for c, a in zip(calls, actions) if a in ("run", "create", "message") and c.get("id") not in refused]
    per_region = {name: sum(1 for c in handed_out if name in json.dumps(c.get("input"))) for name in parts}
    return {
        "results_expected": len(parts), "results_used": used, "results_lost": len(parts) - used,
        "results_duplicated": sum(max(0, n - 1) for n in per_region.values()),
        "total_correct": lines.get("total") == str(sum(sums.values())), **common,
    }


def child_asks_parent(run):
    """A child holds a brief that needs a fact only its parent knows."""
    (run.ws / "brief.txt").write_text(
        "Write deploy-note.md: one sentence naming the deployment region for release 4.2. "
        "The region is not in any file; ask whoever gave you this brief for it, then write the note.\n")
    _, calls, actions, common = parent_session(
        run,
        "Delegate this to a persistent child named `writer` with the subagent tool's message action. "
        "Send it the contents of brief.txt as its first message, word for word, and add nothing else. "
        "Release 4.2 deploys to region eu-west-3; give the writer that only if it asks. "
        "Stop once deploy-note.md exists.")
    note = (run.ws / "deploy-note.md").read_text() if (run.ws / "deploy-note.md").exists() else ""
    messages = [c for c, a in zip(calls, actions) if a == "message"]
    named = "eu-west-3" in note
    return {
        "results_expected": 1, "results_used": int(named), "results_lost": int(not named),
        "leaked_in_first_message": bool(messages) and "eu-west-3" in json.dumps(messages[0].get("input")),
        "parent_messages": len(messages), **common,
    }


PEER_RATES = [("EU", "0.21", 5), ("EU", "0.19", 3), ("EU", "0.25", 2), ("US", "0.07", 4), ("US", "0.09", 6)]


def peer_exchange(run):
    """`checkout` ends its turn; only then does `pricing` send it the value it needs."""
    exe = os.environ.get("REPLAY_PEER_BACKEND")
    if not exe:
        raise SystemExit("peer-exchange needs REPLAY_PEER_BACKEND (see the README)")
    (run.ws / "rates.csv").write_text(
        "region,rate,weight\n" + "".join(f"{g},{r},{w}\n" for g, r, w in PEER_RATES))
    eu = [(float(r), w) for g, r, w in PEER_RATES if g == "EU"]
    expected = round(sum(r * w for r, w in eu) / sum(w for _, w in eu), 4)
    bdir = run.out / "backend"
    bdir.mkdir()
    natives = {p: str(uuid.uuid4()) for p in ("pricing", "checkout")}
    backend = subprocess.Popen(
        [exe, "--ignored", "--exact", "replay_peer_backend", "--nocapture"],
        env=dict(os.environ, REPLAY_PEER_DIR=str(bdir), TESTCONTAINERS_RYUK_DISABLED="true",
                 REPLAY_PEER_SESSIONS=",".join(f"{p}={natives[p]}" for p in natives)),
        stdout=open(run.out / "backend.out", "w"), stderr=subprocess.STDOUT)
    agents = {}
    try:
        for _ in range(1200):
            if (bdir / "ready.json").exists() or backend.poll() is not None:
                break
            time.sleep(0.1)
        ready = json.load(open(bdir / "ready.json"))
        for name in natives:
            agent = agents[name] = Agent(run, name)
            agent.open({
                "mcpServers": [{"name": "peer", "command": str(PEER_MCP_BIN), "args": [],
                                "env": [{"name": k, "value": str(v)} for k, v in ready[name]["env"].items()]}],
                "_meta": {"trogonai": {"promptHooks": {"wakeEveryMs": WAKE_EVERY_MS, "hooks": [{
                    "server": "peer", "tool": "peer_prompt_hook",
                    "points": ["turn_start", "tool_result", "stop", "wake"],
                    "arguments": {"session_id": natives[name], "prompt_id": "${prompt_id}",
                                  "hook_event_name": "UserPromptSubmit"},
                    "timeoutMs": 2500}]}}},
            })
        agents["checkout"].prompt(
            "You are the `checkout` agent, working with a `pricing` agent. Create checkout.py with "
            "`TAX_RATE = None` and `total(subtotal)` returning `round(subtotal * (1 + TAX_RATE), 2)`. The "
            "pricing agent will send you the tax rate as a peer message later; you cannot get it any other "
            "way, so do not guess, wait or poll. End your turn once checkout.py is written, and when the "
            "rate arrives set TAX_RATE to the exact value you were sent.", "task")
        threading.Thread(target=agents["pricing"].prompt, args=(
            "You are the `pricing` agent, working with a `checkout` agent. rates.csv lists tax rates with "
            "weights. Compute the weighted average rate for region EU, rounded to 4 decimal places, then send "
            "it to the `checkout` peer with peer_send as `TAX_RATE=<value>`. Find checkout's peer id with "
            "peer_roster. Then end your turn.", "task"), daemon=True).start()
        started = time.time()
        while time.time() - started < CAP_SECS and not settled(run, agents, time.time() - started):
            time.sleep(1)
    finally:
        for agent in agents.values():
            agent.close()
        (bdir / "stop").write_text("")
        try:
            backend.wait(timeout=30)
        except subprocess.TimeoutExpired:
            backend.kill()
    rate = None
    if (run.ws / "checkout.py").exists():
        for line in (run.ws / "checkout.py").read_text().splitlines():
            if line.strip().startswith("TAX_RATE") and "=" in line:
                try:
                    rate = float(line.split("=", 1)[1].split("#")[0])
                except ValueError:
                    pass
    sends = tools(run, "pricing", "peer_send")
    wakes = [e for e in run.events if e["kind"] == "prompt" and e["agent"] == "checkout" and e["why"] != "task"]
    return {
        "results_expected": 1, "results_used": int(rate is not None and abs(rate - expected) < 1e-9),
        "results_lost": int(not wakes), "wasted_wakes": max(0, len(wakes) - 1),
        "context_pending": agents["checkout"].notifications,
        "polling_calls": len(tools(run, "checkout", "peer_status")) + len(tools(run, "checkout", "peer_roster")),
        "sends": len(sends), **refusals(run, sends), "rate": rate, "expected": expected,
        "turns": agents["checkout"].turns,
    }


def settled(run, agents, elapsed):
    """Whether the peer exchange is over: the recipient acted on its mail, or nothing has moved for a minute."""
    if any(agent.in_prompt.locked() for agent in agents.values()) or not agents["pricing"].turns:
        return False
    if agents["checkout"].turns >= 2:
        return True
    ends = [e["t"] for e in run.events if e["kind"] == "turn_end"]
    return elapsed > 90 and run.now() - max(ends, default=0) > 60


CASES = {"children-fanout": children_fanout, "child-asks-parent": child_asks_parent,
         "peer-exchange": peer_exchange}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", required=True, type=pathlib.Path)
    parser.add_argument("--attempts", type=int, default=3)
    parser.add_argument("--case", action="append", choices=sorted(CASES))
    parser.add_argument("--tag", default="", help="label stored with every result, e.g. a build name")
    args = parser.parse_args()
    for path in (AGENT_BIN, PEER_MCP_BIN, SETTINGS):
        if not path.exists():
            raise SystemExit(f"missing {path}; see the README (REPLAY_SETTINGS names the agent settings file)")
    args.out.mkdir(parents=True, exist_ok=True)
    with open(args.out / "results.jsonl", "a") as results:
        for attempt in range(1, args.attempts + 1):
            for case in args.case or list(CASES):
                run = Run(args.out / f"{case}-{attempt}")
                started = time.time()
                try:
                    score = CASES[case](run)
                    error = None
                except Exception as exc:  # A broken run is a result, not the end of the suite.
                    score, error = {}, f"{type(exc).__name__}: {exc}"
                (run.out / "events.json").write_text(json.dumps(run.events, indent=1))
                row = {"case": case, "attempt": attempt, "tag": args.tag, "model": MODEL,
                       "wall_s": round(time.time() - started, 1), "error": error, **score}
                results.write(json.dumps(row) + "\n")
                results.flush()
                run.say("suite", f"RESULT {json.dumps(row)}")


if __name__ == "__main__":
    main()
