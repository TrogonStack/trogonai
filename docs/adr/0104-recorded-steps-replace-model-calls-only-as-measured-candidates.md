---
number: "0104"
slug: recorded-steps-replace-model-calls-only-as-measured-candidates
status: draft
date: 2026-12-07
---

# ADR#0104: A Recorded Step Replaces a Model Call Only as a Measured Candidate, and Passes Every Gate a Chosen Call Does

## Context

The harness asks the provider for every step of a turn. `gateway_step` makes
one provider call, `step_gate` puts the calls it returns through their
lifecycle, and `step_dispatch` runs them. The next call is asked for even when
it is predictable: an agent that runs the same chore every night asks the model
again, every night, to run the tests and then read the log.

The HarnessMinusMinus report (arXiv 2610.32813) proposes reusing actions an
agent has already resolved, through executable decision graphs, so that the
model is not called again after every tool result. Skipping those calls
saves tokens and latency. It also brings four risks this platform has
to rule out:

- **A wrong replay fails silently.** A replayed step that no longer fits the
  workspace raises no error. Nothing in the turn says the model would have done
  something else.
- **A replay could bypass a gate.** A call that passed review in one session
  has no standing in the next. A replay that skips `step_gate` or the
  permission checks would carry an old approval into a new context.
- **The record would misstate who chose.** The session log records a tool call
  as `trogonai_local` or `provider_executed`. A replayed call recorded as
  either one claims a decision that no model made.
