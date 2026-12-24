# Inspect an Atlas scenario origin

Use `trogon verify atlas-origin` to associate a committed requirement with a
scenario in a retained, authenticated Atlas design packet. This adapter
supports the existing Scheduler Resume contract: the `removed` rejection
scenario and the `paused` emission scenario.

## Prepare the inputs

Use a clean repository with a committed
[requirements manifest](trace-requirements.md). The design's external project
must match the verification project's name.

Obtain a retained design packet from the
[existing Atlas product adapter](connect-products.md). The directory must
contain regular, unlinked `atlas.json`, `issuer.pem` and
`verification.json` files. Keep the original bundle privately so its
ordered events, outcomes, payloads and metadata remain available for review.

Set `DESIGN_DIR` to that original directory and
`EXPECTED_ISSUER_DIGEST` to the independently obtained SHA-256 fingerprint
of the issuer's DER-encoded public key. The packet itself cannot choose
which issuer you trust. OpenSSL must be available on the tool environment's
`PATH`.

## Inspect the declared association

```sh
"$TROGON" verify atlas-origin \
  --design "$DESIGN_DIR" \
  --issuer-digest "$EXPECTED_ISSUER_DIGEST" \
  --requirement removed-stays-removed \
  --scenario removed \
  --json
```

The command first validates the entire requirements manifest. It snapshots
the retained files and invokes the existing supported-contract verifier.
The supplied issuer pin must match before the design is authenticated.
The original files and snapshot must remain unchanged during inspection.

The result binds the requirement's commit, tree, configuration and manifest
to the design reference and the concrete origin identities:

- Event Model `scheduler/resume-schedule-model@1`.
- CommandSlice `scheduler/resume@1`.
- The selected local scenario ID, `removed` or `paused`.

The report includes hashes of the original artifacts and trusted inspector
sources, plus the public OpenSSL version. These identify the inputs used;
they do not prove the inspector correct.

Inspection creates no verification journal, worker assignment or model
writer. Missing tools, changed files, an incorrect pin and unsupported
packets stop the command with a diagnostic.

## Preserve the evidence boundary

The issuer authentication is relative to the independent pin you supplied.
The owner verification report is retained input. This command does not
execute a fresh native Atlas checker; the report records
`owner_verification: retained-record` and
`native_checker_execution: not-executed`.

The requirement association remains `declared-only`, approval remains
`not-established`, and implementation correspondence remains `unproved`.
The inspector does not decide whether free-text Given/When/Then has the
same semantics as the typed scenario, read a design-approval journal decision
or grant a verification opt-out.

Generic Atlas import needs an owning typed bundle-inspection surface.
Atlas scenarios have ordered typed inputs, emission/rejection outcomes and
metadata that must survive import. Native Atlas Decision states also need
their own explicit mapping. This adapter preserves the bundle and its
supported origin identities instead of flattening arbitrary designs into
text.

The repository's public test packet is synthetic and contains only public
material. Its signature exercises the existing verifier. Its retained owner
record is not evidence that the native Atlas checker produced the fixture.
