"""Median ops/s, p99 and RSS per allocator and config, with speedup vs system.
Usage: python3 summarize.py results-<host>.tsv"""
import csv, statistics, sys
from collections import defaultdict

rows = list(csv.DictReader(open(sys.argv[1]), delimiter="\t"))
by = defaultdict(list)
for r in rows:
    by[(r["mode"], int(r["threads"]), int(r["payload_kb"]), r["allocator"])].append(r)
med = lambda rs, k: statistics.median(float(r[k]) for r in rs)
configs = sorted({k[:3] for k in by}, key=lambda c: (c[2], ["same", "cross", "tokio", "local"].index(c[0]), c[1]))
allocs = sorted({k[3] for k in by}, key=lambda a: (a != "system", a))
print("| mode | threads | kB | allocator | ops/s | vs system | p99 µs | max RSS MB | runs |")
print("|---|---:|---:|---|---:|---:|---:|---:|---:|")
for c in configs:
    base = med(by[c + ("system",)], "ops_per_s")
    for a in allocs:
        rs = by.get(c + (a,))
        if not rs:
            print(f"| {c[0]} | {c[1]} | {c[2]} | {a} | missing | | | | 0 |")
            continue
        ops = med(rs, "ops_per_s")
        print(f"| {c[0]} | {c[1]} | {c[2]} | {a} | {ops:,.0f} | {ops/base:.2f}x | {med(rs,'p99_us'):,.0f} | {med(rs,'max_rss_mb'):.0f} | {len(rs)} |")
