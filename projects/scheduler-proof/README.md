# Prove scheduler deletion and resume

A removed schedule stays deleted through every finite sequence of subsequent
lifecycle events on the same retained stream. A paused schedule can still
resume when its completion flag is absent or false.

The production [event fold](../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/state.rs)
and [resume Decider](../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs)
call [the same Rust rules](../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/lifecycle.rs)
that Charon extracts. Aeneas translates those rules to Lean.
[Properties.lean](Properties.lean) imports the translation and proves the
claims against it. The extraction unit has no dependencies or Cargo features.

## Run the checks

From the repository root, prepare the [pinned tools](SETUP.md) once. Then run

```sh
mise run verification:scheduler-proof
mise run verification:scheduler-proof --check
mise exec github:leanprover/lean4@4.35.0-rc4 -- python3 projects/scheduler-proof/test_evidence.py
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-scheduler-domain)
```

The first command performs a fresh extraction, checks the proofs and runs
the controls. The second checks whether the local result still matches the
checkout and tools. The Python tests use copies of the result to check that
stale or incomplete evidence is rejected. The Rust tests exercise the protobuf adapters and
Given/When/Then behavior through the production Decider.

## Read the claims

| Given | When | Then | Lean theorem |
| --- | --- | --- | --- |
| Any known lifecycle state | Replay removal and any finite suffix | Deleted | `deletionSurvivesReplay` |
| Removal followed by any finite suffix | Request resume with any completion flag | Reject as deleted | `removalPreventsResume` |
| Deleted, with any completion flag | Request resume | Reject as deleted | `deletedRejectsResume` |
| Missing | Replay enabled creation and pause | Disabled | `pausedIsReachable` |
| Disabled, completion absent or false | Request resume | Emit the resume decision | `incompleteCanResume` |
| Disabled | Replay resume | Enabled | `resumedIsEnabled` |
| Disabled, completed | Request resume | Reject as completed | `completedRejectsResume` |
| Missing or enabled | Request resume | Reject as missing or already active | `missingRejectsResume`, `enabledRejectsResume` |

The induction uses two facts. Removal enters Deleted from every state, and
every event preserves Deleted. It covers repeated creation, occurrence
events and completion. Only the lifecycle value is invariant. Other fields
can change. The successful trace prevents a policy that rejects every resume
from satisfying the intended behavior.

## Interpret a failure

The runner changes one Rust branch at a time in a temporary copy, holding
the theorem file fixed. Each variant must translate and compile, fail in
the expected theorem, and pass an independent Lean check of the violating
input and output.

| Broken rule | Confirmed counterexample |
| --- | --- |
| Accept resume after deletion | Deleted with no completion flag emits resume |
| Revive on replay | Deleted followed by Resumed becomes Enabled |
| Reject every resume | Disabled with completion false rejects as completed |

A tool failure or a failed proof by itself supplies no counterexample. When
a legitimate Rust edit changes a mutation site, review the control in
[verify.py](verify.py) and preserve its intended behavior.

## Inspect the evidence

The local `.evidence/result.json` records the Git base, hashes of actual
working files, tool identities, assumptions, theorem names, transitive axioms
and confirmed counterexamples. The directory also contains the Charon IR,
generated Lean and checker diagnostics. Only Lean's propositional
extensionality, quotient soundness and classical choice are allowed. A missing
theorem, extra axiom or failed control prevents a fresh result.

Rerun the proof after an input changes. The freshness check compares local
files and hashes. It cannot authenticate an untrusted bundle. Regenerate
evidence from reviewed sources and trusted tools before relying on it.

## Where the proof stops

The proof assumes a single retained, ordered stream, correct mapping of wire
values and event payloads, and faithful extraction and checking. It covers
the lifecycle transition and resume decision. It leaves protobuf validation,
schedule IDs, pending occurrences, snapshots, storage, conditional append,
concurrency and transport outside the theorem.

In particular, two writers could read the same paused state. One removes the
schedule and the other attempts a stale resume. A fold can still show Deleted
even if the store accepted both events. Establishing whether the second
append is refused requires separate evidence about the runtime and store.
