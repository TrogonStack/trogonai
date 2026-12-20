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

Bundle inspection uses response schema `2`. The trusted native inspector
matches every parsed entity,
across primary and external manifests, to one SnapshotEntry by its native
kind, exact identity and owner-computed content hash. Missing, extra or
duplicate entries, repeated entity identities and mismatched content hashes
prevent a report. The wrapper rejects older inspector response schemas;
rebuild the inspector and wrapper together.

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
Atlas server export or evidence that native model analysis ran. A
successful fixture inspection establishes no semantic match to your
requirement.

To generate a fresh equivalent fixture instead, use the
[native binary test](../../native-atlas-inspector/tests/atlas_bundle.rs).
It generates an ephemeral signer and writes no private key file:

```sh
ATLAS_FIXTURE_DIR="$(mktemp -d)"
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
`command_slice_snapshot_entry` retain
the matched owner entry, source role, source entity index and computed
content hash. The selected scenario belongs to the matched CommandSlice;
it has no separate SnapshotEntry identity.

## Handle a refusal

The wrapper requires a complete authenticated bundle and unique selected
identities. A missing Decision subject, an absent or duplicate local
scenario, an incorrect issuer pin, changed input files, invalid snapshot
correspondence or unsupported metadata prevents a report. Correct the named input or selector and rerun;
a refusal supplies no partial association.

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

Snapshot entry keys are retained as opaque owner data. The inspection does
not validate the storage key codec or recompute `state.snapshotId` from a
complete stored snapshot. The report records
`storage_key_correspondence: not-checked` and
`snapshot_identity_correspondence: not-checked`. It therefore does not establish whole-snapshot
or database correspondence.

The requirement association remains `declared-only`, approval remains
`not-established`, source correspondence remains `unproved` and
`mathematical_verification` remains `false`. A native Decision marked
`ACCEPTED` is retained as domain data. It grants no local approval or
verification opt-out.

Inspection executes the pinned native owner's trusted signature, digest
and bundle-consistency checks on this invocation. The report records
`native_verification_execution: executed`. The bundle's model-validation
record remains retained input; `native_model_analysis: not-executed`
records that model analysis was not rerun. Neither operation proves that
the original Rust implementation satisfies the selected scenario or
requirement.

For unsigned raw manifests, use
[raw native inspection](inspect-native-atlas.md). For the existing
Scheduler-specific adapter packet, use
[supported origin inspection](inspect-atlas-origin.md).
