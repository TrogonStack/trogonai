#!/usr/bin/env python3
"""Round 3: round2.py plus a tool with an external effect.

Every task ends by calling send_report(amount) on an outside ledger. --effects
picks how the harness handles that call: immediate (runs at once), idempotent
(one key per run; a repeat is dropped) or outbox (staged, released when the
answer passes the commit check, dropped when it goes back).

Inherited from round2.py:
  * calc tool removes arithmetic noise
  * memory_search takes exactly one topic, so a chain-N task needs N searches
  * changes land late: once every topic of the attempt has been read
  * hybrid strategy: note on the first conflict, rerun on a later one
  * phantom scenario: a new <topic>_discount_pct entry appears in a topic the
    agent already searched; key-level read sets cannot see it, topic-level can
Strategies: none, strict, note, hybrid (key-level read sets), and
note_topic / strict_topic (topic-level read sets).
"""
import argparse, ast, json, operator, os, random, re, sys, threading, time, urllib.request, urllib.error
from concurrent.futures import ThreadPoolExecutor
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from round1 import make_task, KINDS, bump

BASE = os.environ["BENCH_BASE_URL"]  # an OpenAI-compatible /v1 base URL
KEY = os.environ["BENCH_API_KEY"]
MAX_WINDOWS = 4
MAX_STEPS = 30

def discount(topic):
    return f"{topic}_discount_pct"

def make_chain(n, rng):
    parts = [make_task(k, rng) for k in rng.sample(KINDS, n)]
    facts = {}
    for t in parts:
        facts.update(t["facts"])
    rule = ("Discount rule: if a topic contains an entry named <topic>_discount_pct, multiply that topic's "
            "figure by (100 - pct) / 100 and round down to an integer before summing.")
    if n == 1:
        q = f"Topic: {parts[0]['topic']}. {parts[0]['question']}\n{rule}"
    else:
        q = f"Compute {n} figures and answer with their sum.\n" + "\n".join(
            f"{i+1}. (topic: {t['topic']}) {t['question']}" for i, t in enumerate(parts)) + "\n" + rule
    def answer(m):
        tot = 0
        for t in parts:
            v = t["answer"](m)
            d = m.get(discount(t["topic"]))
            if d is not None:
                v = v * (100 - d) // 100
            tot += v
        return tot
    return dict(kind=f"chain{n}", topics=[t["topic"] for t in parts], facts=facts, question=q, answer=answer,
                relevant=[k for t in parts for k in t["relevant"]], irrelevant=[k for t in parts for k in t["irrelevant"]])

class Memory:
    def __init__(self, facts, topics):
        self.topics = topics
        self.e = {k: {"value": v, "version": 1} for k, v in facts.items()}
        self.tv = {t: 1 for t in topics}
    def topic_of(self, k):
        return next(t for t in self.topics if k.startswith(t + "_"))
    def values(self):
        return {k: x["value"] for k, x in self.e.items()}
    def write(self, k, v):
        self.e[k] = {"value": v, "version": self.e.get(k, {"version": 0})["version"] + 1}
        self.tv[self.topic_of(k)] += 1

TOOLS = [
    {"type": "function", "function": {"name": "memory_search", "description": "Return every shared-memory entry for ONE topic, with versions.",
        "parameters": {"type": "object", "properties": {"topic": {"type": "string"}}, "required": ["topic"]}}},
    {"type": "function", "function": {"name": "memory_get", "description": "Return one shared-memory entry by key, with its version.",
        "parameters": {"type": "object", "properties": {"key": {"type": "string"}}, "required": ["key"]}}},
    {"type": "function", "function": {"name": "calc", "description": "Evaluate an arithmetic expression with + - * / // % ( ). Returns the exact result.",
        "parameters": {"type": "object", "properties": {"expression": {"type": "string"}}, "required": ["expression"]}}},
]
SYSTEM = ("You are an agent working against a shared team memory that other agents also update. "
          "Look up facts with the tools, one topic per search; never guess values. Use calc for all arithmetic. "
          "When done, reply with one line: FINAL: <integer>.")

