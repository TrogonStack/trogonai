"""Median per group of #2471 driver lines. Usage: summarize.py KEYS < out/file.txt (KEYS like cores,conc)."""
import collections, re, statistics as st, sys
keys = sys.argv[1].split(",")
groups = collections.defaultdict(list)
for line in sys.stdin:
    d = dict(re.findall(r"(\w+)=(\S*)", line))
    if "rate" in d:
        groups[tuple(d.get(k, "") for k in keys)].append(d)
for k, rows in groups.items():
    m = lambda f: st.median(float(r[f].rstrip("/sm")) for r in rows)
    print(" ".join(k), f"n={len(rows)} rate={m('rate'):.0f} p50={m('p50')} p99={m('p99')} "
          f"cpu={m('cpu_user') + m('cpu_sys'):.2f} sys={m('sys_share')} us/call={m('cpu_per_call_us')} busy={m('worker_busy')}")
