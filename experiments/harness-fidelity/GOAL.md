# Prove that one WebAssembly harness can serve different agents

**Goal.** Run ordinary TrogonAI, a Pi-style agent, a FreeHand-style agent
and a new combination on the same production turn loop, entirely in
WebAssembly (WASM). Show which behaviors they share and which choices
explain their differences. Use the same versioned contracts to declare
each agent, admit its session and verify what ran. Add the mixed agent by
recombining existing components and policies. Keep the production loop
and host unchanged and free of agent-name branches.

**Status.** The [configuration trial](wasm/plan-results.md) adds a fifth
agent from an external registration without rebuilding. Both the
[edit and restart](wasm/results.md) and [protocol replay](wasm/replay-results.md)
now use the same WASM code to admit a typed plan. The replay covers 51
recorded Pi and FreeHand scenarios with paired OpenAI Responses inputs.
[Persistent registration](wasm/registry-results.md) now uses protected
JetStream history and the production plan checks inside WASM. The
[extended trials](wasm/extended-results.md) separate independent launches
from paired requests and exercise local policy withdrawal, live inference
and recovery. The independent comparison reproduced all 51 answers and
workspaces. Every scenario differed in at least one request. Other
protocols and distributed policy integration remain open. The
[native style comparison](../../docs/architecture/harness/styles.md) and
[recorded CLI trials](live/results.md) supply reference observations.
They establish no WASM pass rate.

## What WASM-only means

All executable behavior under test must run in WASM components. This
includes configuration interpretation, the agent loop, prompt assembly,
provider adapter and scripted provider, tool selection and execution,
hooks, policy decisions, compaction, journal and recovery logic, and the
checks that decide whether the task succeeded.

Only the generic WASM runtime and its I/O bindings may run outside WASM
during execution. The runtime can load components, link imports and enforce
capability limits. It may provide primitive I/O such as clocks and bounded
storage. It must run unchanged across agents. It cannot choose a prompt,
apply an edit, interpret a command, decide a task verdict or reconstruct
conversation history on a guest's behalf.

- A Bash-compatible tool must execute the command and its utilities in
  WASM. Spawning host Bash, delegating to a native service or returning a
  canned tool result fails the proof. An unsupported command stays visible
  as a gap. The same rule applies to verification commands.
- Refuse a missing or incompatible component, binding or grant before the
  affected operation. Native fallback is forbidden. A native agent with
  only its tools compiled to WASM also fails.
- Keep pinned upstream agents outside the run. Their recorded traces are
  comparison data. Build tools and passive observers may inspect artifacts
  and results, but cannot supply any candidate behavior.

## What must vary and what must stay shared

| WASM composition | Behavior to demonstrate |
| --- | --- |
| Ordinary TrogonAI | Establish the default tool set, guidance, permissions, budgets, verification and recovery as the regression baseline. |
| Pi | Offer `read`, `bash`, `edit` and `write`. Put guidance in the system prompt, validate a batch against one snapshot, and summarize older history. |
| FreeHand | Offer only `bash`. Put guidance in the first user message, retain both ends of long output, and adopt or reject transcript edits between model calls. |
| Mixed agent | Combine Pi file tools and batch editing, FreeHand command presentation and transcript management, and TrogonAI permissions and completion checks. |

Reuse the same model-call and dispatch loop, capability enforcement,
session lifecycle, event semantics and replay rules. Keep choices in the
composition and its typed settings. Different tool interfaces may lead to
different actions. The same authorized operation must retain its identity
and effect across presentations. A tool name or description cannot grant
authority.

## What the contracts must prove

Use [Trogon Proto](../../proto/buf.yaml) for shared types and options,
including identity and errors. TrogonAI owns the agent and session messages.
[WIT](../../rsworkspace/wit/README.md) defines the callable interfaces
between WASM components and their available capabilities.

