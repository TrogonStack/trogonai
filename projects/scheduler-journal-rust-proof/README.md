# Direct Rust journal constructor verification

This experimental lane runs Kani on the existing `WakeupJournalEntry::new`
with its production types. It verifies rejection, acceptance and preservation
for the declared bounded input shape. The production source stays unchanged.
The Rust harness is [constructor.rs](constructor.rs); Python only installs
pinned tools, copies sources, invokes verification and validates results.
It does not project Rust behavior into another semantic model.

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

## Given, when, then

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
preparation of this exact shape. This does not verify the factory or event-ID
derivation.

The verifier uses global unwinding bound 2 and `memcmp.0:6` for the fixed
five-byte comparison, through `--cbmc-args --unwind 2 --unwindset memcmp.0:6`.
Unwinding, safety, assertion reachability and unsupported-feature checks
remain enabled. Passing unwinding assertions establish that these bounds are
sufficient for the selected inputs, rather than silently truncating paths.
The primitive-only unbounded vector feature does not cover `Vec<Event>`.

## Acceptance and evidence

Baseline verification requires the exact named harness inventory, every target
assertion successful and every cover satisfied. Covers witness satisfiable
preconditions and an actual accepted nonempty return. Both readable
[revision](mutations/revision.patch) and [payload](mutations/payload.patch)
patches alter the actual constructor in the disposable snapshot while keeping
the properties fixed. The revision patch must fail zero-revision rejection
and acceptance; the payload patch must fail byte preservation. Compiler,
solver, missing-result, unsupported-feature or unwinding failures cannot
stand in for those intended assertion failures.

A complete run atomically writes `.evidence/result.json`, containing source,
harness, input-set, tool archive and mutation identities, explicit bounds,
and validated outcomes. The runner removes an old receipt before starting;
a failed run leaves no success receipt. It checks snapshot/checkout identity
before publication. This receipt describes a local run, not an authenticated
proof certificate or a freshness assertion for a later checkout. Raw logs and
CBMC output remain private under `.trogonai/analysis/journal-rust-proof/`.
CI uploads only the small receipt, through the existing journal-proof gate.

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
