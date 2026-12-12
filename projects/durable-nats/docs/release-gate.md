# Verify a durable execution release

Use this runbook before an engine or SDK release that can read or write retained workflows. Record the source revision, engine executable digest, SDK package versions and digests, broker version, lifecycle and wire versions, and effective configuration. A skipped or unavailable check stays open for the release decision.

Run shell commands below from the component directory containing the engine's `Cargo.toml`. Use an isolated broker deployment for live tests.

## Check source and conformance

Install the component's build tools and prefetch each SDK's dependencies, including the Python development extra. Run the local gate.

```sh
bash scripts/run-offline-gate.sh
```

Keep its receipt and per-gate logs. The gate checks server formatting, the state machine, pipeline faults, handler responses and side effects, wire formats and protocol fixtures, selected Rust SDK targets, TypeScript tests and typechecks, Python tests and compilation, and Elixir wire vectors. Run the same engine targets individually with the following command.

```sh
cargo test --offline \
  --test pipeline_fault_test \
  --test task_state_machine_test \
  --test handler_contract_test \
  --test wire_format_test \
  --test conformance_fixtures_test \
  --test wire_vectors_test \
  --test wire_transport_vectors_test
```

With Docker available, exercise the same vectors through both live request transports.

```sh
cargo test --locked --test wire_transport_live_test -- --ignored --test-threads=1
```

The selected tests exercise individual transitions and fault cases. [Lifecycle specification](lifecycle-spec.md)

## Exercise SDKs and the WASM worker

Install each SDK's development dependencies first. Run the ordinary suites in their component directories.

```sh
(cd sdks/ts && pnpm run build && pnpm test)
(cd sdks/python && uv run --extra dev pytest)
(cd sdks/rust/durable-nats-sdk && cargo test --offline)
(cd sdks/rust/durable-nats-macros && cargo test --offline)
(cd sdks/elixir/durable_nats_sdk && mix test)
(cd runtimes/wasm-worker && cargo test --offline)
```

Record passes, failures, skips, and ignored cases separately. Run the associated live targets for contracts changed by the release, including caller deadlines, request encoding, worker admission, drain, interrupted effects, and reconciliation after a lost reply. The WASM child-run target exercises child execution over the broker and HTTP transports with real workers. [Live SDK search tests](live-sdk-tests.md) · [WASM child-run tests](../runtimes/wasm-worker/tests/live_child_runs_test.rs)

## Rehearse the deployment

Record stream and consumer configuration, replica count, partition routing, and process artifact hashes. Exercise worker replacement, broker leader loss, timer loss and reconciliation, publication failure, state-load failure, delivery-limit quarantine, and snapshot restore. For each failure retain the operation identity, origin revision, broker sequence, elapsed recovery time, and cleanup result.

When a consumer reaches its delivery limit, retain the advisory's stream, consumer, sequence, and delivery count. Reconcile the retained request with origin KV state before replay. Inspect the request using the affected origin and stream sequence. These commands use an example sequence and local broker.

```sh
durable-nats repair --nats-url nats://127.0.0.1:4222 \
  --stream-seq 123 --origin my-origin --dry-run
```

After verifying the request and reconciling any external effect, republish it with the same origin and sequence.

```sh
durable-nats repair --nats-url nats://127.0.0.1:4222 \
  --stream-seq 123 --origin my-origin
```

Repair checks the request subject and origin, republishes the retained payload with a no-reply route, and includes the payload digest and sequence-derived `Nats-Msg-Id` in its receipt. The broker suppresses duplicate publishes within its configured duplicate window. Durable mutation reconciliation and safe repetition of an external effect require separate evidence.

To exercise the advisory-to-repair path in isolation, let the fixture launch a test container or set `DURABLE_REPAIR_NATS_URL` to a fresh, dedicated broker for this test.

```sh
cargo test --offline --test repair_live_test \
  max_deliver_advisory_repair_replays_retained_request -- --ignored --nocapture
```

Hold writers and workers before capturing a backup. Restore to an isolated destination, verify the raw streams and KV data, and observe retained timers before issuing reads that project expiry. Reconcile external effects before resuming writes. Record measured recovery point and recovery time against the deployment objectives.

## Verify retained-data compatibility and operations

Exercise mixed readers and writers against retained payloads, failures, signals, codecs, keys, and replay inventories. Verify which principals can act on each origin, listener, callback, and debug operation. Exercise retry accounting across worker replacement and classify provider outcomes after forced worker exit.

The recorded engine and SDK skew runs, and the combinations that remain untested, are in the [compatibility guide](compatibility.md).

Capture origin-scoped and aggregate operational evidence from the read-only CLI.

```sh
durable-nats status --nats-url nats://127.0.0.1:4222 \
  --origin my-origin --json
durable-nats status --nats-url nats://127.0.0.1:4222 \
  --all --json
```

An aggregate scan can report truncation, corruption, or an inventory change. Inspect its completeness and readiness fields before using the result. Pass a prior witness with `--inventory-token` to check whether the bounded aggregate inventory still matches. An authenticated deployment admission decision additionally needs the reader identity, threshold policy, and the complete set of participating processes.

Record all unexecuted scenarios and the person responsible for deciding their disposition. Bind the compatibility, broker, hosted, restore, authorization, and provider evidence to the exact artifacts and intended deployment before release. [Historical fixture results](release-evidence-2026-11-19.md) · [Proposed release acceptance contract](lifecycle-spec.md#proposed-release-acceptance-contract)
