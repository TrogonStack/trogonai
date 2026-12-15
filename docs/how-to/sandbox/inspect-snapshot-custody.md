# Inspect retained snapshot custody

Use the Darwin worker's offline inspector to find receipts in an existing worker state directory after an interrupted snapshot request. Stop the worker before inspection. The command refuses state whose worker ownership lock is held.

Inspection is offline: it does not start a worker or guest, prove that a caller received a capture, or establish real-OS snapshot support. Capture and restore on the Wasmtime backend remain unverified.

Set `WORKER_STATE_DIR`, `TENANT_ID` and `WORKER_ID` to the original state directory and exact snapshot owner:

```sh
trogon-sandbox-darwin-worker custody inspect \
  --state-dir "$WORKER_STATE_DIR" \
  --tenant "$TENANT_ID" \
  --worker-id "$WORKER_ID"
```

Inspection reads existing state and emits a JSON array without starting worker services or a guest. It requires no manifest or NATS connection. Missing state, invalid matching records or inconsistent disk files fail inspection. Expired receipts are omitted without deleting their files.

Each entry contains `tenant`, `worker`, `lease`, `receipt`, `compatibility` and `delivery`. The receipt preserves the complete generation reference. Keep that reference unchanged: an older generation does not identify a replacement capture.

`delivery` is always `"unknown"`. A durable ownership record cannot establish whether an earlier caller received the snapshot response. Inspection does not register receipts with the broker or change their delivery status.

## Use a retained receipt

Save the output privately as your custody report. Extract exact tenant/reference pairs for review with:

```sh
jq '[.[] | {tenant, reference: .receipt.reference}]' "$CUSTODY_REPORT"
```

When the broker already owns a receipt, use `Sandbox.fromSnapshot(client, receipt, options)` to restore it for the owning tenant and `Sandbox.deleteNativeSnapshot(client, receipt.reference)` to retire it. The worker still checks snapshot ownership, generation and boot compatibility. See [provider-native snapshots](./snapshot-a-running-sandbox.md#provider-native-snapshots) for configuration and capacity requirements.

A reference missing from broker state needs authorized broker reconciliation before those public operations can use it. The inspection command provides no import or reconciliation operation. Reviewing the report alone does not establish broker registration.

## Retention and restart

Active retained records count toward configured tenant snapshot and byte limits even when delivery is unknown. Inspection does not run expiry cleanup. Normal worker startup preserves active custody and applies the existing expiry policy. Successfully returned snapshots remain subject to that policy after their source guest stops.

See [Run a Darwin worker](./run-a-darwin-worker.md) for state and snapshot configuration.
