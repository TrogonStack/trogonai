import json, sys, collections
rows = [json.loads(l) for l in open(sys.argv[1])]
g = collections.defaultdict(list)
for r in rows: g[(r["scenario"], r["strategy"])].append(r)
print(f"{'scenario':11} {'strategy':7} {'n':>3} {'correct':>8} {'stale':>6} {'wrong':>6} {'nocommit':>8} {'calls':>6} {'tokens':>7} {'wall_s':>7} {'infra':>5}")
for sc in ["stable","relevant","irrelevant","churn"]:
    for st in ["none","strict","note"]:
        rs = g.get((sc, st), [])
        if not rs: continue
        n = len(rs); c = collections.Counter(r["grade"] for r in rs)
        ok = [r for r in rs if "calls" in r]
        m = lambda k: sum(r[k] for r in ok)/max(1,len(ok))
        print(f"{sc:11} {st:7} {n:3} {c['correct']:8} {c['stale']:6} {c['wrong']:6} {c['no_commit']+c['infra_fail']:8} {m('calls'):6.1f} {m('prompt')+m('completion'):7.0f} {m('wall_s'):7.1f} {sum(r.get('infra_errors',0) for r in ok):5}")
