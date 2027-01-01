# Scheduler replay and resume verification

After removal and any finite suffix of later events on the same ordered stream,
a new resume must return `DecisionError::Terminal { state, reason: ScheduleTerminalReason::Removed }`
with the replayed state before the domain decision runs. A paused, incomplete schedule must still
emit one `trogonai.scheduler.schedules.v1.ScheduleResumed` event. For a
40-byte rendered schedule ID (`sch_<uuid>`), its protobuf payload must be
`0a 28` followed by the exact ID bytes.

## Run the checks

[Prepare the pinned tools](SETUP.md), then run from the repository root.

```sh
mise run verification:scheduler-proof
mise run verification:scheduler-proof --check
mise exec github:leanprover/lean4@4.35.0-rc4 -- python3 projects/scheduler-proof/test_evidence.py
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-scheduler-domain -p trogon-scheduler --lib)
```

The proof task extracts the Rust again, checks the theorems and runs the
negative controls. Use `--check` to check an existing local result for
freshness. Run the Python tests after a successful proof. Run the Rust
tests separately to exercise the command runtime and the outgoing message.

## How the proof connects to Rust

[extract.py](extract.py) uses Charon to read compiler output for the original
[resume Decider](../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs),
[terminal reason and event fold](../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/state.rs)
and [protobuf codec](../../rsworkspace/crates/scheduler/trogonai-scheduler-proto/src/codec.rs).
Cargo builds disposable copies of the domain crate with its defaults and
the scheduler protobuf crate with its defaults. Production code has
no verification hooks.

[llbc.py](llbc.py) interprets the relevant branches in Charon's structured
intermediate representation. [project.py](project.py) checks the stream ID
and passes a `TerminalCheck<ScheduleState>` to `ScheduleState::terminal_reason`.
For a removed schedule, admission moves the replayed state into the error
alongside the `ScheduleTerminalReason::Removed` tag.
Otherwise the projection passes the active state to
`ResumeSchedule::decide`, follows the generated event conversion, and reads
the type name and string field from the Buffa encoder. It specializes the
fold and decision for each known lifecycle state and each completion flag
(absent, false or true). Creation can be scheduled or paused. The ID stays symbolic.
A changed event, status or state inventory requires review.

Lean checks [Properties.lean](Properties.lean) against the resulting
`.evidence/Replay.lean`. Induction extends the finite transition table to
arbitrarily long finite histories. The table preserves lifecycle and
completion only. Other state fields can change.

| Given | When | Then | Lean theorem |
| --- | --- | --- | --- |
| Any known state | Replay removal and any finite suffix | Stay deleted and return the final lifecycle and completion flag with `Removed` | `removalPreventsResume` |
| Missing | Create enabled, pause, then request resume | Produce the exact type and payload | `pausedReplayWireBytes` |
| Disabled, completion absent or false | Request resume | Encode the ID as field 1 | `resumedWireBytes` |
| Disabled | Replay resume | Become enabled | `resumedIsEnabled` |
| Disabled | Replay completion, then request resume | Mark completed and reject resume | `completionMarksDisabledSchedule`, `completedRejectsResume` |
| Missing or enabled | Request resume | Reject as missing or already active | `missingRejectsResume`, `enabledRejectsResume` |

## What the result assumes

Lean checks the generated functions. The correspondence to Rust depends on
the pinned compiler, Charon, the Python evaluator and the projection. This
translation is trusted. Aeneas supplies the Charon distribution. Its Lean
backend cannot currently translate the original fold.

The domain extraction treats generic Decider calls as opaque. The evaluator
models [`terminal_reason`, `Active::try_new` and both `Deref` implementations](../../rsworkspace/crates/decider/trogon-decider-engine/src/decider_state.rs)
and the ordering in [`evaluate_decision`](../../rsworkspace/crates/decider/trogon-decider-engine/src/decision.rs).
The runner checks the whitespace-normalized Rust definitions against reviewed
hashes. A changed definition stops the proof for review. This source check
leaves the correspondence between generic dispatch and the model as an
assumption. Replay folds the entire history without running admission.

The input must be one ordered stream with known states and well-formed
events. The model assumes normal return, standard option and result behavior,
faithful cloning and accessors, and a single event from `Decision::event`.
It treats schedule ID formatting as the supplied 40 bytes and models Buffa's
`encode_to_vec` and `put_string_field` using standard protobuf framing for
that width. It omits allocation failures, destructor effects, malformed
messages, unknown enum values and the contents of unrelated fields.

The [Rust tests](../../rsworkspace/crates/scheduler/trogon-scheduler/src/mocks/tests.rs)
capture the actual `CommandExecution` append request. Creation returns
`terminal_reason: None`. Removal returns `Some(ScheduleTerminalReason::Removed)`,
and the next resume returns the same full state and reason without reaching
append. For a successful resume they check the
stream, position, type and bytes. They pass the captured batches through
the JetStream marshaller with a mock publisher and inspect the subject,
payload, event type, message ID and expected sequence. The test supplies
the sequence from the captured precondition. The runtime, subject resolution
and transport headers have no Lean proof. Storage acceptance, concurrent
writers, recovery and durable persistence are outside this check.

## Interpret failures and evidence

The controls change disposable Rust sources while keeping the properties
fixed. Removal preserves the completion flag. Bypassing admission alone
lets a removed schedule reach the command's completion check. The acceptance
control also limits that check to paused schedules, so a completed and
removed schedule emits a resume event. The runner requires a
failure at the intended theorem and a separate Lean witness for the changed
behavior. A compilation error cannot pass a control.

| Source change | Required counterexample |
| --- | --- |
| Bypass admission | A completed and removed schedule reports `AlreadyCompleted` with the command ID |
| Bypass admission and accept deleted | A completed and removed schedule emits resume |
| Revive on replay | Deleted followed by resume becomes enabled |
| Reject every resume | Disabled with completion false rejects as completed |
| Change the protobuf field | Disabled with completion absent encodes field 2 |

The [scripted product rehearsal](../verification-platform/integrations/candidate.py)
also exercises both deletion controls. The runner disables admission in a
disposable copy while Harness restores only `resume_schedule.rs`. The deletion
tests must still fail until the runner restores `state.rs`. The restored suite
must then pass.

`.evidence/result.json` records the Git revision, input hashes, tool identities,
assumptions, theorem inventory, controls and hashes of the generated artifacts.
Every listed theorem must be free of Lean axioms.

The runner fingerprints the disposable source files before extraction. It
checks the workspace manifest, lockfile, Rust toolchain, Cargo configuration,
Lean properties and files in the domain, protobuf, Decider and Decider engine crates,
including build scripts. It excludes `.git` and `target` directories.
After restoring the mutations, it compares the snapshot and the checkout
with the original fingerprints before publishing a result.

This check assumes a trusted local build environment. It cannot authenticate
an untrusted bundle or track arbitrary external inputs read by build scripts.
Regenerate evidence from reviewed sources before relying on it.
