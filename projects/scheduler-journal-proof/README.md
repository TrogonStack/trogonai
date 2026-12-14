# Scheduler journal implementation verification

The journal must preserve the original conditional append across a restart.
A receipt must agree with the retained batch, including its original event
envelopes and its actual terminal position. This project connects Lean
properties to compiler output from the existing Rust implementation.
The scheduler Decider remains unchanged.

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

[history.py](history.py) projects the original pure history inspector into
`Inspect.lean`. It retains the stream, head, ordering, guard lookup, envelope
comparison and indexed terminal-position checks. Positions are ordered
values and can have gaps. They are not replaced by dense prefix lengths.
Event equality includes the ID, type, content and headers.

[caller.py](caller.py) reads pinned rustc MIR for the async recovery caller.
This is a separate connection because Charon cannot currently translate
the coroutine body. Parsing the control-flow graph alone establishes no
recovery property. The generated obligations and their checked theorem
inventory determine the caller coverage of a successful receipt.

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

The inspector property also checks the observed stream head, stream
identity, strict position order and total matching-ID count. Its lookup
soundness premise is a library contract. The properties quantify over
arbitrary finite lists and payloads in the supported representation.

## Trusted boundary

| Boundary | What the result relies on |
| --- | --- |
| Rust compilation and projection | The pinned compiler, Charon and Python projection faithfully represent the supported source. This correspondence is trusted, not a machine-checked Rust refinement. |
| Serde JSON | The serializer and deserializer preserve the supported stored record representation. Their implementation and JSON byte grammar are not proved here. |
| Identifiers | Wrapper equality and ordering agree with the modeled values. Schedule rendering is faithful. Event-ID derivation is deterministic; unbounded collision freedom is not assumed. |
| Headers | Runtime maps have unique keys and canonical ordered entries. Header reconstruction preserves those entries when it succeeds. |
| Collections | Standard iterator, map, set membership and binary-search contracts hold. Any explicit contract parameters remain assumptions of the theorems. |
| Execution | Normal borrowing, allocation, dropping and compiler semantics hold. Inspector panic and bounds failures are non-success markers; they are not claimed to return a Rust error. |
| Storage | Reads return retained, consistent histories; guarded appends and journal CAS are atomic. The broker and adapter implementations are not proved here. |
| Lean | The kernel and declared standard foundations are trusted. The gate must reject unfinished proofs and additional domain axioms. |

The direct Aeneas backend cannot translate the generated Serde operations
or the async coroutine in this slice. The source-derived projection makes
that limitation explicit. A source fingerprint detects drift; it does not
prove the translator correct.

Successful-return properties do not establish termination, a timeout bound
or eventual recovery. Pending operations can remain pending indefinitely
unless the environment supplies a progress contract. A read-only recovery
claim concerns calls to the underlying append operation. It does not imply
that arbitrary readers have no effects or that concurrent writers stop.

Cluster failover, power-loss durability, production deployment and external
effects remain outside this proof. The [journal contract](../decider-store-contract/JOURNAL.md)
records the unresolved retention and administrative decisions.
