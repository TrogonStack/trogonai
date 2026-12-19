# Direct Rust journal verification

This experimental lane runs Kani on the existing `WakeupJournalEntry::new`
with its production types. It checks rejection, acceptance and preservation
for the constructor harness's declared bounded inputs. The production source
stays unchanged. Python installs pinned tools, copies sources, invokes
verification and validates results; it does not project Rust behavior into
another semantic model.

The additional `PreparedWakeup::from_request` prototype in [factory.rs](factory.rs)
is blocked. Factory runs with the pinned official backend fail event-type
preservation, while native replay of the reported input succeeds. A smaller
reproduction involving `Vec` cloning, strings and an empty header map also
produces inconsistent results in the pinned verifier. Changing the MIR setting or disabling the
dereference cache did not resolve it.

Upstream reports describe both false failures and false successes in this
version's copy modeling:
[conditional array copying](https://github.com/model-checking/kani/issues/5065),
[symbolic multi-byte copying](https://github.com/model-checking/kani/issues/4904)
and the related [CBMC report](https://github.com/diffblue/cbmc/issues/9237).
We do not know whether those reports fully explain the factory counterexample.
A passing workaround alone would not establish a sound proof.

There is no accepted factory result. The prototype remains outside required
CI until the backend is qualified and the complete unchanged-source baseline
and intended source mutations pass. Existing constructor evidence remains
conditional on its trusted translation and library models; the reachability
of these defects in that separate slice still needs assessment.

## Run

From the repository root:

```sh
mise exec -- python3 projects/scheduler-journal-rust-proof/setup.py
mise run verification:journal-rust-proof
```

Setup supports the pinned native macOS ARM64 and Linux x86_64 bundles in
[toolchain.json](toolchain.json). It verifies the official archive SHA256,
installed archive files, driver version, matching nightly compiler and the
bundle's compiler link. To reuse an installation, set `KANI_BUNDLE` to its
bundle directory and `KANI_ARCHIVE` to the original matching archive, then run
setup with `--check`. Both are local tool paths and never enter the receipt.

The runner copies repository Rust/protobuf inputs into a disposable snapshot,
appends the reviewed harness mechanically to the original record module,
and calls the unchanged method. Where mbx is available, a normal managed
Cargo check prepares its default target. CI otherwise uses Cargo's default
temporary snapshot target. No custom target directory is selected.
Kani's Cargo interface does not expose `--locked`; preparation uses it, and
any change to the copied lockfile aborts receipt publication.

## Constructor properties

| Given | When | Then |
| --- | --- | --- |
| Any selected preparation and receipt | Construct with revision zero | Reject |
| An At guard and receipt at or before it | Construct with any revision | Reject |
| A nonzero revision and receipt after the At guard, when both exist | Construct | Accept and preserve the original preparation, revision and receipt |

Revisions range over all `u64` values subject to each harness's preconditions.
Positions range over all nonzero `u64` values. Guards cover `NoStream` and
`At`; receipts cover `None` and `Some`. Command, schedule and event UUIDs
range over all 128-bit values.

The heap shape is exactly one real event, the fixed five-byte type `event`,
exactly one arbitrary content byte and an empty real header map. Private-field
construction includes preparations with independently chosen event IDs that
the public factory would reject. It also includes every factory-valid
preparation of this exact shape. The constructor harness does not verify the factory or event-ID
derivation. The blocked factory prototype executes the factory and event-ID derivation directly.

The verifier uses global unwinding bound 2 and `memcmp.0:6` for the fixed
five-byte comparison, through `--cbmc-args --unwind 2 --unwindset memcmp.0:6`.
Unwinding, safety, assertion reachability and unsupported-feature checks
remain enabled. Passing unwinding assertions establish that these bounds are
sufficient for the selected inputs, rather than silently truncating paths.
The primitive-only unbounded vector feature does not cover `Vec<Event>`.

## Intended factory properties, currently unverified

The prototype factory harness calls the original `PreparedWakeup::from_request` and the
original `CommandId::event_id`. Event IDs are derived by the production UUIDv5
implementation. No replacement hash, precomputed ID table or assumed
event-ID contract stands in for that call.

| Given | When | Then |
| --- | --- | --- |
| An empty batch and an exact guard | Prepare | Reject |
| A nonempty, otherwise valid batch with `Any` or `StreamExists` | Prepare | Reject |
| An exact guard and an event whose ID differs from the command-derived ID | Prepare | Reject |
| An exact guard and an event with an empty type | Prepare | Reject |
| A nonempty batch with an exact guard, correct IDs and nonempty types | Prepare | Accept and preserve command, schedule, guard and every event field |
| Any declared batch shape with independently valid or invalid event IDs and types, under any declared guard | Prepare | Accept exactly when the batch is nonempty, the guard is exact and every event has its derived ID and a nonempty type |

Factory batches contain zero, one or two events. Nonempty event types use the
fixed five-byte string `event`; each payload contains one arbitrary byte,
and headers are empty. Invalid event families can place the fault at either
event index. The two-event case exercises the production index-dependent ID
check beyond the first event. Fixed-size classification cases cover zero, one and two events and combine
invalid conditions. Their union is the declared bounded domain. Separate
one-event and two-event preservation cases inspect every returned field
when the actual factory returns `Ok`. Each requires a satisfiable acceptance
cover. The mandatory classification assertions independently establish that
every valid input in this domain returns `Ok`; both obligations must pass. Command and schedule UUIDs range over all
128-bit values; `At` positions range over all nonzero `u64` values.

The input shapes are built by the reviewed harness. Allocation layouts and
collection capacities are not independently quantified. This does not establish behavior for arbitrary
batch lengths, variable-length strings or payloads, or nonempty headers.
Executing UUIDv5 establishes the factory's checks relative to that actual
derivation for these inputs. It does not establish UUIDv5 conformance or
collision freedom.

The prototype factory runner uses global unwind bound 3, `memcmp.0:17` and a bound of
17 for the production SHA1 implementation's 16-word processing loop.
It discovers that loop's actual identifier from the pinned compiler's
generated binary and CBMC's loop metadata, checking the expected function
and dependency source. It also identifies the header-map clone and node-link
loops in the pinned standard library and checks them at bound 1 for the
empty-header input family. Passing their unwind assertions establishes that
extra iterations were unnecessary; the loop bodies are not replaced or
assumed correct. A missing or ambiguous match fails verification.
Platform-specific symbol hashes are not hardcoded.

The prototype analysis adds `-Zmir-opt-level=2` and uses CBMC's
repeated-dereference cache. Neither setting is qualified here as a remedy
for the observed copy-modeling discrepancy.
The prototype receipt schema records these settings and separate hashes of the Kani user
`RUSTFLAGS` and the encoded flags supplied in its environment. Pinned Kani
reads the user flags and constructs its own encoded compiler arguments;
the environment hash does not describe those complete generated arguments.
These diagnostic settings retain the declared input shapes and enabled checks;
they do not resolve the backend soundness obligation.

These loop bounds do not increase the declared batch or payload shapes.
Safety, unwind and unsupported-feature checks remain enabled. Backend
qualification is required before a successful baseline and intended mutation
failures can be accepted. The current factory entry point rejects proof
publication and clears any prior factory receipt while qualification is blocked.

The intended factory claim ends at observations of its returned value. After capturing
those observations, the harness retains caller-owned inputs and outputs with
`std::mem::forget`. It checks the captured admission decision and, in the
preservation cases, every declared returned field. The original factory body,
its clones and its internal temporaries still execute.

Caller-owned destruction, resource cleanup and leak freedom are separate,
unproved obligations. The proposed return-value properties do not establish them.
The existing constructor harness retains its own declared scope.

## Acceptance and evidence

Baseline verification requires the exact named harness inventory, every target
assertion successful and every cover satisfied. Compiler-generated bounds
assertions are checked separately against the reviewed source-relative sites
and compiled macro span. Every bounds assertion must succeed; its failure
cannot satisfy an intended source-mutation failure. Covers witness satisfiable
preconditions and an actual accepted nonempty return. Both readable
[revision](mutations/revision.patch) and [payload](mutations/payload.patch)
patches alter the actual constructor in the disposable snapshot while keeping
the properties fixed. The revision patch must fail zero-revision rejection
and acceptance; the payload patch must fail byte preservation. Compiler,
solver, missing-result, unsupported-feature or unwinding failures cannot
stand in for those intended assertion failures.

The retained factory source controls bypass the empty-batch, exact-guard, event-ID and
nonempty-type checks individually. Another changes the batch/guard OR to XOR:
the isolated rejection families still hold, but the combined-input
classification must fail. A payload mutation must fail preservation. The
prototype validator checks the complete baseline harness inventory. Its
planned mutation runs select the harnesses whose stated assertions must fail
and require exactly those failures, their covers and all enabled safety checks.
Unchanged baseline properties would not be rerun on every mutant. An unrelated
failure cannot satisfy a control. The complete factory baseline and mutation
sequence have not passed; backend qualification blocks their acceptance.

A complete constructor run atomically writes `.evidence/result.json`, containing source,
harness, input-set, tool archive and mutation identities, explicit bounds,
and validated outcomes. The runner removes an old receipt before starting;
a failed run leaves no success receipt. It checks snapshot/checkout identity
before publication. This receipt describes a local run, not an authenticated
proof certificate or a freshness assertion for a later checkout. Raw logs and
CBMC output remain private under `.trogonai/analysis/journal-rust-proof/`.
After backend qualification, the prototype is designed to require a current
constructor receipt with the same source and input fingerprint and to check
that receipt remains unchanged. The proposed `.evidence/factory.json` would
record its hash and the factory obligations after every required check succeeds.
The current entry point rejects publication; no accepted factory receipt exists.
Required CI continues to run the constructor lane and upload its receipt.
It does not run the blocked factory prototype or upload a factory receipt.
Sharing checked source identities would connect the evidence. It would not
prove the whole factory-to-storage pipeline.

The compiler, Kani/CBMC translation, solver, standard-library models,
allocation model and reviewed local build environment remain trusted. The
snapshot copies workspace and repository `.cargo` inputs; Cargo still inherits
ancestor and Cargo-home configuration and the native compiler environment.
Those external settings are trusted, not independently authenticated here. Cargo
registry dependencies use the existing lockfile; arbitrary external build
scripts, inherited configuration and supplied evidence are not independently
authenticated. Regenerate evidence from reviewed inputs.

No result covers arbitrary event counts, variable type/payload lengths,
nonempty headers, serialization, JSON parsing, database writes, JetStream,
async recovery, termination, timeout bounds or whole-system correctness.
The [existing source-connected Lean lane](../scheduler-journal-proof/README.md)
has different scope and trusted boundaries and continues independently.
