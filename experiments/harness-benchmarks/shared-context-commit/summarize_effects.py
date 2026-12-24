"""Ledger outcomes of round3.py runs: what the outside system ended up holding."""
import collections
import json
import sys

rows = [json.loads(line) for line in open(sys.argv[1])]
ledger = collections.defaultdict(collections.Counter)
answers = collections.defaultdict(collections.Counter)
tokens = collections.defaultdict(list)
for r in rows:
    key = (r["scenario"], r["strategy"], r["effect"])
    ledger[key][r.get("ledger_grade") or r["grade"]] += 1
    answers[key][r["grade"]] += 1
    tokens[key].append(r.get("prompt", 0) + r.get("completion", 0))
print("| scenario | strategy | effect | answer right | ledger exact | ledger stale only | duplicated | tokens |")
print("|---|---|---|---:|---:|---:|---:|---:|")
for key in sorted(ledger):
    c, n = ledger[key], sum(ledger[key].values())
    dup = c["dup_has_right"] + c["dup_all_wrong"]
    print(f"| {key[0]} | {key[1]} | {key[2]} | {answers[key]['correct']}/{n} | {c['exact']} | {c['stale']} | {dup} | {sum(tokens[key]) // n} |")
