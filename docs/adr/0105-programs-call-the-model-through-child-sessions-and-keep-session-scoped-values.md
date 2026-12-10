---
number: "0105"
slug: programs-call-the-model-through-child-sessions-and-keep-session-scoped-values
status: draft
date: 2026-12-08
---

# ADR#0105: A Code-Mode Program Calls the Model Only Through a Child Session, and Keeps Values Only Within Its Own Session

## Context

`mcp_run_script` lets the model write a short program instead of making each
call itself. `trogonai-harness-script-djs` runs it, and `script_run` in
`trogonai-harness-agent` admits each call the program asks for through the
turn's own dispatcher, so the same permission gate, output ceiling and read
tracker apply. A call that needs a person's approval goes to the turn's
approver, one question at a time, as the model's own call would; only a turn
with no approver refuses it back to the program. The program's result is all
the model sees.

Two limits shape what a program can do today:

- **A program cannot ask the model anything.** Its host functions are
  `__callTool`, `__writeConsole`, `__listServers`, `__searchTools` and
  `__describeTool`. Delegation to a model goes through
  `trogonai-harness-subagent`, which the model reaches as a tool and a program
  does not reach at all.
- **A program keeps nothing.** Every run starts from one snapshot, and nothing
  a program defines survives into the next run. The conversation so far is not
  something a program can read.

"Harness as a Language: A Minimalist Agent Framework With Maximal
Expressivity" (Li, Liu, Vukelic et al., MIT CSAIL) removes both limits. Its
framework, JAZ, has one primitive, `invoke`: the model writes code, the code
may call `invoke` recursively, and every input and the interaction history are
variables in the code environment. The paper reports that this, with prompting
alone, outperforms Letta/MemGPT on the recall-heavy portion of StuLife and
matches ACE on AppWorld, each at a fraction of the cost. Long-term memory and
self-improvement come from what the model writes into variables, not from a
separate system.