- **An improvement would bypass the improvement loop.**
  [ADR#0072](./0072-agents-improve-through-recorded-candidates.md) settles that
  an agent changes only through a recorded candidate, scored blind and promoted
  through a proposal. A replay table learned inside a running session would
  change behavior without either.

How much this saves is not known yet. `experiments/replay-predictability`
measures it from session logs. It scores each step against a table that
holds only steps from other sessions' turns written before the step's own turn
started, and applies
the rules in Decision 2: an exact match on calls, their order and their exit
codes, no replay of a turn's end, and none across steering. It reports the
share of model calls
an exact-argument replay would have skipped and how many replays would have
been wrong. No results are recorded here yet.

## Decision

### 0. Nothing here is built before the measurement says it pays

This ADR stays a draft until `experiments/replay-predictability` has been run
on a named workload and its results are written into this ADR. The bar for
acceptance is an `exact` saved share of at least 30% of steps on that workload,
with wrong replays under 1% of replays. A workload that does not meet the bar
does not get replay, whatever another workload shows.

### 1. A replay table is recorded content, and reaches a Session only through a candidate

A replay table is built offline from session logs and recorded once. It is
immutable, its bytes are a `ClaimCheck content_ref`, and it is pinned by
digest. It reaches a Session only as an edit of a `Candidate`
([ADR#0072](./0072-agents-improve-through-recorded-candidates.md) Decision 1),
which is an additive edit kind inside the base revision's `EditableSurface`.
It becomes part of an Agent revision only through a proposal and its
activation.

A Session never learns a table while it runs, and never predicts from its own
steps. The measurement makes the same rule: a session never predicts itself.

### 2. A replay needs an exact match, and never ends a turn

The state before a step is the last `order` steps of the turn. Each step is
its calls' exact signatures (tool name and canonical arguments), in the order
the reply gave them, together with
how they ended (status, and exit code for a command). The table holds, for a
state, the next step and how often it followed. Replay happens only when:

- the state matches exactly, and
- the entry's support and its share of past visits meet the thresholds pinned
  in the table.

Anything else is a provider call. On any divergence (an unseen state, a
different outcome, an entry below the thresholds) the turn goes back to the
model, and the steps replayed so far stay in its history.

A replay never decides that a turn is finished. Saying a turn is done, and what
it achieved, is always the model's reply. A replay never crosses steering:
once a person speaks mid-turn, the state resets and the next step is the
model's. Calls the provider ran itself are never replayed.

### 3. A replayed call passes every gate a chosen call passes

A replayed step enters the loop as the tool calls a provider reply would have
returned, before `step_gate`. It goes through the same lifecycle, permission
review, policy bindings, context checks and dispatch. Nothing in a table grants
anything: an approval recorded in the session the table came from does not
carry over. A replayed call that a gate refuses ends replay for the turn, and
the model gets the refusal as it would for its own call.

### 4. The record says the model did not choose

`Provenance` gains a variant for a replayed call that names the table
(`content_ref` and digest) and the entry that produced it. The conversation
log writes it with its own provenance label, beside `trogonai_local` and
`provider_executed`. The transcript, the step journal and the run-history
query show a replayed call as replayed. A judge reading a run
([ADR#0072](./0072-agents-improve-through-recorded-candidates.md) Decision 5)
can then tell which steps the model chose.

### 5. A table runs in shadow before it skips anything

A candidate that carries a replay table first runs in shadow. The model is
still called at every step, and the table's prediction is recorded beside the
step the model chose, without changing what runs. Shadow results are ordinary
evaluation results, so precision is measured on live runs rather than on the
logs the table came from. A proposal to let a table skip calls cites shadow
results that meet the bar in Decision 0. A verdict authority does not approve
skipping on log-replay numbers alone.

### 6. Replay is off unless an Agent's plan turns it on

Replay applies only to Agents whose active revision carries a replay table,
such as scheduled agents and workflow `AgentStep`s. Interactive sessions do not
replay unless their Agent's revision says so. A Session plan records the table
it ran with, as it records `candidate_ref`.

## Alternatives Rejected

### Learning the table inside a running Session

Rejected. A table learned at run time is not a durable fact, so a score cannot
point at it and a promotion cannot point back to it. It would also let a
session predict its own later steps, which the measurement deliberately
excludes.

### Matching on tool name or argument shape

Rejected. A replay has to send arguments, so a match below exact arguments
cannot be replayed without the model filling them in, which is a model call.
The `name` and `shape` rows of the measurement are upper bounds, not
replayable savings.

### Replaying the end of a turn

Rejected. The final reply states what the turn did. A replayed reply would
report work from another session as if this one had done it.

### Relying on prompt caching alone

Not rejected, but not a substitute. Prompt caching lowers the cost of a call
that is still made. Replay removes the call and its latency. Both can apply.

### Letting the model commit to a plan up front

Not decided here. A model that commits to a multi-step plan and then runs it
without being asked again is a different mechanism, with its own failure modes.
It needs its own measurement and its own ADR.

## Consequences

- `Provenance` and the conversation log's provenance labels gain a replayed
  variant. Readers that match on the two existing labels must handle a third.
- The candidate contract gains a replay-table edit kind, and the
  `EditableSurface` of an implementation that supports replay must declare it.
- The agent loop gains a step source that is not the gateway. It feeds
  `step_gate` with the same shape a provider reply produces.
- Shadow mode records a prediction per step as an evaluation result. This
  produces more evaluation data than a run without a table.
- An offline builder turns session logs into a table. Session logs keep tool
  arguments verbatim, so the builder must keep secrets out of a table, or
  refuse to record one that holds them.
- If no workload meets the bar in Decision 0, this ADR is rejected and none of
  the above is built.

## Open Questions

- Whether the state should include a digest of the workspace it ran against,
  so that a table cannot replay into a workspace that has changed.
- Whether the bar should count tokens saved rather than steps, since a step
  late in a long turn costs more than one early in a short turn.
- How replayed steps interact with context compaction, which may summarize away
  the steps a state is built from.

## References

- [ADR#0025: Agent Definition Data Ownership](./0025-agent-definition-data-ownership.md)
- [ADR#0031: Agent Implementation and Session Plan](./0031-agent-implementation-and-session-plan.md)
- [ADR#0072: Agents Improve by Running Recorded Candidates, Scored Blind, and Promoted Only Through Proposals](./0072-agents-improve-through-recorded-candidates.md)
- [Replay predictability experiment](../../experiments/replay-predictability/README.md)
- HarnessMinusMinus: A Technical Report on Efficient Agent Harnesses, arXiv 2610.32813
