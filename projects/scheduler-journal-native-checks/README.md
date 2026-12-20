# Native journal codec checks

This lane executes generated Rust tests against the scheduler journal's original
`WakeupJournalEntry::encode` and `decode` methods. Its evidence records finite
native checks and compiled mutation outcomes. Mathematical acceptance remains
blocked on verifier qualification; the factory proof gate is unchanged.

## Contract

The semantic round trip supplies the same command, schedule and database revision
to `decode` that belong to the original journal entry. Revision comes from backend
metadata and is not serialized. A separate check changes that external revision
and checks the resulting entry while preserving the encoded bytes.

An independent V1 JSON field mapping checks command and schedule identities,
exact guard, event order and identities, types, payload bytes, headers and optional
confirmation. The decoder is also exercised with formatted reference JSON. These
checks allow JSON formatting differences; arbitrary accepted JSON is not required
to re-encode byte for byte.

Generated corruptions exercise unsupported version examples, mismatched record
and caller identities, duplicate or invalid headers, nonexact or invalid guards,
empty batches and event types, mismatched or reordered event identities, zero
revisions, invalid confirmations, missing or unknown fields, wrong JSON types,
truncation and trailing data. A wrong event identity is constructed by changing
an observed UUID, without assuming collision freedom of its derivation. Reorder
rejection requires observed distinct identities.

## Executed domain

Each category runs explicit boundary witnesses and 64 fixed-seed ChaCha samples.
The Rust test source fixes the seed and generator. Random shapes have one to four
events, one to 24 Unicode characters per type, zero to 64 payload bytes per event
and zero to four headers. Random header names and values use the declared bounded
alphabets in the test source. Explicit witnesses include escaped Unicode fields,
empty and populated collections, scalar extremes, minimum valid confirmations,
`NoStream`, and pending or confirmed `At` requests, including the maximum guard.

Scalar generators use native `u128` identities and nonzero `u64` revisions.
Sampling and shrinking do not enumerate those domains or prove universal
properties. Mutant runs can stop on their first intended counterexample.

## Run

From the repository root:

```sh
mise run check:journal-native
```

For the generated Rust suite alone:

```sh
mise exec -- cargo test --manifest-path rsworkspace/Cargo.toml --locked -p trogon-scheduler --lib processor::execution::wakeup::journal::tests::codec_properties_tests
```

Cargo uses the managed target store. The complete task copies the reviewed source
inventory to a disposable snapshot, compiles the baseline and each source patch
with the existing lint settings, and runs the expected test inventory. Production
source in the checkout is preserved.

## Mutation controls

The readable patches change the actual codec in the disposable snapshot:

| Mutation | Required observation |
| --- | --- |
| Encoded payload corruption | V1 wire mapping assertion fails |
| Dropped encoded headers | V1 wire mapping assertion fails |
| Schema version check bypass | Version rejection assertion fails |
| Command binding check bypass | Identity rejection assertion fails |
| Schedule binding check bypass | Identity rejection assertion fails |
| Duplicate header check bypass | Header rejection assertion fails |
| External revision corruption | Revision binding assertion fails |
| Dropped confirmation | V1 wire mapping assertion fails |

A control counts only when its named test reaches its intended semantic failure.
Compilation, tooling, timeout, zero or ignored tests, missing or extra results and
setup panics reject the run. Tests and other snapshot inputs stay frozen during
the controls, and source restoration is checked after each one.

## Evidence and assumptions

A successful complete task writes the ignored `.evidence/native-tests.json` with
`status: native-tests-passed`, `mathematical_verification: false`, source/input/tool
identities and baseline/control outcomes. A failed task removes the success
record. Raw output remains private under `.trogonai/analysis/journal-native-checks/`.
The CI lane uploads native evidence separately from its existing proof receipts.

Recorded command versions and executable digests describe the local resolved
commands, including wrappers. The delegated compiler, standard library, build
configuration inherited outside the source snapshot and execution environment
remain trusted. The record is not an authenticated proof certificate.

These checks exercise actual native serialization and rejection behavior.
Database writes, the association of revision metadata with the committed record,
JetStream, async recovery, resource lifetime and whole-system correctness retain
separate obligations. Existing factory diagnostics and formal proof receipts do
not become fresh merely because this native lane passes.