The paper's numbers are its own, on its own workloads. Under
[ADR#0103](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
and [ADR#0104](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
they are a reason to measure here, not a reason to build.

The mechanism also runs into four rules this platform already holds:

- **Every model call passes the gates a turn's call passes.** A recursive
  `invoke` inside a program is a model call nested in a tool call. If the
  script engine called a provider directly, it would bypass admission, child
  limits, budgets, policy bindings and usage settlement.
- **An agent changes only through a recorded candidate.**
  [ADR#0072](./0072-agents-improve-through-recorded-candidates.md) settles
  that change is recorded, scored blind and promoted through a proposal. JAZ's
  self-improvement writes state while it runs. State that outlives its Session
  would change what the Agent does without a candidate.
- **The improver does not see the yardstick.** If history is data a program
  can read, the program can read anything the history holds, including what
  text policy kept out of the model's context.
- **A restart does not repeat work.** The script journal records each request
  a program made and the answer it got, so a rerun answers from the record. A
  model answer that is not recorded would be asked again, and could differ.

## Decision

### 0. Nothing here is built before the measurement says it pays

This ADR stays a draft until
[`experiments/harness-benchmarks/invoke-recursion`](../../experiments/harness-benchmarks/invoke-recursion/README.md)
has compared, on a named workload, today's
setup (`mcp_run_script` beside the subagent tool) with a program that can call
`invoke` and keep values, and its results are written into this ADR. The bar
for acceptance is a pass rate no lower than the baseline, with at least 30%
fewer billed tokens per task, on a workload whose tasks need recall beyond one
context window. A workload that does not meet the bar does not get this,
whatever another workload shows.

The experiment may run the prototype outside the shipped harness. Nothing it
adds is a shipped host function until this ADR is accepted.

#### Measured so far

| Workload | Date | Pairs | Pass rate (baseline → invoke) | Billed tokens | Meets the bar |
| --- | --- | ---: | --- | --- | --- |
| Shipping logbook, 60 days, 2k budget | 2026-12-09 | 18 | 83% → 94% | 5% more | No |

On the logbook the model never called `invoke`; the gain in pass rate came
from `store` alone, on the questions that need the heaviest shipment. Tokens
are set by the per-turn context, about 140 calls of 2.6k each in both arms,
so this workload cannot show a 30% saving whatever the program does. It does
not get this. The ADR stays a draft until a workload with large question-time
work is measured, or it is rejected. Runs and method:
[the experiment's results](../../experiments/harness-benchmarks/invoke-recursion/README.md#results).

### 1. `invoke` creates a child session; the script engine never calls a provider

A program calls the model with `invoke(prompt, inputs, options)`. The call is
a `ScriptRequest` like a tool call. `script_run` answers it by asking the
subagent manager to create a child session, exactly as the subagent tool would,
and waiting for that child's outcome. The child's final reply, or the typed
value it returns, is the value `invoke` resolves to.

The script engine names no provider and holds no credential. Everything a
child is subject to applies: admission, `child_limit`, isolation and
`ChildAccess`, budgets, egress, policy bindings and usage. A child gets no more
access than the turn that runs the program, and never more than it would get
from the subagent tool.

Recursion is a child that runs a program that calls `invoke`. Depth and fan-out
are the subagent tree's own limits; this ADR adds none of its own and loosens
none. `Promise.all` over `invoke` calls holds them open together, as it does
for tool calls, within those limits.

### 2. An `invoke` that needs a person is asked as a program's tool call is

A child whose creation needs a person's approval goes to the turn's approver,
as a program's tool call does today (`script_run`): rules and grants first,
then whoever the mode asks, one question at a time. A turn with no approver,
such as a scheduled or workflow run, refuses it back to the program. Either
way, a refusal is a value the program can act on, and the line of calls the
model sees names it.

Nothing here lets a program's `invoke` skip a question that the subagent tool
would have to ask, or answer one itself.

### 3. The journal records an `invoke` answer, and a rerun does not ask again

The script journal records each `invoke` request and the child session it
started, with that child's outcome once it ends. A rerun after a restart
answers a recorded request from the record, or reattaches to the child when it
has not ended. It never starts a second child for the same request. The first
request that differs from the record runs live, as with tool calls today.

The child's own model calls are recorded in the child's session, not
duplicated in the parent's. Usage settles against the child and is attributed
to the turn whose program started it.

### 4. Values a program keeps belong to its Session and end with it

A Session gains a value store that programs in that Session can read and
write, by name. A value written by one program is there for the next program
in the same Session. Nothing else reads it:

- It never crosses into another Session, an Agent revision, or a library,
  and a fork is no exception. A fork is a new, independent Session, so it
  starts with an empty store, as it would if the store did not exist. What a
  program in the forked Session needs from before the fork, it reads from the
  history it was shown (Decision 5), which the fork does carry.
- It is written to the session stream as recorded content (`ClaimCheck
  content_ref`, pinned by digest), so what a program could read at a given
  point is answered by folding the stream, not by reading a mutable row.
- Its size is capped per Session. A write past the cap is refused to the
  program.
- Values pass the same secret check as any other recorded content. A value
  that holds a secret is refused, not stored.

Something a program learned reaches a later Session only by becoming part of
a `Candidate` ([ADR#0072](./0072-agents-improve-through-recorded-candidates.md)
Decision 1) and passing through a proposal. This ADR adds no edit kind for it;
one would need its own decision.

### 5. A program reads the history the model was shown, and nothing more

A program can read its Session's conversation as a paged, read-only value.
It holds exactly the text that reached the model, after
`trogonai-harness-text` decided how it would, at the time it did. That includes
turns that compaction has since summarized, which is what lets a program
recall past one context window.

It never holds what the model was not shown: withheld content, rubric or
evaluation material, a child's internals beyond the outcome its parent was
given, or another Session's history. A Session under evaluation reads no more
of its history through a program than it was shown directly.

### 6. The record shows which steps a program asked for

The parent's step journal shows an `invoke` as a request the program made,
naming the child session. The child's log shows its creator as that program
call. A judge reading a run
([ADR#0072](./0072-agents-improve-through-recorded-candidates.md) Decision 5)
can tell a child the model asked for directly from one a program started, and
follow either down the tree.

### 7. It is off unless an Agent's revision turns it on

`invoke` and the value store are available only to Agents whose active
revision turns them on. Interactive sessions do not get them by default. A
Session plan records whether they were on, as it records `candidate_ref`. The
model-facing description of `mcp_run_script` teaches `invoke` and the value
store only when they are on.

## Alternatives Rejected

### A provider call inside the script engine

Rejected. It would be the cheapest to build and would bypass every gate,
budget and record a child session already carries. The script engine would
also have to hold a credential.

### Values that outlive the Session

Rejected. A store shared across Sessions is memory that changes what an Agent
does without a candidate, a score or a proposal. That is what
[ADR#0072](./0072-agents-improve-through-recorded-candidates.md) rules out.

### Giving a program the raw journal

Rejected. The journal holds tool arguments verbatim, approvals and material
text policy kept out of the context. A program would see more than the model
does.

### Leaving delegation as a tool only

Not rejected, and the baseline Decision 0 measures against. If the experiment
does not meet the bar, it stays the only way.

### Removing the harness, as the paper does

Rejected. The paper's minimal harness has no gates, tenants or provenance.
What this ADR takes from it is that delegation and context can be
programmable, not that the harness can go.

## Consequences

- `trogonai-harness-script-djs` and the QuickJS component gain `invoke` and
  the value store as host functions, behind one shared contract suite, as the
  existing host functions are.
- `script_run` depends on the subagent manager to answer `invoke`, through a
  trait in the host capabilities so the script crates still name no subagent
  type.
- The script journal gains a recorded `invoke` request and outcome, which is a
  format change under the session's documented codecs.
- The session stream gains value-store events and a history view; both need
  fixtures and round-trip tests.
- Each `invoke` is a child session, so a program that fans out produces many
  children. The subagent tree's limits are what bound how many children a
  program creates and how deep they go. The host budget
  ([ADR#0102](./0102-one-host-budget-admits-builds-and-agent-commands.md))
  bounds only the builds and tests those children run, not their creation or
  their model calls.
- If no workload meets the bar in Decision 0, this ADR is rejected and none of
  the above is built.

## Open Questions

- Whether `invoke` should resolve to a child's typed output only, so a program
  never parses free text.
- Whether a child created by `invoke` may itself be given the value store of
  its parent, read-only, or starts empty.
- How the value store interacts with
  [ADR#0101](./0101-shared-context-is-checked-before-a-turn-finishes.md)
  when another session's change is what a stored value was computed from.
- Whether the history view should include tool results in full, or only as
  they were cut by the turn's output ceiling.

## References

- [Invoke recursion experiment](../../experiments/harness-benchmarks/invoke-recursion/README.md)
- [ADR#0031: Agent Implementation and Session Plan](./0031-agent-implementation-and-session-plan.md)
- [ADR#0072: Agents Improve by Running Recorded Candidates, Scored Blind, and Promoted Only Through Proposals](./0072-agents-improve-through-recorded-candidates.md)
- [ADR#0101: Shared Context Is Checked Before a Turn Finishes, and Its Effects Wait for the Check](./0101-shared-context-is-checked-before-a-turn-finishes.md)
- [ADR#0102: One Host Budget Admits Every Build and Test an Agent Runs](./0102-one-host-budget-admits-builds-and-agent-commands.md)
- [ADR#0103: Model Differences Live in Data Profiles, and Guidance Stays Shared Unless a Measurement Says Otherwise](./0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
- [ADR#0104: A Recorded Step Replaces a Model Call Only as a Measured Candidate, and Passes Every Gate a Chosen Call Does](./0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
- Harness as a Language: A Minimalist Agent Framework With Maximal Expressivity, Li, Liu, Vukelic et al., MIT CSAIL; source at <https://github.com/jaz-lang/jaz>
