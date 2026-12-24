# Shared context at commit time

When agents share memory, one agent can answer on facts another has changed
since it read them. This experiment measures what to do about that when the
agent answers, and is the evidence behind
[ADR#0101](../../../docs/adr/0101-shared-context-is-checked-before-a-turn-finishes.md).

Each run gives an agent a task over versioned facts in a shared memory: it
looks them up with `memory_search` (one topic) and `memory_get` (one key), and
answers `FINAL: <integer>`. While it works, another writer changes memory. When
it answers, the harness applies one strategy:

| strategy | at commit |
|---|---|
| `none` | accept the answer |
| `strict` | if anything the agent read has a newer version, discard the answer and rerun from a fresh read (optimistic concurrency) |
| `note` | if anything it read changed, tell it what changed and let it revise |
| `hybrid` | `note` on the first conflict, `strict` after |
| `note_topic`, `strict_topic` | as above, but the read set holds a version per searched topic, not per key returned |

Scenarios: `stable` (nothing changes), `relevant` (a fact the answer needs
changes), `irrelevant` (a fact the agent read but does not need changes),
`churn` (three relevant changes, one per attempt or revision), `phantom` (a new
entry that changes the answer appears in a topic the agent already searched).

Tasks are synthetic arithmetic over the facts (fleet cost, storage, retry
budget, people cost, egress, ticket backlog), so every answer has one right
integer and a stale answer can be told apart from a wrong one.

## Running

```bash
export BENCH_BASE_URL=https://.../v1   # any OpenAI-compatible endpoint with tool calls
export BENCH_API_KEY=...
python3 round1.py --reps 3 --out results/round1-qwen.jsonl
python3 round2.py --reps 3 --chains 1,3,5 --out results/round2-length-qwen.jsonl
python3 round2.py --reps 4 --chains 3 --scenarios stable,phantom \
  --strategies none,note,note_topic,strict_topic --out results/round2-phantom-qwen.jsonl
python3 round3.py --reps 3 --chains 3 --scenarios stable,relevant,churn \
  --strategies none,strict,note --effects immediate,idempotent,outbox --out results/round3-effects-qwen.jsonl
python3 summarize.py results/round2-length-qwen.jsonl scenario strategy
python3 summarize_effects.py results/round3-effects-qwen.jsonl
python3 round2.py --model inkling-2-mini --reps 3 --chains 3 --scenarios relevant,churn,phantom \
  --strategies none,strict,note,note_topic --out results/round3-inkling.jsonl
```

A rerun with the same `--out` skips runs already recorded. Errors talking to
the model are counted apart from task failures (`infra_errors`, `infra_fail`);
every result below had none.

- `round1.py`: short tasks, no calculator, the change lands after the agent's
  first read.
- `round2.py`: adds a `calc` tool, tasks over 1, 3 or 5 topics searched one at
  a time, changes that land once every topic has been read, `hybrid`, topic
  read sets and `phantom`.
- `round3.py`: round 2 plus a `send_report(amount)` call on an outside ledger,
  handled `immediate`, `idempotent` (one key per run) or through an `outbox`
  (staged; released when the answer passes the check, dropped when it goes
  back).

## Results: 2026-12-06

Models: `qwen3.6-35b-a3b` (all rounds) and `inkling-2-mini` (round 3 check),
both served locally with a 2,048-token thinking budget, temperature 0.6.
Raw rows are in `results/`. Token counts are prompt plus completion per run.

### Round 1: short tasks, no calculator (252 runs, qwen)

| scenario | strategy | correct | stale | wrong | calls | tokens |
|---|---|---:|---:|---:|---:|---:|
| relevant | none | 2/21 | 18 | 1 | 2.1 | 1,598 |
| relevant | strict | 21/21 | 0 | 0 | 4.2 | 3,085 |
| relevant | note | 19/21 | 0 | 2 | 3.1 | 2,866 |
| irrelevant | strict | 21/21 | 0 | 0 | 4.2 | 3,129 |
| irrelevant | note | 21/21 | 0 | 0 | 3.2 | 3,348 |
| churn | none | 1/21 | 20 | 0 | 2.1 | 1,554 |
| churn | strict | 21/21 | 0 | 0 | 7.9 | 6,008 |
| churn | note | 18/21 | 0 | 3 | 5.1 | 5,595 |

Every `wrong` answer was an arithmetic slip, not a stale value; `note` got a
few more because a revision redoes the arithmetic. Round 2 adds a calculator.

### Round 2: longer tasks with a calculator (176 runs, qwen)

Each row is 9 runs (1-, 3- and 5-topic tasks, 3 each).

| scenario | strategy | correct | stale | calls | tokens | seconds |
|---|---|---:|---:|---:|---:|---:|
| relevant | none | 0/9 | 9 | 4.6 | 6,333 | 91 |
| relevant | strict | 9/9 | 0 | 8.9 | 12,226 | 177 |
| relevant | note | 9/9 | 0 | 6.6 | 10,087 | 134 |
| relevant | hybrid | 9/9 | 0 | 6.4 | 9,817 | 133 |
| irrelevant | none | 9/9 | 0 | 4.9 | 6,595 | 95 |
| irrelevant | strict | 9/9 | 0 | 9.1 | 12,480 | 183 |
| irrelevant | note | 9/9 | 0 | 5.6 | 8,240 | 117 |
| churn | none | 1/9 | 8 | 4.9 | 6,956 | 102 |
| churn | strict | 9/9 | 0 | 18.9 | 26,473 | 357 |
| churn | note | 9/9 | 0 | 10.0 | 16,714 | 210 |
| churn | hybrid | 9/9 | 0 | 16.0 | 22,532 | 311 |

No answer anywhere was wrong for a reason other than staleness. `note` cost
less than `strict` by more as tasks grew (all scenarios):

| task | strict tokens | note tokens | saving |
|---|---:|---:|---:|
| 1 topic | 6,656 | 5,814 | 13% |
| 3 topics | 14,749 | 10,785 | 27% |
| 5 topics | 21,615 | 14,747 | 32% |

Phantom entries, 3-topic tasks, 4 runs each:

| strategy | correct | stale |
|---|---:|---:|
| none | 1/4 | 3 |
| note (key read set) | 0/4 | 4 |
| note_topic | 4/4 | 0 |
| strict_topic | 4/4 | 0 |

A read set of keys cannot see a key that did not exist when it was read: it did
no better than no check at all.

### Round 3: a second model (36 runs, inkling-2-mini)

3-topic tasks, 3 runs each.

| scenario | strategy | correct | stale | calls | tokens | seconds |
|---|---|---:|---:|---:|---:|---:|
| relevant | none | 0/3 | 3 | 4.3 | 5,112 | 22 |
| relevant | strict | 3/3 | 0 | 8.3 | 9,571 | 40 |
| relevant | note | 3/3 | 0 | 8.7 | 11,932 | 33 |
| churn | none | 0/3 | 3 | 4.0 | 4,451 | 19 |
| churn | strict | 3/3 | 0 | 17.0 | 19,727 | 84 |
| churn | note | 3/3 | 0 | 10.7 | 16,384 | 43 |
| phantom | strict (key) | 0/3 | 3 | 4.0 | 4,609 | 24 |
| phantom | note (key) | 0/3 | 3 | 4.0 | 4,581 | 22 |
| phantom | note_topic | 3/3 | 0 | 6.0 | 7,698 | 32 |

Correctness held. Cost did not: on this model a rerun was cheaper in tokens
for a single change, and `note` won only under churn.

### Round 3: external effects (81 runs, qwen)

The answer was right in every checked run; what differs is what the ledger
outside ended up holding. 3 runs per row.

| scenario | strategy | effect | ledger exact | stale only | duplicated |
|---|---|---|---:|---:|---:|
| relevant | strict | immediate | 0 | 0 | 3 |
| relevant | strict | idempotent | 0 | 3 | 0 |
| relevant | strict | outbox | 3 | 0 | 0 |
| relevant | note | immediate | 0 | 0 | 3 |
| relevant | note | idempotent | 0 | 3 | 0 |
| relevant | note | outbox | 3 | 0 | 0 |
| churn | strict | immediate | 0 | 0 | 3 |
| churn | strict | idempotent | 0 | 3 | 0 |
| churn | strict | outbox | 3 | 0 | 0 |
| churn | note | immediate | 0 | 0 | 3 |
| churn | note | idempotent | 0 | 3 | 0 |
| churn | note | outbox | 2 | 0 | 1 |

- `immediate`: the stale send and the corrected one both reached the ledger.
- `idempotent`: the corrected send reused the operation's key, was taken for a
  retry and dropped, so the stale value stayed while the agent reported success.
- `outbox`: exact in 17 of 18. The miss was the agent sending twice in one
  revision, both staged and both released; releasing only the send matching
  the committed answer fixes it.
- With no check (`none`, not shown), every run with a change put a stale value
  on the ledger.

## Takeaways

1. Check shared context when the agent answers. Without a check it commits
   stale work nearly every time a fact it used changes.
2. On a conflict, telling the agent what changed is as accurate as a rerun and
   usually cheaper, more so for long tasks and context that keeps changing.
3. Version whole sources or searched ranges, not the keys returned, or new
   entries slip past the check.
4. Hold external effects until the check passes and release only the one that
   matches the committed answer. Idempotency keys are for retrying the same
   call, not for merging revisions of it.

## Limits

- Synthetic arithmetic tasks of 2 to 30 model calls; a real run that takes
  minutes makes a rerun relatively more expensive.
- 3 or 4 runs per cell in rounds 2 and 3; the all-or-nothing results
  (phantom, effects) are clear, the cost ratios are rough.
- A change to a fact the agent never read is not tested; no read set can catch
  it.
- `round3.py` repeats `round2.py` with the effect added rather than importing
  it, so the rounds stay runnable as they were run.
