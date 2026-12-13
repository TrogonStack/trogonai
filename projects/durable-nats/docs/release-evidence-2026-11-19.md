# Durable execution fixture results, November 2026

These historical observations describe selected engine, SDK, and broker fixtures. Use them to choose regression cases for a new release. Release acceptance requires a new evidence packet bound to the artifacts and intended deployment. [Release runbook](release-gate.md)

## Engine and broker

| Scenario | Observed behavior | Scope |
| --- | --- | --- |
| Lease and timer recovery | A single server repaired a missing past lease timer, revoked the acquisition, armed a future retry, and ignored stale wakes. Delayed and cron messages also delivered without a debug tick. | Missing, matching, and mismatched retained timer registrations were exercised on isolated brokers. Restore under load, multi-node scheduling, and cross-node delivery remain open. [Timer recovery](timer-recovery.md) |
| Time synchronization | Isolated broker fixtures covered startup skew correction, shared probing, and stale-marker cleanup. | An authoritative time policy still needs evidence for cross-node skew, loss of the probe, and leader change. [Clock synchronization tests](../tests/clock_sync_test.rs) |
| Listener delivery and cron catch-up | Settlement delivered to bare, URI-prefixed, and Unicode broker subjects. Invalid destinations remained retryable. Overdue cron occurrences recovered within a constrained broker payload cap. | The fixtures leave listener lifetimes, sustained listener capacity, and catch-up delay on a deployed cluster open. [Listener tests](../tests/listener_delivery_test.rs) · [Cron catch-up tests](../tests/schedule_catchup_live_test.rs) |
| Outbox ownership | A live sweep lease excluded another owner. Expiry or removal allowed recovery. | Scope covers lease handoff. Sustained partial-publication failure requires deployment evidence. [Outbox sweep tests](../tests/outbox_sweep_lease_test.rs) |
| Quarantine and repair | A finite delivery limit produced an advisory. A healthy origin progressed before the failed origin was repaired. Republished retained bytes restored progress, and a repeated repair deduplicated within the broker window. | With unlimited retries, a separate fixture showed that simultaneous failures could stall a healthy origin. Cross-origin fairness and external-effect reconciliation remain open. [Repair tests](../tests/repair_live_test.rs) |
| Edge transitions | A real-broker exercise covered broker and HTTP parity, callback and listener delivery, schedules, task fencing, concurrent settlement, and competing acquisitions. Reset cleared retained state while the request consumer remained live. | Results apply to the exercised broker and transport combinations. [State-machine cases](../tests/edge_statemachine_test.rs) |
| Status inventory | An empty inventory returned complete and ready. Reusing its witness succeeded before the key set changed and failed closed after a key was added. The CLI also exposed acknowledgement pressure, oldest runnable and acquired task age, truncation, corruption, and inventory change. | The witness checks a bounded observation. Authenticated reader binding and deployment-wide admission and alert thresholds remain open. [Status command](../src/cmd/status.rs) |
| Origin persistence | Origin keys of 1,025 and 4,096 bytes persisted at their bounded storage payload limits. The shorter origin exercised legacy-head ambiguity refusal. | The maximum-length origin's legacy key exceeded the broker control-line limit. Its migration policy remains open. [Long-origin tests](../tests/long_origin_store_test.rs) |
| Leader loss and restore | A replicated request stream elected a successor, served a prior committed result, and accepted fresh work after leader loss. A separate standalone restore recovered a terminal result and a retained timer. | The leader-loss fixture used one host and one partition. The restore fixture used one broker. Production recovery objectives, retained inventories, rollback, and provider-effect custody require independent validation. |

Each row describes the broker configuration exercised by that fixture. Release verification must establish the supported version range on the intended deployment.

## SDK and runtime

| Scenario | Observed behavior | Scope |
| --- | --- | --- |
| Lost replies and worker replacement | TypeScript reconciled matching and conflicting promise and schedule operations, a stale acquire, a lost fulfillment reply, lease replacement, and interrupted worker execution. | Engine state can answer operation-specific questions. A shared durable mutation receipt and authoritative external-effect lookup remain open. [Worker recovery tests](../sdks/ts/test/workerRecovery.test.ts) |
| Worker bounds and shutdown | A Rust worker with concurrency set to one progressed queued work. Rust, TypeScript, and Python forced-drain regressions counted active handlers separately from queued waiters. All SDKs exposed a deadline-aware drain with an unknown-outcome result. | A process-level bound leaves fairness across workers, saturation recovery, and the disposition of external effects open. |
| Replay and inventory | Rust, Python, TypeScript, and Elixir rejected incomplete or unstable inventories, including inconsistent revision-bound tokens. Python surfaced corrupt stored values, and Elixir returned a decode error for malformed stored arguments. | An origin-scoped token binds the request origin string. Host-based replay executes application code with the host's authority. [Replay semantics](replay-semantics.md) |
| Decode and transport errors | Rust and Elixir Connect paths rejected malformed task actions before sending HTTP. The Rust function macro handled missing typed arguments, and the Elixir worker rejected a malformed argument through the task protocol. | Mixed-version retained data needs schema, codec, key, migration, and refusal contracts. |
| WASM child runs | A child executed on a second worker over both the broker and HTTP transports. | The fixture leaves the policy for incompatible worker registries open. [Child-run tests](../runtimes/wasm-worker/tests/live_child_runs_test.rs) |
| Retry accounting | TypeScript avoided counting infrastructure version changes as application failures. TypeScript and Python cleared process-local retry counts after losing acquisition. | A run-wide attempt budget requires durable policy and failure records that survive worker replacement. |

Local runs also covered formatting, engine state-machine and fault tests, Rust SDK tests, TypeScript tests and typechecks, and Python tests and compilation. Live and explicitly ignored scenarios required separate execution. Regenerate counts and logs against the source revision being considered for release.

## Open release conditions

- Select the broker topology, retention limits, permission model, clock assumptions, acceptable delay, and recovery objectives for the workload.
- Demonstrate principal-to-origin authorization, callback and listener ownership, and debug and repair permissions on each transport.
- Bind the retained schema, codec and key policy, mixed-version reader and writer behavior, rollback, and forced-exit reconciliation to the release artifacts.
- Verify run-wide retry accounting, parent and child cancellation, listener lifetime, fairness, saturation recovery, work age, and diagnostic retention under sustained load.
- Exercise backup, restore, leader loss, and reconnect on the intended deployment and retain the evidence needed to reconcile uncertain external effects.

The proposed contracts identify what a deployment must establish before treating these observations as release guarantees. [Lifecycle specification](lifecycle-spec.md)
