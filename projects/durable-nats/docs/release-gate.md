# Verify a durable execution release

Use this runbook before an engine or SDK release that can read or write retained workflows. Record the source revision, engine executable digest, SDK package versions and digests, broker version, lifecycle and wire versions, and effective configuration. A skipped or unavailable check stays open for the release decision.

Run shell commands below from the component directory containing the engine's `Cargo.toml`. Use an isolated broker deployment for live tests.

## Check source and conformance

Install the component's build tools and prefetch each SDK's dependencies, including the Python development extra. Run the local gate.

```sh
bash scripts/run-offline-gate.sh
```

Keep the receipt and logs under `target/durable-release-gate`. The offline
gate includes engine formatting, state machines, pipeline faults, wire and
conformance vectors, the [seeded simulator](simulation.md), stored cases,
freshness, terminal races, fault intersections, [history checks](lifecycle-model.md)
and the Rust replay of the TLC trace. It also exercises selected Rust SDK
targets, TypeScript build, tests and typechecks, Python tests and compilation,
and Elixir wire vectors. Reproduce the engine portion with
`./scripts/check-correctness.sh offline`.

The [workflow](../../../.github/workflows/ci-durable-nats.yml) remains opt-in
through workflow dispatch or the `ci:durable-nats` pull request label.
Run each check independently from the repository root with
`mise exec -- bazel run --config=ci //projects/durable-nats:NAME`.
Replace `NAME` with one of the following targets.

| Target | Required evidence |
| --- | --- |
| `conformance` | Offline engine cases with locked dependencies, followed by the Docker wire vectors. Record the exact revision, effective seeds, bounds, both trace digests, fault counters, replayed fixtures and ignored cases. |
| `broker` | Docker drift comparisons, clock synchronization and unavailability, replacement, redelivery, writes refused while another is in flight, and the mixed NATS and Connect race. Record transport observations and published obligations separately from final state. |
| `replicated` | Three replicas per stream, one partition, two container engines. Retain the executable digest, broker version, measured skew, leader identities before and after each cut, no-quorum response, recovery observations and cleanup status. |
| `tlc` | [Versioned bounds, fairness, distinct states, expected violations and replay trace](../../../tlaworkspace/durable-nats/README.md). Use `TLC_VERBOSE=1` to retain full counterexamples. |
| `lean` | [Theorem and source inventory](../lean/README.md), compiler identity, axiom checks, mutations and remaining correspondence gaps. |

Repeat the default `0..24` seed range with 64 worker events, seven pipeline
decisions per seed and the healthy bound of 256 rounds and 300,000 ms.
Compare both digest lines across runs. Retain the minimized JSON, invariant,
event ID and fresh-process replay result for failures. Record empty defect
coverage, fixture regeneration skips and unavailable infrastructure explicitly.
A missing Docker daemon fails the broker checks. Neither the proof checks nor
the default Docker run establishes multi-host behavior. Run
`mise exec -- ./scripts/run-replicated-gate.sh --vm-hosts` from the component
directory for separate Linux guests on a shared hypervisor. Record independent
physical host or production deployment results separately.

## Exercise SDKs

Install each SDK's development dependencies first. Run the ordinary suites in their component directories.

```sh
(cd sdks/ts && pnpm run build && pnpm test)
(cd sdks/python && uv run --extra dev pytest)
(cd sdks/rust/durable-nats-sdk && cargo test --offline)
(cd sdks/rust/durable-nats-macros && cargo test --offline)
(cd sdks/elixir/durable_nats_sdk && mix test)
```

Record passes, failures, skips, and ignored cases separately. Run the associated live targets for contracts changed by the release, including [search](live-sdk-tests.md), caller deadlines, request encoding, worker admission, drain, interrupted effects, and reconciliation after a lost reply.

## Verify opt-in Wasm support

For a release that offers the [Wasm worker](determinism.md#when-to-opt-into-the-wasm-worker),
install the [Rust component prerequisites](wasm-runtime.md#build-and-test-the-rust-component).
Run the opt-in check from the repository root.

```sh
mise exec -- bazel run --config=ci //projects/durable-nats:wasm_worker
```

The check builds the engine, compiles the Rust guest for
`wasm32-unknown-unknown`, wraps it with `wasm-tools component new` and
runs the worker suite serially, including ignored Docker tests. The
[WIT component tests](../runtimes/wasm-worker/tests/component_http_test.rs)
cover explicit lease release. The [Wasm process recovery test](../runtimes/wasm-worker/tests/process_recovery_test.rs)
exercises automatic lease recovery after worker loss over NATS and Connect-RPC.
It uses a simulated provider on the test host. Repeat the recovery scenario
with the deployment's provider and retention policy before release.

Keep a separate record for each supported OS and architecture over NATS
and Connect-RPC. Identify the actual host, transport and provider for each
run. Keep failures, skips, unsupported inputs and missing evidence visible.

- [ ] Retain original and candidate engine, worker, debugger and guest
  artifacts by digest. Record compiler and component tool versions, WIT
  import version or core ABI, resolved Wasmtime version, journal version,
  fuel, memory and batch limits, HTTP policy and payload caps.
- [ ] Inspect the compiled guest's imports and exports. Verify that the
  live host refuses unknown imports, WASI, patch diagnostics and incorrect
  WIT types before dispatching effects. Check that a wrong guest digest
  leaves a pinned run available to the correct worker.
- [ ] Kill the Wasm worker process after a provider accepts a write and
  before the reply is journaled. Start a separate process and observe lease
  recovery without manual release. Record process identities, task versions,
  provider key, lookup result and write count. Verify no duplicate write
  and keep an unknown provider outcome distinct from a confirmed success.
- [ ] [Capture and replay offline](how-to/replay-a-wasm-run.md) pending,
  resolved and rejected runs from each transport. Compare the original
  guest on the original and candidate runtimes with identical inputs and
  limits. Check the wait position, results, traps, fuel use and exhaustion
  point, memory failures and earlier effects. Require no live dispatch
  during replay. Investigate divergence or missing history before rollout.
- [ ] Compare guest changes separately with offline patch replay. Rehearse
  [deployment and rollback](wasm-runtime.md#roll-out-and-roll-back-a-guest)
  with pending runs from both releases. The [guest rollback test](../runtimes/wasm-worker/tests/guest_rollback_test.rs)
  controls which worker receives each task. The [artifact routing test](../runtimes/wasm-worker/tests/artifact_routing_test.rs)
  uses real broker delivery and a replacement SDK worker over NATS and
  Connect. Its local registry selects files by an allowlisted digest,
  releases work on missing or substituted bytes and retries after atomic
  restoration. It verifies both pins, zero charged retries and offline
  replay. The worker selects artifacts locally. The broker only routes
  the task to a group. Repeat with the deployment's
  artifact store and worker routing. Verify each run resumes on its pinned
  bytes, including runs created by the release being rolled back. Record
  the task versions, retry counts and final results. A matching patch
  report alone cannot authorize changing a live pin.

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
