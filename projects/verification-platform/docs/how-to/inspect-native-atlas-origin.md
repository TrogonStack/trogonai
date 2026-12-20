# Inspect a trusted native Atlas origin

Use `trogon verify atlas-native-origin` to associate a committed requirement
with an exact native Atlas Decision, CommandSlice and local scenario in a
signed bundle. The report retains the selected native data and the bundle's
primary or external source roles.

## Prepare the inputs

Use a clean repository with a committed
[requirements manifest](trace-requirements.md). Select a requirement from
that manifest and obtain an Atlas signed model bundle and its issuer's SPKI
public key.

Set the following values before running the command:

- `ATLAS_INSPECTOR`: the native `trogon-atlas-inspect` executable you trust.
- `ATLAS_BUNDLE`: the saved signed native model bundle.
- `ATLAS_ISSUER`: the issuer's SPKI public-key PEM file.
- `EXPECTED_ISSUER_DIGEST`: the independently obtained lowercase SHA-256
  fingerprint of that public key's DER encoding.
- `REQUIREMENT_ID`: the committed requirement ID.
- `MODEL_ID`, `DECISION_ID` and `SLICE_ID`: exact native identities in
  `namespace/slug@version` form, with a positive version.
- `SCENARIO_ID`: the scenario's local ID within the selected CommandSlice.

Obtain the issuer fingerprint through an independent trusted channel. A
key supplied alongside the bundle does not establish who you trust.
OpenSSL must be available on `PATH` for the public-key fingerprint check.
The issuer file contains only a public key; no private key is needed.