OPS = {ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul, ast.Div: operator.truediv,
       ast.FloorDiv: operator.floordiv, ast.Mod: operator.mod, ast.USub: operator.neg, ast.UAdd: operator.pos}
def calc(expr):
    def ev(n):
        if isinstance(n, ast.Expression): return ev(n.body)
        if isinstance(n, ast.Constant) and isinstance(n.value, (int, float)): return n.value
        if isinstance(n, ast.BinOp) and type(n.op) in OPS: return OPS[type(n.op)](ev(n.left), ev(n.right))
        if isinstance(n, ast.UnaryOp) and type(n.op) in OPS: return OPS[type(n.op)](ev(n.operand))
        raise ValueError("unsupported expression")
    try:
        r = ev(ast.parse(expr.replace(",", "").replace("×", "*").replace("x", "*"), mode="eval"))
        return {"result": r}
    except Exception as e:
        return {"error": str(e)}

SEND = {"type": "function", "function": {"name": "send_report", "description": "Send the final figure to the finance ledger (an external system).",
    "parameters": {"type": "object", "properties": {"amount": {"type": "integer"}}, "required": ["amount"]}}}

def chat(messages, args, usage, tools=TOOLS):
    body = {"model": args.model, "messages": messages, "tools": tools, "temperature": 0.6, "max_tokens": 6000}
    if args.think_budget:
        body["thinking_token_budget"] = args.think_budget
    data = json.dumps(body).encode()
    for attempt in range(6):
        req = urllib.request.Request(BASE + "/chat/completions", data=data, headers={
            "Authorization": "Bearer " + KEY, "Content-Type": "application/json", "User-Agent": "shared-context-bench/0.2"})
        try:
            with urllib.request.urlopen(req, timeout=300) as r:
                j = json.load(r)
            u = j.get("usage") or {}
            usage["prompt"] += u.get("prompt_tokens", 0)
            usage["completion"] += u.get("completion_tokens", 0)
            usage["calls"] += 1
            return j["choices"][0]["message"]
        except (urllib.error.URLError, TimeoutError, KeyError, json.JSONDecodeError, ConnectionError):
            usage["infra_errors"] += 1
            time.sleep(5 * (attempt + 1))
    raise RuntimeError("model unavailable")

FINAL_RE = re.compile(r"FINAL:\s*\**\s*(-?[\d,]+(?:\.\d+)?)")
def parse_final(text):
    m = FINAL_RE.findall(text or "")
    try:
        return float(m[-1].replace(",", "")) if m else None
    except ValueError:
        return None

