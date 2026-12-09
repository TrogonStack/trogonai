---
number: "0101"
slug: shared-context-is-checked-before-a-turn-finishes
status: draft
date: 2026-12-06
---

# ADR#0101: Shared Context Is Checked Before a Turn Finishes, and Its Effects Wait for the Check

## Context

Agents increasingly share what they read. Every session on a workspace reads
and writes the same notes file (`.memory/NOTES.md`), a team's subagents share
their parent's workspace, and shared memory stores are the next step. A turn
reads that context early and answers minutes later. When another writer
changes it in between, the turn finishes on facts that are no longer true.

The harness already holds an answer back at the end of a turn (the finish
review, the notes reminder, contract judgement) and sends it back with a
per-turn guidance note. Guidance in a per-turn note is followed far more
reliably than the same text in the system prompt.

We benchmarked the choices on synthetic tasks where agents read versioned
facts through tools and another writer changes them mid-run: 545 runs on two
local models (qwen3.6-35b-a3b, inkling-2-mini), with a calculator tool to keep
arithmetic out of the result.

- With no check at commit, a turn committed an outdated answer nearly every
  time a fact it used changed (38 of 42 in short tasks, 17 of 18 in longer ones, 6 of 6 on the second model).
- Both checks removed stale commits: rerunning from a fresh read
  (optimistic concurrency) and sending the answer back with what changed.
  With a calculator they were equally accurate (27 of 27 each).
- Sending the change back cost 18% fewer tokens than a rerun for one change
  and 37% fewer when the context kept changing, and the gap grew with task
  length (13% on one-topic tasks, 32% on five-topic tasks). On the second
  model a rerun was cheaper for a single change, so cost depends on the model
  and correctness does not.
- Note-then-rerun hybrids were no better than always sending the change back.
- Recording the versions of the keys a turn read missed a new entry that
  appeared in a topic it had already searched (0 of 10 across both models,
  the same as no check). Recording a version per searched topic caught it
  (11 of 11).
- Tool calls with external effects broke every check. A rerun or a revision
  repeated the effect (12 of 12 duplicated). An idempotency key per operation
  dropped the corrected effect and kept the stale one (12 of 12). Holding
  effects in an outbox released only when the check passed gave exactly one
  correct effect in 17 of 18, and the miss was two sends in one revision,
  both released.

## Decision

1. **A turn's shared reads are checked when it answers.** The harness records
   the version of each shared source as the turn last saw it, as whole
   sources or searched ranges, never as individual keys returned. When the
   turn gives a final answer and a source has changed since, the answer goes
   back with a per-turn guidance note listing what changed, and the model
   revises or confirms. A turn is sent back at most three times for this, so
   context that never settles cannot hold it open.
2. **The agent's own writes are not reported back to it.** After a step whose
   calls name a shared source, the turn has seen that source as it then
   stands. A change another writer makes during that same step is taken as
   the turn's own; that is the accepted gap.
3. **Calls with external effects wait for the check.** A call whose effect
   cannot be taken back is staged in an outbox for the turn. The outbox is
   released when the turn's answer passes the check, and dropped, with the
   model told so, when the answer is sent back. Only the effect matching the
   committed answer is released: one per operation, the last one staged.
   Idempotency keys stay what they are (the same call retried after a crash),
   never a way to merge revisions of a call.

The first source under this rule is the workspace notes file. The whole file
is the range a turn has read, so new entries are caught. The outbox follows
in its own change, starting with MCP tools that do not declare themselves
read-only.

## Consequences

- A turn can finish later, by up to three revisions, when shared context
  changes under it. A turn on context nobody else touched costs nothing more
  than one read of each source at the end.
- Shared stores added later must expose a version per source or range, not
  only per key, to take part.
- The model, not the harness, decides whether a change matters, so a change
  that does not affect the answer still costs a revision.
- Effects staged in the outbox are not visible to the turn's later calls
  until it finishes; tools that read their own effects back need to be
  treated as read-only or run unstaged.

## References

- [Shared context at commit time](../../experiments/harness-benchmarks/shared-context-commit/README.md): the benchmark, its scripts and raw results.
- [ADR#0013: Origin Stream Sequence Header](0013-origin-stream-sequence-header.md)
- [ADR#0061: Turn Identity Belongs on Every Turn-Scoped Session Event](0061-session-turn-id-on-turn-scoped-events.md)