Use the standalone
[native inspector workspace](inspect-native-atlas.md#run-the-inspector) to
build the executable. Set `ATLAS_INSPECTOR` to that built executable's
absolute path; the command records its bytes as trusted inspector input.

## Inspect the declared association

```sh
"$TROGON" verify atlas-native-origin \
  --inspector "$ATLAS_INSPECTOR" \
  --bundle "$ATLAS_BUNDLE" \
  --issuer "$ATLAS_ISSUER" \
  --issuer-digest "$EXPECTED_ISSUER_DIGEST" \
  --requirement "$REQUIREMENT_ID" \
  --model "$MODEL_ID" \
  --decision "$DECISION_ID" \
  --slice "$SLICE_ID" \
  --scenario "$SCENARIO_ID" \
  --json
```

The selectors identify exact versions. There is no latest-version lookup
or network resolution. The selected Decision must contain an exact native
CatalogSubject reference to the selected CommandSlice. The scenario ID is
resolved only within that slice; matching text elsewhere is insufficient.

The native inspector uses the pinned owner's trusted bundle-verification
API and parses the exact signed primary and external manifest strings
through the owner's manifest loader. The report preserves the whole
selected native Decision and scenario, including ordered inputs, typed
payloads, emission or rejection outcomes and supported `Any` metadata.
Unsupported metadata causes a refusal rather than erasure.

Default bundle inspection uses response schema `2`. The trusted native inspector
matches every parsed entity,
across primary and external manifests, to one SnapshotEntry by its native
kind, exact identity and owner-computed content hash. Missing, extra or
duplicate entries, repeated entity identities and mismatched content hashes
prevent a report. The wrapper rejects older inspector response schemas;
rebuild the inspector and wrapper together.

## Run native model analysis explicitly

Build an inspector with the optional native analysis feature. The native
feature build and fixture examples use the CI dev/test profile with debug
information disabled. The wrapper accepts inspector executables up to
512 MiB.

```sh
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  mise exec -- cargo build --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --features native-analysis \
  --bin trogon-atlas-inspect
```

Set `ATLAS_INSPECTOR` to that executable and add `--analyze` to the origin
command above. The feature is disabled by default, and a feature-enabled
executable still runs no model analysis unless you pass `--analyze`.
Analysis-only inspection requires response schema `3` and a complete
`native_analysis` record for an opted-in invocation. A missing, unsolicited or incompatible
analysis record prevents a report.

The authenticated bundle must contain the exact EventModel named by its
unrestricted scope. The selected CommandSlice must be a member of that
model in the same namespace. The analysis record must identify that exact
slice and selected local scenario among its examined subjects. A matching
scenario name elsewhere does not establish coverage.

The inspector invokes the pinned owner's model/strategic and model-local
scenario validators on the exported primary and external entities. The
report retains each suite's examined subjects and all native
`ValidationIssue` fields, including rule context, evidence and acknowledged
status. `verdict: findings` means diagnostics were returned;
`verdict: no-findings` means those invoked validators returned none. Neither
verdict establishes implementation correctness, local approval or a waiver.
Acknowledged native findings remain diagnostic data.

Analysis records `input_scope: exported-closure-only`,
`type_bindings: builtin-only` and `full_rpc_parity: false`. It does not load
live namespace type libraries or reproduce every server validation RPC.
The native analyzer accepts at most 512 exported entities, 256 model
members and 1,024 examined scenarios. An unsupported or oversized scope
produces a refusal with no partial analysis report.

## Check canonical storage keys explicitly

Build an inspector with the optional native storage feature:

```sh
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  mise exec -- cargo build --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --features native-storage \
  --bin trogon-atlas-inspect
```

Set `ATLAS_INSPECTOR` to that executable and add `--check-storage-keys` to
the origin command. This mode uses response schema `4` and requires a
complete `storage_keys` record. The inspector parses each exported entry
key with the pinned owner's storage codec, checks its exact entity kind
and identity against the SnapshotEntry, and requires the original key to
match the owner's canonical renderer exactly. An alias that parses to the
same identity is insufficient when its spelling is not canonical.

`storage_keys.input_scope: exported-entries-only` limits the result to the
entries in the authenticated bundle. The record retains each examined
entry's source role, source index, parsed identity, supplied key and
canonical key. `decision_storage_key` and `command_slice_storage_key`
retain the selected subjects. Python validates their correspondence to the
native entry mappings; it does not implement a separate key grammar.

Key checking supports restricted bundle lenses. It does not widen the
bundle's scope or run model analysis. To request both operations, build
with `--features native-storage,native-analysis` and pass both
`--check-storage-keys` and `--analyze`. The response remains schema `4` and
must include both requested records. The analysis operation retains its
unrestricted model-scope and exact scenario-coverage requirements.

The storage feature is disabled by default. A feature-enabled executable
still accepts opaque keys in default inspection and does not check them
unless requested. Missing or unsolicited evidence prevents a report.
Checking canonical exported keys does not reconstruct the full stored
snapshot or establish database/runtime correspondence.

## Match a supplied full catalog-entity view to the signed state

Supply both `--snapshot` and `--snapshot-manifests`, together with the
explicit `--check-storage-keys` option. Use the same origin command and
selectors above, adding:

```sh
  --check-storage-keys \
  --snapshot "$ATLAS_SNAPSHOT" \
  --snapshot-manifests "$ATLAS_SNAPSHOT_MANIFESTS"
```

`ATLAS_SNAPSHOT` must contain the owner's native proto JSON
`trogonatlas.api.v1alpha1.GetSnapshotIdResponse`, saved with entries
included. `ATLAS_SNAPSHOT_MANIFESTS` must contain owner-native manifests
for every catalog entity in that complete response, including entities
outside the exported model closure. They are separate supplied artifacts;
the tool does not fetch a live database snapshot or infer the full
catalog-entity view from the bundle's exported entities.

`input_scope: supplied-current-full-view` means the supplied full
catalog-entity view covered by the owner's `GetSnapshotId` API. It does
not mean every physical JetStream or KV row. Operational and revision
rows, etags, transport and durability are outside this match.

This mode supports a complete CURRENT bundle with an unrestricted global
lens. The supplied response must use owner identity version `2`, be
untruncated and have no owner boundary or namespace filter. Its branch
metadata must match the signed bundle's branch. Historical or narrower
views are refused. Branch metadata is checked separately; the owner does
not include the branch label in the snapshot identity itself.

The trusted native inspector parses the response through the owner's
message codec, validates every canonical key, recomputes every supplied
entity's semantic content hash, and requires a complete one-to-one body
mapping. The exported closure must be an exact subset of the supplied full
catalog-entity view. The owner snapshot hasher then reconstructs its
identity, which must match both the response and signed `state.snapshotId`;
the complete count
must also match signed `state.snapshotEntityCount`.

The schema `4` report adds `snapshot_verification`, with the canonical
owner response, exact input byte hashes and `body_subjects` receipts. Each
receipt retains the full-manifest entity index, matching entry, canonical
key and computed semantic hash. Selected Decision and CommandSlice
receipts are retained under `decision_full_snapshot_body` and
`command_slice_full_snapshot_body`. Other full-view entity bodies are not
dumped into the report. Python checks receipt/count/scope/root consistency;
the trusted native inspector performs owner parsing and hashing.

`snapshot_identity_correspondence: checked` and
`signed_root_correspondence: matched` mean that this supplied full
catalog-entity view matches the issuer-attested CURRENT catalog root. The
input files themselves remain `input_provenance: supplied-not-attested`; the tool does not claim
a live database observation. `live_database` and `history` remain
`not-checked`. Owner semantic hashing excludes server-owned system
metadata and establishes no byte equality or original Rust/database
implementation proof.

The response and full-manifest file are each limited to 4 MiB. Their
combined size with the signed bundle is limited to 8 MiB, and the full
view is limited to 1,024 entities. Both files are copied and hashed before
native execution and checked for changes afterward. Supplying only one
file or omitting `--check-storage-keys` causes a refusal before the inputs
are read. Without these options, no full snapshot is inspected.

`--analyze` remains independent. If requested alongside the paired inputs,
it analyzes the exported model closure with its existing builtin-type
scope; the extra catalog entities do not widen that analysis.

## Try the public synthetic fixture

The [public fixture directory](../../fixtures/atlas-native-origin/) contains
a signed test bundle, issuer public key and native inspection result.
From the TrogonAI root, select it with:

```sh
ATLAS_BUNDLE=projects/verification-platform/fixtures/atlas-native-origin/bundle.json
ATLAS_ISSUER=projects/verification-platform/fixtures/atlas-native-origin/issuer.pem
MODEL_ID=checkout/checkout-model@1
DECISION_ID=checkout/cancelled-payment@2
SLICE_ID=checkout/pay@3
SCENARIO_ID=refused
```

For this local fixture only, obtain the issuer digest from its public key:

```sh
EXPECTED_ISSUER_DIGEST="$(openssl pkey -pubin -in "$ATLAS_ISSUER" -outform DER \
  | openssl dgst -sha256 -r | cut -d ' ' -f 1)"
```

Set `REQUIREMENT_ID` to an existing committed requirement before running
the inspection command above. The fixture supplies public synthetic
manifest text, snapshot fields and validation records. It is not an actual
Atlas server export or evidence that native model analysis ran. It lacks
the native EventModel required by `--analyze`, and its synthetic opaque
keys are not a canonical storage-key example. Use it for default origin
inspection. A successful fixture inspection establishes no semantic match to your
requirement.

To generate a fresh equivalent fixture instead, use the
[native binary test](../../native-atlas-inspector/tests/atlas_bundle.rs).
It generates an ephemeral signer and writes no private key file:

```sh
ATLAS_FIXTURE_DIR="$(mktemp -d)"
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
TROGON_NATIVE_ATLAS_PUBLIC_FIXTURE_DIR="$ATLAS_FIXTURE_DIR" \
  mise exec -- cargo test --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --test atlas_bundle \
  trusted_bundle_preserves_native_roles_fields_and_authority_boundaries \
  -- --exact

ATLAS_BUNDLE="$ATLAS_FIXTURE_DIR/bundle.json"
ATLAS_ISSUER="$ATLAS_FIXTURE_DIR/issuer.pem"
```

Recompute the fixture issuer digest after selecting the newly generated
public key.

To exercise actual opted-in analysis, generate complete synthetic model
fixtures with the feature-enabled native test:

```sh
ATLAS_ANALYSIS_FIXTURE_DIR="$(mktemp -d)"
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
TROGON_NATIVE_ATLAS_ANALYSIS_FIXTURE_DIR="$ATLAS_ANALYSIS_FIXTURE_DIR" \
  mise exec -- cargo test --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --features native-analysis \
  --test atlas_analysis \
  exports_actual_native_analysis_fixture \
  -- --exact

ATLAS_BUNDLE="$ATLAS_ANALYSIS_FIXTURE_DIR/valid/bundle.json"
ATLAS_ISSUER="$ATLAS_ANALYSIS_FIXTURE_DIR/valid/issuer.pem"
MODEL_ID=checkout/checkout-model@1
DECISION_ID=checkout/cancelled-payment@1
SLICE_ID=checkout/pay@1
SCENARIO_ID=refused
```

This exporter runs the real compiled inspector and writes its actual
`analysis-inspection.json` beside each public bundle and issuer. It creates
`valid/` and `findings/` variants and asserts their native verdicts instead
of constructing a successful analysis record. It generates no private key
file. Select either variant, recompute the local fixture's issuer digest
and run the origin command with `--analyze`. An existing committed
requirement is still required; neither fixture establishes its semantic
applicability.

To generate a canonical-key fixture through the real native inspector,
run the storage exporter:

```sh
ATLAS_STORAGE_FIXTURE_DIR="$(mktemp -d)"
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
TROGON_NATIVE_ATLAS_STORAGE_FIXTURE_DIR="$ATLAS_STORAGE_FIXTURE_DIR" \
  mise exec -- cargo test --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --features native-storage \
  --test atlas_storage \
  exports_actual_native_storage_fixture \
  -- --exact

ATLAS_BUNDLE="$ATLAS_STORAGE_FIXTURE_DIR/bundle.json"
ATLAS_ISSUER="$ATLAS_STORAGE_FIXTURE_DIR/issuer.pem"
MODEL_ID=checkout/checkout-model@1
DECISION_ID=checkout/cancelled-payment@2
SLICE_ID=checkout/pay@3
SCENARIO_ID=refused
```

Recompute the local fixture issuer digest and pass `--check-storage-keys`
to the origin command. The exporter retains the actual schema `4` result
as `storage-inspection.json` and writes no private key file. To export a
combined fixture, enable `native-storage,native-analysis`; select its
`combined/` directory with Decision `checkout/cancelled-payment@1` and
slice `checkout/pay@1`, then pass both flags. Its native verdict is checked
by the real fixture test, without granting local approval or proof of the
selected requirement.

To generate a full catalog-entity view fixture with an extra entity outside
the exported closure, run the real native exporter:

```sh
ATLAS_SNAPSHOT_FIXTURE_DIR="$(mktemp -d)"
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
TROGON_NATIVE_ATLAS_SNAPSHOT_FIXTURE_DIR="$ATLAS_SNAPSHOT_FIXTURE_DIR" \
  mise exec -- cargo test --locked \
  --manifest-path projects/verification-platform/native-atlas-inspector/Cargo.toml \
  --features native-storage \
  --test atlas_snapshot \
  enabled::exports_actual_native_snapshot_fixture \
  -- --exact

ATLAS_BUNDLE="$ATLAS_SNAPSHOT_FIXTURE_DIR/bundle.json"
ATLAS_ISSUER="$ATLAS_SNAPSHOT_FIXTURE_DIR/issuer.pem"
ATLAS_SNAPSHOT="$ATLAS_SNAPSHOT_FIXTURE_DIR/snapshot.json"
ATLAS_SNAPSHOT_MANIFESTS="$ATLAS_SNAPSHOT_FIXTURE_DIR/snapshot-manifests.yaml"
MODEL_ID=checkout/checkout-model@1
DECISION_ID=checkout/cancelled-payment@1
SLICE_ID=checkout/pay@1
SCENARIO_ID=refused
```

Recompute the local issuer digest and pass the paired inputs plus
`--check-storage-keys` to the origin command. The exporter retains the
actual `snapshot-inspection.json` and writes no private key file. Enabling
`native-storage,native-analysis` also exports `combined/` for the same
selectors with `--analyze`. The extra catalog entity demonstrates why
exported closure correspondence alone cannot establish the full catalog
snapshot.

## Read the report

The report identifies the repository commit, tree, configuration and
requirements manifest. It retains the bundle verification result, scope
and state alongside the selected model, Decision, slice and scenario
identities. Source roles and hashes distinguish primary manifests from
external manifests. The owner's `signing_key_id` hashes the raw public key,
so it differs from the independently pinned DER fingerprint in
`issuer_digest`.

Inspector hashes and the pinned owner revision identify the executable
and implementation inputs you trusted. They do not prove the inspector
correct. The Python wrapper validates the response shape and mapping
consistency; entity content hashes are computed by the trusted native
inspector, not recomputed by Python. `decision_snapshot_entry` and
`command_slice_snapshot_entry` retain the matched owner entry, source role, source entity index and computed
content hash. The selected scenario belongs to the matched CommandSlice;
it has no separate SnapshotEntry identity.

## Handle a refusal

The wrapper requires a complete authenticated bundle and unique selected
identities. A missing Decision subject, an absent or duplicate local
scenario, an incorrect issuer pin, changed input files, invalid snapshot
correspondence or unsupported metadata prevents a report. Correct the
named input or selector and rerun; a refusal supplies no partial association.

Bundle inputs are limited to 4 MiB and issuer public keys to 4 KiB. The
wrapper also bounds child execution and captured output. Keep the native
inspector and public inputs unchanged for the entire inspection.

## Preserve the evidence boundary

Trusted signature verification establishes authenticity relative to the
independent issuer pin. The selected entities' membership in signed text
is `issuer-attested`. Entity-to-SnapshotEntry correspondence is `checked`:
the native inspector recomputes entity content hashes with the pinned
owner implementation and matches the kind, identity and hash to the
SnapshotEntry records. This establishes functional correspondence for the
bundle's parsed entities. The owner's semantic content hash excludes
server-owned `system` metadata; it does not establish byte equality between
entity encodings. Signed manifest text remains authenticated separately.

By default, snapshot entry keys are retained as opaque owner data and
`storage_key_correspondence` remains `not-checked`. An explicit
`--check-storage-keys` invocation validates the exported keys with the
owner codec and records `storage_key_correspondence: checked`.

Default inspection and key-only checks do not reconstruct
`state.snapshotId`; `snapshot_identity_correspondence` remains `not-checked`
in those modes. The paired full-view mode checks the supplied full
catalog-entity view against the signed CURRENT identity. Canonical exported
keys and closure content hashes alone do not establish this correspondence.
Operational and revision rows, etags, transport and durability remain
outside the match. No mode proves live database state, history or the
original implementation.

The requirement association remains `declared-only`, approval remains
`not-established`, source correspondence remains `unproved` and
`mathematical_verification` remains `false`. A native Decision marked
`ACCEPTED` is retained as domain data. It grants no local approval or
verification opt-out.

Inspection executes the pinned native owner's trusted signature, digest
and bundle-consistency checks on this invocation. The report records
`native_verification_execution: executed`. The bundle's model-validation
record remains retained input. By default,
`native_model_analysis: not-executed` records that model analysis was not
rerun. An explicit `--analyze` invocation records
`native_model_analysis: executed` and retains the new bounded native
analysis separately under `native_analysis`. It does not replace the
bundle's retained validation record. Neither mode proves that the original
Rust implementation satisfies the selected scenario or requirement.

For unsigned raw manifests, use
[raw native inspection](inspect-native-atlas.md). For the existing
Scheduler-specific adapter packet, use
[supported origin inspection](inspect-atlas-origin.md).