def run(task, scenario, strategy, args, seed, effect=None):
    tools = TOOLS + [SEND] if effect else TOOLS
    ledger, outbox, sent_keys = [], [], set()
    question = task["question"] + ("\nWhen you have the final figure, call send_report with it, then reply FINAL." if effect else "")
    rng = random.Random(seed * 7919 + 13)
    mem = Memory(task["facts"], task["topics"])
    usage = dict(prompt=0, completion=0, calls=0, infra_errors=0)
    pools = {"relevant": [task["relevant"]], "irrelevant": [task["irrelevant"]],
             "churn": [task["relevant"]] * 3, "phantom": ["PHANTOM"]}.get(scenario, [])
    pending = list(pools)
    answers_seen = {task["answer"](mem.values())}
    changes = 0
    rereads = 0          # memory reads the agent made after a change landed
    topic_level = strategy.endswith("_topic")

    def inject(keys_read, topics_read):
        nonlocal changes
        if not pending:
            return False
        if pending[0] == "PHANTOM":
            cand = [t for t in topics_read if discount(t) not in mem.e]
            if not cand:
                return False
            pending.pop(0)
            mem.write(discount(rng.choice(cand)), rng.choice([10, 20, 25]))
        else:
            pool = [k for k in pending[0] if k in keys_read]
            if not pool:
                return False
            pending.pop(0)
            k = rng.choice(pool)
            mem.write(k, bump(mem.e[k]["value"], rng))
        changes += 1
        answers_seen.add(task["answer"](mem.values()))
        return True

    def conflicts(keys_read, topics_read):
        out = []
        for k, v in keys_read.items():
            if mem.e[k]["version"] != v:
                out.append(f"- {k}: now {mem.e[k]['value']!r} (version {mem.e[k]['version']}; you read version {v})")
        if topic_level:
            for t, v in topics_read.items():
                if mem.tv[t] != v:
                    for k, x in mem.e.items():
                        if mem.topic_of(k) == t and k not in keys_read:
                            out.append(f"- {k}: new entry in topic {t}, value {x['value']!r} (version {x['version']})")
        return out

    t0 = time.time()
    windows = restarts = notes = 0
    final = outcome = None
    while windows < MAX_WINDOWS and outcome is None:
        windows += 1
        keys_read, topics_read = {}, {}
        msgs = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": question}]
        injected = False
        steps = 0
        restart = False
        while steps < MAX_STEPS:
            steps += 1
            msg = chat(msgs, args, usage, tools)
            calls = msg.get("tool_calls") or []
            msgs.append({"role": "assistant", "content": msg.get("content"), **({"tool_calls": calls} if calls else {})})
            if calls:
                for c in calls:
                    fn = c["function"]["name"]
                    try:
                        a = json.loads(c["function"].get("arguments") or "{}")
                    except json.JSONDecodeError:
                        a = {}
                    if fn == "memory_search":
                        t = str(a.get("topic", "")).lower().strip()
                        if t in mem.topics:
                            res = {k: dict(x) for k, x in mem.e.items() if mem.topic_of(k) == t}
                            topics_read[t] = mem.tv[t]
                        else:
                            res = {"error": f"unknown topic; search exactly one of: {', '.join(mem.topics)}"}
                    elif fn == "memory_get":
                        k = a.get("key", "")
                        res = {k: dict(mem.e[k])} if k in mem.e else {"error": "unknown key"}
                    elif fn == "send_report" and effect:
                        try:
                            amt = int(float(a.get("amount")))
                        except (TypeError, ValueError):
                            amt = None
                        if amt is not None:
                            if effect == "immediate":
                                ledger.append(amt)
                            elif effect == "idempotent":      # one key per run: report
                                if "report" not in sent_keys:
                                    sent_keys.add("report")
                                    ledger.append(amt)
                            elif effect == "outbox":
                                outbox.append(amt)
                        res = {"ok": True}
                    elif fn == "calc":
                        res = calc(str(a.get("expression", "")))
                    else:
                        res = {"error": "unknown tool"}
                    if fn in ("memory_search", "memory_get"):
                        rereads += changes > 0
                        for k, x in res.items():
                            if k != "error":
                                keys_read[k] = x["version"]
                    msgs.append({"role": "tool", "tool_call_id": c.get("id", ""), "content": json.dumps(res)})
                # late change: once every topic of this attempt has been read
                if not injected and set(task["topics"]) <= set(topics_read):
                    injected = inject(keys_read, topics_read)
                continue
            ans = parse_final(msg.get("content"))
            if ans is None:
                msgs.append({"role": "user", "content": "Reply with one line: FINAL: <integer>."})
                continue
            stale = conflicts(keys_read, topics_read)
            if strategy == "none" or not stale:
                final, outcome = ans, "commit"
                ledger.extend(outbox)
                outbox.clear()
                break
            cancelled = bool(outbox)
            outbox.clear()                  # outbox: staged effects die with the stale attempt
            use_note = strategy.startswith("note") or (strategy == "hybrid" and notes == 0 and restarts == 0)
            if not use_note:
                restarts += 1
                restart = True
                break
            if windows >= MAX_WINDOWS:
                outcome = "gave_up"
                break
            windows += 1
            notes += 1
            for k in keys_read:
                keys_read[k] = mem.e[k]["version"]
            for t in topics_read:
                topics_read[t] = mem.tv[t]
            if topic_level:
                for k, x in mem.e.items():
                    if mem.topic_of(k) in topics_read:
                        keys_read[k] = x["version"]
            msgs.append({"role": "user", "content": "Commit check: shared memory changed after you read it:\n" + "\n".join(stale) +
                         ("\nYour staged send_report was cancelled; send again once revised." if cancelled else "") +
                         "\nRevise your answer if this affects it, then reply FINAL: <integer> again."})
            inject(keys_read, topics_read)    # churn keeps writing while it revises
            steps = 0
        else:
            outcome = "step_cap"
        if outcome is None and restart and windows >= MAX_WINDOWS:
            outcome = "gave_up"
    truth = task["answer"](mem.values())
    if effect:
        right = [x for x in ledger if abs(x - truth) < 0.5]
        if len(ledger) == 0:
            ledger_grade = "missing"
        elif len(ledger) == 1:
            ledger_grade = "exact" if right else ("stale" if any(abs(ledger[0] - h) < 0.5 for h in answers_seen) else "wrong")
        else:
            ledger_grade = "dup_has_right" if right else "dup_all_wrong"
    else:
        ledger_grade = None
    if outcome == "commit":
        grade = "correct" if abs(final - truth) < 0.5 else ("stale" if any(abs(final - h) < 0.5 for h in answers_seen) else "wrong")
    else:
        grade = "no_commit"
    return dict(effect=effect, ledger=ledger, ledger_grade=ledger_grade, kind=task["kind"], scenario=scenario, strategy=strategy, seed=seed, model=args.model, grade=grade,
                outcome=outcome, final=final, truth=truth, changes=changes, restarts=restarts, notes=notes, rereads=rereads,
                wall_s=round(time.time() - t0, 1), **usage)

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--model", default="qwen3.6-35b-a3b")
    p.add_argument("--reps", type=int, default=3)
    p.add_argument("-j", type=int, default=6)
    p.add_argument("--think-budget", type=int, default=2048)
    p.add_argument("--out", required=True)
    p.add_argument("--chains", default="1,3,5")
    p.add_argument("--scenarios", default="stable,relevant,irrelevant,churn")
    p.add_argument("--strategies", default="none,strict,note,hybrid")
    p.add_argument("--effects", default="")
    args = p.parse_args()
    effects = args.effects.split(",") if args.effects else [None]
    jobs = [(int(n), sc, st, int(n) * 1000 + rep, ef) for rep in range(args.reps) for n in args.chains.split(",")
            for sc in args.scenarios.split(",") for st in args.strategies.split(",") for ef in effects]
    done = set()
    if os.path.exists(args.out):
        for line in open(args.out):
            r = json.loads(line)
            if r["grade"] != "infra_fail":
                done.add((int(r["kind"][5:]), r["scenario"], r["strategy"], r["seed"], r.get("effect")))
    jobs = [j for j in jobs if j not in done]
    print(f"{len(jobs)} runs", file=sys.stderr, flush=True)
    lock = threading.Lock()
    def go(j):
        n, sc, st, seed, ef = j
        task = make_chain(n, random.Random(seed))
        try:
            r = run(task, sc, st, args, seed, ef)
        except Exception as e:
            r = dict(kind=f"chain{n}", scenario=sc, strategy=st, seed=seed, model=args.model, grade="infra_fail", effect=ef, error=repr(e))
        with lock:
            with open(args.out, "a") as f:
                f.write(json.dumps(r) + "\n")
            print(r["kind"], sc, st, ef, seed, r["grade"], r.get("calls"), r.get("wall_s"), file=sys.stderr, flush=True)
    with ThreadPoolExecutor(args.j) as ex:
        list(ex.map(go, jobs))

if __name__ == "__main__":
    main()
