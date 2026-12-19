# Scheduler journal implementation verification

The journal must preserve the original conditional append across a restart.
A receipt must agree with the retained batch, including its original event
envelopes and its actual terminal position. This project connects Lean
properties to compiler output from the existing Rust implementation.
The scheduler Decider remains unchanged.

The [direct Rust constructor lane](../scheduler-journal-rust-proof/README.md)
separately checks the unchanged journal constructor on an explicit bounded
event fixture. Its implementation evidence does not discharge the general
Rust-to-Lean projection correspondence or the codec and persistence premises
below.

The same project retains a factory-verification prototype that is blocked by
a discrepancy in the pinned verifier's copy modeling. It has no accepted
factory result and is not part of the required constructor CI lane.

## Run the gate

Prepare the [pinned verification tools](../scheduler-proof/SETUP.md), then
run from the repository root:

```sh
mise run verification:journal-source-proof
mise run verification:journal-source-proof --check
```

The normal run extracts the source and regenerates the Lean definitions.
The freshness check requires an existing local receipt. It does not
substitute for running the proof after a change.

The [journal protocol gate](../decider-store-contract/JOURNAL.md) separately
checks the abstract crash protocol and the Rust storage integration tests.
The [scheduler domain gate](../scheduler-proof/README.md) checks the
Decider and its outgoing protobuf representation.

## Source connection

[source.py](source.py) loads structured Charon compiler output.
[symbolic.py](symbolic.py), [project.py](project.py) and
[render.py](render.py) project the supported record constructors, event
mapping and codec branches into `Source.lean`. The persisted field names,
types and supported Serde attributes are checked against compiler metadata.
Unsupported fields, attributes, calls and control flow require review.
Stored DTO Serde implementations require compiler-retained derive provenance,
including their trait and method links to the derive tokens. Manual
implementations are rejected even when they carry a derive marker. The
compiler's attribution of derive expansions and Serde library semantics
remain trusted.
The header uniqueness projection requires a fresh set for each decoded
event and the expected insertion callback; additional set effects are
rejected. [event_clone.py](event_clone.py) checks the compiled `Event::clone`
field flow before treating vector cloning as envelope preservation.
Identifier and header-map clones remain named library contracts.
Every serialized event mapper must match the checked event encoding before
the renderer can substitute `encodeEvent`. Boolean negation requires a
concrete boolean; unsupported operand types are rejected.

[history.py](history.py) projects the original pure history inspector into
`Inspect.lean`. It retains the stream, head, ordering, guard lookup, envelope
comparison and indexed terminal-position checks. Positions are ordered
values and can have gaps. They are not replaced by dense prefix lengths.
Event equality includes the ID, type, content and headers.
Checked arithmetic is supported only for `usize` operands and retains the
compiler target's overflow and underflow guards. Other widths require review.

[caller.py](caller.py) reads pinned rustc MIR for the async recovery caller.
This is a separate connection because Charon cannot currently translate
the coroutine body. It follows assignments, saved coroutine fields,
conditional branches and the successful continuations of awaited results.
Pending continuations must preserve the modeled saved values and future
provenance before they can be treated as stuttering. Local record accessors,
request reconstruction and prepared-record equality are checked against
their compiled bodies. The generated definitions include the selected
recovery receiver and confirmation call.

[recovery.py](recovery.py) projects the existing generic `recover_append`
coroutine from a separate runtime-crate MIR extraction. It follows the
request checks, full reads, inspector calls, unchanged resend and second
read after append failure. Compiler-reported request layouts, enum tags,
captured values and suspension state are checked before producing
`Recovery.lean`. Unsupported operations require review.

[RecoveryProperties.lean](RecoveryProperties.lean) composes that projection
with the inspector and journal caller. The trace records calls on the
recovery receiver, so an append call on the read-only receiver remains
distinct from a call to the underlying event store.

[Properties.lean](Properties.lean) states properties over the generated
definitions. Its codec obligations distinguish the encoded payload from
the revision supplied by the KV API: revision is external metadata and is
not serialized. A successful round trip preserves preparation and
confirmation while using the supplied nonzero revision.

