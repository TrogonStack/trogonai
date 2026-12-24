# Durable execution lifecycle guarantees

A workflow crosses several independently failing boundaries. The engine commits an origin revision, the broker delivers work, the worker invokes application code, and a provider may perform an external effect. A successful response from one participant establishes only what that participant can observe.

| Handoff | State that survives | What remains uncertain |
| --- | --- | --- |
| Request to state | The engine conditionally replaces an authoritative origin head. A change may include the requested transition and the intent to publish subsequent work. | The caller can lose its reply after the revision commits. Check retained identity and intent before repeating a mutation. [Commit pipeline](../../src/pipeline.rs) |
| State to dispatch | The outbox retains unconfirmed publication intent and recovery can retry it. | Publication can succeed before the engine clears the outbox. An observer may receive duplicates. [Recovery](../../src/recovery.rs) |
| Dispatch to acquisition | A worker acquires a matching pending task version and arms a lease. | Delivery of an execute message alone establishes neither ownership nor application capacity. [Task state machine](../../src/tasks.rs) |
| Acquisition to external effect | Heartbeats maintain the current lease. A stale task version cannot commit over a replacement. | A stalled worker may already have called a provider. A state fence cannot retract that call. [Replay semantics](../replay-semantics.md) |
| Fulfillment to caller | The engine settles the task and its pending root in one origin revision. | Loss of the reply can leave the caller uncertain while an independent reader sees a terminal result. [Worker recovery](../../sdks/ts/test/workerRecovery.test.ts) |
| Retained state to restored service | Origin heads refer to state chunks and durable timer intent. | A compatible reader, a matching timer registration, live workers and reconciled effects are separate restore conditions. [Timer recovery](../timer-recovery.md) |

## Readiness and recovery

On startup the service initializes broker resources, subscribes to requests and starts recovery. A healthy request path can coexist with overdue timers, an incomplete partition assignment or a large outbox awaiting publication. A clock probe can also be unavailable during startup. Record readiness for each responsibility, then measure whether the oldest pending work advances under load. [Stream configuration](../../src/stream.rs) · [Status command](../../src/cmd/status.rs)

A recovery claim makes one process responsible for a batch during its lease. If a claimant fails, another process can take over. Record the oldest outstanding intent, time since last progress, claim age and retry class. A sweep interval alone sets no upper bound on recovery while the broker is unavailable or a queue grows faster than it drains. [Recovery](../../src/recovery.rs)

## Clocks, timeouts and retention

Caller deadlines bound local waiting. Promise deadlines become visible during engine processing. A lease wake carries the armed task version and deadline and can be re-armed if delivered early. A due, committed revocation fences the old task version. Cron catch-up has its own cursor and a budget for past occurrences. Conflating these clocks makes a client timeout look like a cancelled effect, or a scheduled wake look like an immediate change of owner. [Scheduling](../../src/schedules.rs) · [Clock synchronization](../../src/clock_sync.rs)

Persisted data includes root state, chunks, callback and listener registrations, scheduled intent and the metadata needed to interpret all of them. Retention policy must consider readers still using an older schema or key. Inspecting a run through normal engine operations can also advance time-dependent state. A read-only diagnostic inventory needs an explicit support and completeness contract. [Run inspection](../inspect-a-run.md) · [Replay findings](DURABLE_EXECUTION_FINDINGS_RESEARCH.md#dex-003-a-replay-verdict-is-narrower-than-a-deployment-gate)

## Acceptance evidence by failure class

| Condition | Evidence to collect |
| --- | --- |
| Request accepted, response unavailable | Read authoritative state independently. Distinguish the same intent, conflicting intent and unresolved outcome. |
| Worker leaves before completing | Establish who acquired the next version, whether the original worker can still settle, and how any external effect is reconciled. |
| Timer registration disappears | Retain the intended due time and observe repair, subsequent delivery and the resulting origin revision. Include startup recovery and overdue work. |
| A dependency remains unavailable | Show healthy origins making progress, bounded retry pressure and an observable operator repair path that preserves prior commitments. |
| A stop deadline expires | Identify admitted handlers and effects still outstanding, and show retirement of the old heartbeat before replacement takes over. |
| Upgrade or restore | Bind the reader and writer versions to the retained data, timer inventory, actual elapsed restoration time and acceptable data loss. Confirm that provider reconciliation precedes any unsafe retry. |

A passing isolated-broker exercise covers its declared process, storage and time assumptions. A release needs evidence from its chosen workload and topology. [Release gate](../release-gate.md) · [Findings and remaining contracts](DURABLE_EXECUTION_FINDINGS_RESEARCH.md)
