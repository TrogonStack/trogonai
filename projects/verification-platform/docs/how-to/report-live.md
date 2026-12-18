# Run a Scheduler report on local wasmCloud and Kubernetes

Use this check to follow a real [Scheduler occurrence](../reference/event-model/production.md#report-execution) through a separate application journal, a Sandbox operation and its cleanup receipt. The two runs use different schedules. Both use the local `t3code-scheduler` binary. Choose the [reviewed deployment](#run-through-a-reviewed-deployment) for Wasm decisions or run the native Scheduler independently.

## Prepare a disposable environment

Use a trusted single-user machine with the repository's Rust and Node toolchains, installed TypeScript workspace dependencies, `wasm32-unknown-unknown`, `wasm-tools`, `wash` v2, Python 3, NATS Server with JetStream scheduling, Docker, kind, kubectl, OpenSSL, curl and jq. The local Docker engine needs cached `registry:2`, `kindest/node:v1.37.0` and `alpine:3.22` images. The script checks the default Unix-socket Docker context and gives kind a new kubeconfig. It never deploys into the current Kubernetes context.

Build from the repository root.

```sh
mise run --skip-tools sandbox:wasmcloud-runner
(cd rsworkspace && mise exec -- cargo build --locked \
  -p t3code-scheduler -p trogon-sandbox-broker \
  -p trogon-sandbox-wasmcloud-worker -p trogon-sandbox-k8s-worker \
  -p trogon-verification --features trogon-verification/scheduler-target)
```

## Run and inspect both reports

```sh
mise exec -- bash projects/verification-platform/integrations/report-live.sh both
```

Use `wasmcloud` or `kubernetes` for one provider. Set `REPORT_DASHBOARD_PORT` when running both to keep the temporary broker and dashboard open after the checks. Stop with Ctrl+C. For an offline snapshot, set `REPORT_ARCHIVE_DIR` to a new private directory. The script refuses to overwrite existing receipts. Pass each saved JSON file to the dashboard with `--report-archive`. An archive contains a historical observation and cannot verify current provider state.

A successful run prints `completed`, an output digest and a cleanup digest for each schedule. Repeating `report-live` reads the same occurrence back and must produce byte-identical JSON. The check removes the temporary broker, registry, kind cluster and local image tag when it exits.

## Run through a reviewed deployment

Complete the [independent release workflow](workflow.md) in an operator [dashboard](dashboard.md). Keep it running on loopback. Use its project, original journal incarnation and the same private target directory supplied with `--root`. Substitute the operator port for `9150` and use a fresh archive directory.

```sh
REPORT_ROUTE_PORT=9150 REPORT_PROJECT="$PROJECT" REPORT_INCARNATION="$INCARNATION" \
  REPORT_TARGET_ROOT="$TARGET_ROOT" REPORT_ARCHIVE_DIR="$SESSION/reports" \
  mise exec -- bash projects/verification-platform/integrations/report-live.sh both
```

The launcher pins the completed project position, generation, artifact, deployment and expiry. It starts the Scheduler with `--verified-route` and a private JSON file containing the pin, target root and port. A missing project, expired route, changed generation, unreadable component, lost dashboard or hold blocks use. An unrelated journal decision requires a new check. A rehearsal cannot authorize this mode.

The Scheduler loads the installed bytes once and checks the route before admission and immediately before each external command append. For Create, Pause, Resume and Remove it supplies the same authorized history to the native implementation and Wasm. Only a matching guest append may commit. The store preserves the command identity, headers and optimistic concurrency guard. Native Scheduler code still owns timer arming, occurrence recording and delivery. The host checks authorization before admitting each event and wakeup, and checks periodically while idle. It exits on failure. The authorization read and Scheduler append use separate journals. A withdrawal cannot undo an append already in flight or recall a dispatched delivery.

Each provider run creates a paused schedule, then sends `ResumeSchedule` at the exact creation position. The client reads both committed events from JetStream, checking the subject, sequence, event type, stored component digest and event bytes against the command replies. In the archived comparison, `routed: true` records this path and the digests refer to Resume. The archive is a local historical observation. Keep the operator and the Scheduler on the same trusted host.

To exercise the Wasm command path separately, build the component and run the opt-in test. It covers command replay, rejected resume after removal and loss of permission just before a write.

```sh
mise run --skip-tools artifacts:wasm-components
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-scheduler \
  --features command-host --test command_host routed_guest -- --ignored)
```

## Compare during a rehearsal

[Start a dashboard rehearsal](dashboard.md) with `--providers` to link the report run to local routing. For a separate invocation, set `REPORT_REHEARSAL_PORT` to the loopback port of a completed rehearsal and `REPORT_ARCHIVE_DIR` to a new private directory. If the dashboard restarted, resume its release first.

Before requesting each schedule, the adapter runs the actual CreateSchedule bytes on a fresh instance of the routed component. The rehearsal checks current claims, project position, route receipt, generation and approval expiry. The adapter compares the returned stream and event expectation with the native Scheduler's first event. A mismatch stops the report exercise. When comparing a routed component, the schedule is due 80 seconds after command construction to allow for a cold Wasmtime start. A late comparison stops before native submission. The saved comparison includes the artifact, deployment, generation, command and event digests. The native Scheduler remains responsible for all timer and delivery work.

## What the check verifies

1. The generated protobuf client submits a single fixed-input schedule to the agent's Scheduler command service. It checks the accepted destination and input and queries the owner view through completion. It decodes the recorded occurrence from `SCHEDULER_EVENTS` and checks sequence one, due time and expiry.
2. The report subscriber checks that event's stream position, subject, type, schedule ID, sequence, due time and expiry. It pulls the corresponding delivery from `T3CODE_DUE`, verifies headers and input digest, commits `OccurrenceRecorded` to `REPORT_RUNS` and acknowledges delivery. The CLI accepts only the per-application loopback broker created for the check.
3. The planner pins the provider, immutable image digest, fixed command or environment, memory and deadline. Only the writer of a fresh intent dispatches. The adapter checks the broker's recorded request fingerprint, lease, tenant, worker attempt and compensation state.
4. For wasmCloud, a local registry supplies the repository's hello guest. Lease creation starts the guest. The adapter buffers lifecycle events before dispatch, verifies the sandbox identity and exact stdout including the input digest, and requires the worker's post-reclaim completion event.
5. For Kubernetes, a dedicated kind node uses the local Alpine image by digest and a `runc` RuntimeClass. A separate command intent authorizes one detached `/bin/echo` of the fixed input digest. The adapter saves its handle to JetStream, checks exit, timeout, truncation and output, then reconciles the broker's delete operation.
6. A lost response never authorizes a second launch. Retry with the same request on the same broker to read the prior operation, buffered evidence or command handle. Missing evidence leaves the occurrence unresolved. A successful report can still owe cleanup.

## Trust boundary

The local broker uses development access, ephemeral dispatch signing keys and one JetStream replica. The script creates a dedicated host and uses only non-sensitive test input. The worker's Kubernetes adapter runs ordinary containers in kind. Both local policies record `isolation_verified=false`. The exercise cannot qualify microVM isolation, multi-tenant access controls, production provenance, rollout of a signed Decider or end-to-end recovery after broker loss.