## Checked obligations

| Given | When | Then | Property |
| --- | --- | --- | --- |
| A valid prepared request, canonical headers, a nonzero KV revision and a receipt after the guard | Encoding succeeds and the serializer contract round trips | Decode returns the original preparation and confirmation with the supplied KV revision | `sourceByteCodecReturnsOriginalAtSuppliedRevision` |
| Any prepared request and receipt | Construct an entry with revision zero | Reject the entry | `entryConstructorRejectsZeroRevision` |
| An exact guard and a receipt at or before it | Construct an entry | Reject the receipt | `entryConstructorRejectsTerminalBeforeGuard` |
| A stored event with duplicate header names | Decode it | Reject the event | `sourceEventDecoderRejectsDuplicateHeaders` |
| Arbitrary retained envelopes and a sound position lookup | History inspection confirms a batch | Preserve every envelope, locate its original guard, and return the actual batch-end position | `sourceInspectorConfirmsExactBatchAtStoredPosition` |
| An arbitrary journal entry and external call outcomes | The recovery caller returns success | Validate command and schedule identities, preserve the prepared request, and match the recovered and confirmed receipts | `sourceRecoverCallerSuccessPreservesOriginal` |
| An entry already has a receipt | The recovery caller returns success | Select the read-only recovery receiver and return the same terminal position | `sourceConfirmedCallerUsesReadOnlyRecovery` |
| The read-only receiver receives an append request | Its append body returns | Return an error without calling the underlying append operation | `sourceReadOnlyWrapperNeverAppends` |
| The first full read confirms the retained original batch | Recovery returns | Return its terminal position without a resend | `sourceRecoveryInitialConfirmationStops` |
| The first inspection permits a resend, and append fails | Recovery continues | Read again and confirm only when the actual inspector finds the original batch | `sourceRecoveryResendErrorRechecks` |
| Sound position lookup and a backend contract validating successful append acknowledgements | Recovery returns success | Establish exact retained batch evidence from a read or the acknowledged append | `sourceRecoverySuccessHasEvidence` |
| The journal caller uses the source-projected recovery result, with sound position lookup (`FinderSound`) and valid successful append acknowledgements (`BackendReceiptValid`) | The caller returns success | Preserve command, schedule, original request and confirmation while carrying recovery evidence | `sourceComposedCallerSuccess` |
| A journal entry already contains a receipt, and position lookup is sound (`FinderSound`) | The composed caller returns success | Use retained history, preserve the receipt and make no underlying append call | `sourceComposedConfirmedRecoveryReadOnly` |

The inspector property also checks the observed stream head, stream
identity, strict position order and total matching-ID count. Its lookup
soundness premise is a library contract. The properties quantify over
arbitrary finite lists and payloads in the supported representation.

## Receipt and negative checks

The gate writes a local `.evidence/result.json` only after verification
succeeds. The receipt records source, dependency, tool and projector
fingerprints, generated artifact hashes, theorem dependencies and rejected
mutations. `verified_revision` records provenance. A commit that changes
only unrelated files does not itself change the semantic input identity.

Cargo configuration inherited from the extraction directory, its ancestors
and Cargo home enters the identity, including configuration outside the
repository. External locations are represented by opaque fingerprints.
Active Cargo configuration includes are unsupported and rejected. Changes
to inherited configuration inside the repository select verification;
configuration symlinks conservatively select the gate for any change. Effective
Cargo profile overrides and inherited `CARGO_BUILD_RUSTFLAGS` enter the identity.

After publishing the artifacts, the gate refreshes the input identity before
its final validation. A mismatch or validation failure removes the completed
receipt, so failed publication cannot leave a receipt claiming success.

Mutations run against disposable source copies with the properties fixed.
Controls restore the original Rust bytes, including line endings, before the
final input comparison.
A compiler failure is not evidence that a property caught a regression.
The control must reach extraction and then fail its intended projection
check or Lean obligation. Runtime controls alter the actual generic
coroutine's preflight, initial confirmation, resend guard and failure paths.
Both proof modules enter the required theorem and axiom inventories. Checker controls separately reject unfinished
proofs, undeclared axioms, missing obligations and stale artifacts.

