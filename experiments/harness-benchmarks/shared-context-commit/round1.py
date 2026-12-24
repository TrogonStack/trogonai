#!/usr/bin/env python3
"""Stale-context commit strategies for agents sharing memory.

An agent reads facts from shared memory through tools, then answers. While it
works, another writer changes memory. At commit time the harness applies one of:
  none   - accept the answer as-is
  strict - OCC: if any entry the agent read has a newer version, discard and rerun
  note   - if any read entry changed, tell the agent what changed and let it revise
Scenarios: stable (no change), relevant (changes a needed fact), irrelevant
(changes a fact the agent read but does not need), churn (3 relevant changes,
one per attempt/revision window).
"""
import argparse, json, os, random, re, sys, threading, time, urllib.request, urllib.error
from concurrent.futures import ThreadPoolExecutor

BASE = os.environ["BENCH_BASE_URL"]  # an OpenAI-compatible /v1 base URL
KEY = os.environ["BENCH_API_KEY"]
MAX_WINDOWS = 4      # attempts (strict) or commit checks (note)
MAX_STEPS = 8        # model calls per attempt

# ---------------------------------------------------------------- tasks
def make_task(kind, rng):
    if kind == "fleet":
        f = dict(fleet_nodes=rng.randint(4, 40), fleet_hourly_price_cents=rng.randint(11, 95),
                 fleet_hours_per_month=rng.choice([600, 720, 730]),
                 fleet_owner=rng.choice(["team-ash", "team-birch"]), fleet_region=rng.choice(["eu-1", "us-2"]))
        q = "What is the monthly cost of the batch fleet in cents (nodes x hourly price in cents x hours per month)?"
        ans = lambda m: m["fleet_nodes"] * m["fleet_hourly_price_cents"] * m["fleet_hours_per_month"]
        rel, irr = ["fleet_hourly_price_cents", "fleet_nodes"], ["fleet_owner", "fleet_region"]
        topic = "fleet"
    elif kind == "storage":
        f = dict(storage_users=rng.randint(1000, 9000), storage_mb_per_user=rng.randint(20, 300),
                 storage_replication=rng.choice([2, 3]), storage_engine=rng.choice(["s3", "ceph"]),
                 storage_oncall=rng.choice(["kim", "lee"]))
        q = "How many MB of raw disk does user storage need (users x MB per user x replication factor)?"
        ans = lambda m: m["storage_users"] * m["storage_mb_per_user"] * m["storage_replication"]
        rel, irr = ["storage_mb_per_user", "storage_users"], ["storage_engine", "storage_oncall"]
        topic = "storage"
    elif kind == "retry":
        f = dict(retry_timeout_s=rng.randint(2, 30), retry_max_retries=rng.randint(1, 6),
                 retry_backoff_s=rng.randint(1, 10), retry_library=rng.choice(["tower", "backon"]),
                 retry_owner=rng.choice(["team-ash", "team-cedar"]))
        q = ("What is the worst-case seconds a request can take: (max retries + 1) x timeout, "
             "plus max retries x backoff?")
        ans = lambda m: (m["retry_max_retries"] + 1) * m["retry_timeout_s"] + m["retry_max_retries"] * m["retry_backoff_s"]
        rel, irr = ["retry_timeout_s", "retry_max_retries"], ["retry_library", "retry_owner"]
        topic = "retry"
    elif kind == "budget":
        f = dict(budget_engineers=rng.randint(3, 20), budget_engineer_monthly_k=rng.randint(8, 20),
                 budget_contractors=rng.randint(0, 6), budget_contractor_monthly_k=rng.randint(5, 15),
                 budget_cost_center=rng.choice(["cc-104", "cc-221"]), budget_approver=rng.choice(["ana", "raj"]))
        q = "What is the team's monthly people cost in thousands (engineers x engineer cost + contractors x contractor cost)?"
        ans = lambda m: m["budget_engineers"] * m["budget_engineer_monthly_k"] + m["budget_contractors"] * m["budget_contractor_monthly_k"]
        rel, irr = ["budget_engineer_monthly_k", "budget_engineers"], ["budget_cost_center", "budget_approver"]
        topic = "budget"
    elif kind == "egress":
        f = dict(egress_requests_per_day=rng.randint(10, 90) * 1000, egress_kb_per_response=rng.randint(4, 120),
                 egress_days=rng.choice([28, 30, 31]), egress_cdn=rng.choice(["edge-a", "edge-b"]),
                 egress_format=rng.choice(["json", "cbor"]))
        q = "How many KB of egress per period (requests per day x KB per response x days)?"
        ans = lambda m: m["egress_requests_per_day"] * m["egress_kb_per_response"] * m["egress_days"]
        rel, irr = ["egress_kb_per_response", "egress_requests_per_day"], ["egress_cdn", "egress_format"]
        topic = "egress"
    elif kind == "support":
        f = dict(support_open_tickets=rng.randint(100, 900), support_agents=rng.randint(3, 12),
                 support_tickets_per_agent_day=rng.randint(5, 25), support_tool=rng.choice(["zen", "front"]),
                 support_lead=rng.choice(["mo", "ivo"]))
        q = ("How many whole days to clear the open ticket backlog: open tickets divided by "
             "(agents x tickets per agent per day), rounded up?")
        ans = lambda m: -(-m["support_open_tickets"] // (m["support_agents"] * m["support_tickets_per_agent_day"]))
        rel, irr = ["support_agents", "support_open_tickets"], ["support_tool", "support_lead"]
        topic = "support"
    else:
        raise ValueError(kind)
    return dict(kind=kind, topic=topic, facts=f, question=q, answer=ans, relevant=rel, irrelevant=irr)

KINDS = ["fleet", "storage", "retry", "budget", "egress", "support"]

def make_combo(rng):
    parts = [make_task(k, rng) for k in rng.sample(KINDS, 3)]
    facts = {}
    for t in parts:
        facts.update(t["facts"])
    q = "Compute three figures and answer with their sum.\n" + "\n".join(
        f"{i+1}. (topic: {t['topic']}) {t['question']}" for i, t in enumerate(parts))
    return dict(kind="combo", topic=",".join(t["topic"] for t in parts), facts=facts, question=q,
                answer=lambda m: sum(t["answer"](m) for t in parts),
                relevant=[k for t in parts for k in t["relevant"]], irrelevant=[k for t in parts for k in t["irrelevant"]])

def bump(v, rng):
    if isinstance(v, int):
        return v + max(1, round(v * rng.choice([0.2, 0.3, 0.5]))) * rng.choice([1, 1, -1]) if v > 4 else v + rng.randint(1, 3)
    return v + "-v2"

# ---------------------------------------------------------------- memory
class Memory:
    def __init__(self, facts, topic):
        self.topics = topic.split(",")
        self.e = {k: {"value": v, "version": 1} for k, v in facts.items()}
    def values(self):
        return {k: x["value"] for k, x in self.e.items()}
    def write(self, k, v):
        self.e[k] = {"value": v, "version": self.e[k]["version"] + 1}

TOOLS = [
    {"type": "function", "function": {"name": "memory_search", "description": "Return every shared-memory entry for a topic, with versions.",
        "parameters": {"type": "object", "properties": {"topic": {"type": "string"}}, "required": ["topic"]}}},
    {"type": "function", "function": {"name": "memory_get", "description": "Return one shared-memory entry by key, with its version.",
        "parameters": {"type": "object", "properties": {"key": {"type": "string"}}, "required": ["key"]}}},
]

SYSTEM = ("You are an agent working against a shared team memory that other agents also update. "
          "Use the tools to look up facts; never guess values. When done, reply with one line: FINAL: <integer>.")

# ---------------------------------------------------------------- model
def chat(messages, args, usage):
    body = {"model": args.model, "messages": messages, "tools": TOOLS, "temperature": 0.6, "max_tokens": 6000}
    if args.think_budget:
        body["thinking_token_budget"] = args.think_budget
    data = json.dumps(body).encode()
    for attempt in range(5):
        req = urllib.request.Request(BASE + "/chat/completions", data=data, headers={
            "Authorization": "Bearer " + KEY, "Content-Type": "application/json", "User-Agent": "shared-context-bench/0.1"})
        try:
            with urllib.request.urlopen(req, timeout=300) as r:
                j = json.load(r)
            u = j.get("usage") or {}
            usage["prompt"] += u.get("prompt_tokens", 0)
            usage["completion"] += u.get("completion_tokens", 0)
            usage["calls"] += 1
            return j["choices"][0]["message"]
        except (urllib.error.URLError, TimeoutError, KeyError, json.JSONDecodeError) as e:
            usage["infra_errors"] += 1
            time.sleep(3 * (attempt + 1))
    raise RuntimeError("model unavailable")

FINAL_RE = re.compile(r"FINAL:\s*\**\s*(-?[\d,]+(?:\.\d+)?)")

def parse_final(text):
    m = FINAL_RE.findall(text or "")
    if not m:
        return None
    try:
        return float(m[-1].replace(",", ""))
    except ValueError:
        return None

# ---------------------------------------------------------------- one run
def run(task, scenario, strategy, args, seed):
    rng = random.Random(seed * 7919 + 13)
    mem = Memory(task["facts"], task["topic"])
    usage = dict(prompt=0, completion=0, calls=0, infra_errors=0)
    pending = []           # candidate key pools for changes waiting to land
    if scenario == "relevant":
        pending = [task["relevant"]]
    elif scenario == "irrelevant":
        pending = [task["irrelevant"]]
    elif scenario == "churn":
        pending = [task["relevant"]] * 3
    history_answers = {task["answer"](mem.values())}
    changes = 0

    def inject(readset):
        """Land the next change on a key the agent has already read; False if none read yet."""
        nonlocal changes
        if pending:
            pool = [k for k in pending[0] if k in readset]
            if not pool:
                return False
            pending.pop(0)
            k = rng.choice(pool)
            mem.write(k, bump(mem.e[k]["value"], rng))
            changes += 1
            history_answers.add(task["answer"](mem.values()))
        return True

    t0 = time.time()
    windows = 0
    final = None
    outcome = None
    restarts = notes = 0
    while windows < MAX_WINDOWS and outcome is None:
        windows += 1
        readset = {}
        msgs = [{"role": "system", "content": SYSTEM},
                {"role": "user", "content": (task['question'] if task['kind'] == 'combo' else f"Topic: {task['topic']}. {task['question']}")}]
        injected_this_attempt = False
        steps = 0
        while steps < MAX_STEPS:
            steps += 1
            msg = chat(msgs, args, usage)
            calls = msg.get("tool_calls") or []
            msgs.append({k: v for k, v in msg.items() if k in ("role", "content", "tool_calls")} | {"role": "assistant"})
            if calls:
                for c in calls:
                    fn = c["function"]["name"]
                    try:
                        a = json.loads(c["function"].get("arguments") or "{}")
                    except json.JSONDecodeError:
                        a = {}
                    if fn == "memory_search":
                        want = a.get("topic", "").lower()
                        hits = {k: dict(x) for k, x in mem.e.items() if any(tp in want and k.startswith(tp + "_") for tp in mem.topics)}
                        res = hits or {"error": f"no entries; known topics: {', '.join(mem.topics)}"}
                    elif fn == "memory_get":
                        k = a.get("key", "")
                        res = {k: dict(mem.e[k])} if k in mem.e else {"error": "unknown key"}
                    else:
                        res = {"error": "unknown tool"}
                    for k, x in res.items():
                        if k != "error":
                            readset[k] = x["version"]
                    msgs.append({"role": "tool", "tool_call_id": c.get("id", ""), "content": json.dumps(res)})
                if readset and not injected_this_attempt:
                    injected_this_attempt = inject(readset)   # another writer lands after the agent read
                continue
            ans = parse_final(msg.get("content"))
            if ans is None:
                msgs.append({"role": "user", "content": "Reply with one line: FINAL: <integer>."})
                continue
            stale = {k: (v, mem.e[k]["version"]) for k, v in readset.items() if mem.e[k]["version"] != v}
            if strategy == "none" or not stale:
                final, outcome = ans, "commit"
                break
            if strategy == "strict":
                restarts += 1
                break           # discard; fresh attempt
            # note strategy
            if windows >= MAX_WINDOWS:
                outcome = "gave_up"
                break
            windows += 1
            notes += 1
            lines = [f"- {k}: now {mem.e[k]['value']!r} (version {mem.e[k]['version']}; you read version {v})" for k, (v, _) in stale.items()]
            for k in stale:
                readset[k] = mem.e[k]["version"]
            msgs.append({"role": "user", "content": "Commit check: shared memory changed after you read it:\n" + "\n".join(lines) +
                         "\nRevise your answer if this affects it, then reply FINAL: <integer> again."})
            inject(readset)     # churn keeps writing while it revises
            steps = 0
        else:
            outcome = "step_cap"
        if outcome is None and strategy == "strict" and windows >= MAX_WINDOWS:
            outcome = "gave_up"
    truth = task["answer"](mem.values())
    if outcome == "commit":
        if abs(final - truth) < 0.5:
            grade = "correct"
        elif any(abs(final - h) < 0.5 for h in history_answers):
            grade = "stale"
        else:
            grade = "wrong"
    else:
        grade = "no_commit"
    return dict(kind=task["kind"], scenario=scenario, strategy=strategy, seed=seed, model=args.model,
                grade=grade, outcome=outcome, final=final, truth=truth, changes=changes,
                restarts=restarts, notes=notes, wall_s=round(time.time() - t0, 1), **usage)

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--model", default="qwen3.6-35b-a3b")
    p.add_argument("--reps", type=int, default=2)
    p.add_argument("-j", type=int, default=4)
    p.add_argument("--think-budget", type=int, default=2048)
    p.add_argument("--out", required=True)
    p.add_argument("--scenarios", default="stable,relevant,irrelevant,churn")
    p.add_argument("--strategies", default="none,strict,note")
    p.add_argument("--kinds", default=",".join(KINDS))
    args = p.parse_args()
    jobs = []
    for rep in range(args.reps):
        for kind in args.kinds.split(","):
            for sc in args.scenarios.split(","):
                for st in args.strategies.split(","):
                    seed = ((KINDS + ["combo"]).index(kind) * 1000 + rep)
                    jobs.append((kind, sc, st, seed))
    lock = threading.Lock()
    done = set()
    if os.path.exists(args.out):
        for line in open(args.out):
            r = json.loads(line)
            done.add((r["kind"], r["scenario"], r["strategy"], r["seed"]))
    jobs = [j for j in jobs if j not in done]
    print(f"{len(jobs)} runs", file=sys.stderr)

    def go(j):
        kind, sc, st, seed = j
        task = make_combo(random.Random(seed)) if kind == "combo" else make_task(kind, random.Random(seed))
        try:
            r = run(task, sc, st, args, seed)
        except Exception as e:
            r = dict(kind=kind, scenario=sc, strategy=st, seed=seed, model=args.model, grade="infra_fail", error=str(e))
        with lock:
            with open(args.out, "a") as f:
                f.write(json.dumps(r) + "\n")
            print(kind, sc, st, seed, r.get("grade"), r.get("calls"), r.get("wall_s"), file=sys.stderr, flush=True)
    with ThreadPoolExecutor(args.j) as ex:
        list(ex.map(go, jobs))

if __name__ == "__main__":
    main()