1. Bind an [agent configuration](../../proto/trogonai/agents/agents/v1alpha1/agent.proto)
   to an exact implementation and typed settings. Preserve the revision
   and link it to the actual component artifacts. Keep live grants and
   credentials separate.
1. Verify the [session execution plan](../../proto/trogonai/session/plans/v1alpha1/session_execution_plan.proto)
   before starting work. Match its effective settings and dependencies to
   the instantiated components and WIT bindings. Reject an unknown settings
   contract, changed artifact or incompatible import before any model call
   or tool effect.
1. Correlate provider requests, [tool outcomes](../../proto/trogonai/session/sessions/v1alpha1/tool_call_completed.proto)
   and [file changes](../../proto/trogonai/session/sessions/v1alpha1/file_changed.proto)
   with the session and turn. Distinguish captured command output from the
   text returned to the model. Check the resulting workspace independently.
1. Reopen the same session in a fresh WASM instance. Verify the pinned
   revision and recorded effects, recheck current grants, and continue
   without repeating an edit or silently substituting a component.

Record any missing contract or binding as a gap. A valid Protobuf message,
a WIT declaration or a successful component build alone cannot prove this
path ran.

## Demonstration with an edit and a restart

Start each run with identical UTF-8 bytes, LF line endings and a final
newline in `app.conf`.

```ini
# Keep this comment
port=3000
debug=true
```

Ask each agent to change the port to 8080, turn debugging off, preserve
the comment and verify the result. Require exactly `port=8080` and
`debug=false` in place of the original lines. No other workspace bytes
may change. Restart, ask what changed, and verify that no further write
occurred. Collect the request after each tool call as well as the first.

Run each variation against its own baseline before combining changes.

| Change only | Required observation |
| --- | --- |
| Bash presentation | The schema, argument handling and rendered result follow the selected behavior. File tools, approval targets and grants stay fixed. |
| Guidance placement | A marker moves to the intended message and appears exactly once in the retained conversation after resume. |
| Transcript validity | An admissible edit reaches the next model call. A rejected edit restores the last accepted history without repeating tool work. |
| Permission to mutate the workspace | In the denied run, both file tools and shell commands leave the workspace unchanged. Record the refusal. |
| Completion check | Replay the same premature success claim with the edit missing. Enabling the check must prevent success. In a positive control, the correct file passes. |
| Required component availability | Removing the selected tool or provider produces a visible failure with no substitute execution. |

Follow the [measurement rules](../README.md#measurements). Pin the starting
state, model capabilities, provider script, grants and limits except for
the variable under test. Record necessary differences between scripts for
different tool sets. Repeat paired trials in alternating order with fresh
state. Keep failed attempts. Save the source revision, artifact digests,
runtime version, actual imports and bindings, invocation trace, settings,
timing, concurrency, workspace diff and stop reason. Keep raw captures private.

## When the goal is met

Every run must first establish WASM-only execution from the loaded artifacts,
resolved imports and observed calls. Any native substitution disqualifies
the run. An unobserved execution path remains unverified.

Report separate verdicts. A pass in one cannot compensate for a gap in another.

- **Fidelity.** For each pinned upstream style and provider protocol,
  require 100% [strict matches](comparator/README.md) across the frozen
  [case inventory](cases/README.md), including every critical case. Compare
  requests, effects, recovery and stopping. Missing, unstable, disqualified
  or intentionally different cases stay in the denominator and earn no
  match. Report controlled and default inputs separately.
- **Composability.** Every controlled change has its predicted effect and
  preserves the stated invariants. The mixed agent passes the task and
  negative tests. The ordinary WASM baseline still passes unchanged.
- **Interoperability.** Each composition runs from an admitted plan through
  actual component calls to verifiable events and restart. Invalid plans
  and missing capabilities fail as specified.

Produce a side-by-side report for the same task. For each behavior, name
the shared component, the choice that varies, the expected difference and
the first observed difference in the trace. Link each verdict to its
evidence. The mixed agent has its own acceptance criteria because it has
no upstream equivalent.