`Source.lean` permits unused parameters left by specialization, so a
constant rejecting mutation reaches its acceptance theorem. Property
modules retain their unused-variable checks and warnings as errors.

CI requires the journal job through the existing Bazel result on both
execution paths. Relevant Rust, protobuf, proof, tool and workflow changes
select verification. Uncertain selection runs the gate. CI retains the
receipt and generated Lean modules; raw compiler output stays local.

Evidence assumes a trusted local build environment. It does not authenticate
an untrusted receipt or arbitrary external build-script inputs. Regenerate
from reviewed sources before relying on a supplied bundle.

## Trusted boundary

| Boundary | What the result relies on |
| --- | --- |
| Rust compilation and projection | The pinned compiler, Charon and Python projection faithfully represent the supported source. This correspondence is trusted, not a machine-checked Rust refinement. |
| Serde JSON | The serializer and deserializer preserve the supported stored record representation. Their implementation and JSON byte grammar are not proved here. |
| Identifiers | Opaque wrapper equality, ordering, clones and accessors agree with the modeled values. Schedule rendering is faithful. Event-ID derivation is deterministic; unbounded collision freedom is not assumed. |
| Headers | Runtime maps have unique keys and canonical ordered entries. Header clones and successful reconstruction preserve those entries. |
| Collections | Standard iterator, map, set membership and binary-search contracts hold. Any explicit contract parameters remain assumptions of the theorems. |
| Execution | Normal borrowing, allocation, dropping and compiler semantics hold. Inspector panic and bounds failures are non-success markers; they are not claimed to return a Rust error. |
| Storage | Reads return retained, consistent histories; guarded appends and journal CAS are atomic. The broker and adapter implementations are not proved here. |
| Lean | The kernel and the standard foundations `propext`, `Classical.choice` and `Quot.sound` are trusted. The gate rejects unfinished proofs and additional axioms. |

The standard `UInt8` order-package equality instance contributes
`Classical.choice` to the generated `sourceEventEq` definition before any
theorem proof. We permit that standard mathematical foundation and retain
the original comparator and representation. The receipt records each
theorem's exact dependencies. Custom journal assumptions cannot be
introduced as axioms to satisfy a property.

The direct Aeneas backend cannot translate the generated Serde operations
or the async coroutine in this slice. The source-derived projection makes
that limitation explicit. A source fingerprint detects drift; it does not
prove the translator correct.

Successful-return properties do not establish termination, a timeout bound
or eventual recovery. Pending operations can remain pending indefinitely
unless the environment supplies a progress contract. A read-only recovery
claim concerns calls to the underlying append operation. It does not imply
that arbitrary readers have no effects or that concurrent writers stop.
Error-mapping callbacks, destructors and unwinding remain outside the
caller's successful-trace property. The read-only append-body check is
separate from that property.

The journal caller's external recovery result is now connected to the
source-projected generic coroutine in the composition properties. Its reads
and appends remain external operations. Rust returns a successful append
acknowledgement directly; it does not independently inspect that reply.
Accordingly, the append-success evidence branch requires an explicit backend
receipt-validity contract. Read-confirmed branches use the actual inspector
and its position-lookup contract. A failed append cannot be promoted to
confirmation without the second retained-history check.

These properties cover successful finite traces and safety of the supported
control flow. Generic display, identifier hashing/equality and collection
operations are interpreted through stable value contracts; arbitrary custom
side effects and interior-mutating identifiers remain outside the projection.
These properties do not prove arbitrary backend replies trustworthy or
preserve Rust error categories, which are collapsed to a non-success marker
in this projection. Journal confirmation and canonical CAS selection remain
external to the composed proof. Full scheduler composition still relies on
the separate protocol specifications, storage contracts and Rust tests.

Cluster failover, power-loss durability, production deployment and external
effects remain outside this proof. The [journal contract](../decider-store-contract/JOURNAL.md)
records the unresolved retention and administrative decisions.
