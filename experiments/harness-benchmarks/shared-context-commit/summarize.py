import json, sys, collections
rows = [json.loads(l) for l in open(sys.argv[1])]
by = sys.argv[2:] or ["kind", "scenario", "strategy"]
g = collections.defaultdict(list)
for r in rows: g[tuple(r[k] for k in by)].append(r)
print(" ".join(f"{k:10}" for k in by), f"{'n':>3} {'ok':>3} {'stale':>5} {'wrong':>5} {'nocom':>5} {'calls':>6} {'tokens':>7} {'wall_s':>7} {'notes':>5} {'rest':>5} {'reread':>6}")
for key in sorted(g):
    rs = g[key]; c = collections.Counter(r["grade"] for r in rs); ok = [r for r in rs if "calls" in r]
    m = lambda k: sum(r.get(k, 0) for r in ok) / max(1, len(ok))
    print(" ".join(f"{str(k):10}" for k in key), f"{len(rs):3} {c['correct']:3} {c['stale']:5} {c['wrong']:5} {c['no_commit']+c['infra_fail']:5} {m('calls'):6.1f} {m('prompt')+m('completion'):7.0f} {m('wall_s'):7.0f} {m('notes'):5.1f} {m('restarts'):5.1f} {m('rereads'):6.1f}")
