# Lifecycle model v1

[The reference machine](../tests/lifecycle_model/model.rs) defines the allowed
outcomes of a bounded origin history. Its version is independent of the
[wire format](../conformance/README.md) and the [lifecycle draft](lifecycle-spec.md).
It uses its own Rust records, guards and transitions. Only the
[integration tests](../tests/lifecycle_model_test.rs) import the engine driver.
Changes to allowed histories require reviewing the model version and examples.

## State and transitions

Each origin starts empty with a settlement counter of zero. Keys are local to
the origin. A pending promise arms its absolute deadline. A task holds at most
one alarm, for retry while pending or for lease expiry while acquired. A
commit applies the entire operation, including expiry and any resulting
obligations. A read which changes nothing takes effect at a fresh observation.

At the supplied workflow time, first settle **all** pending promises whose
deadline is at or before that time, sorted by deadline then ID. Timers resolve
and other promises become `rejected_timedout`, with empty value and
`settledAt` equal to the deadline. An explicitly resolved, rejected or
`rejected_canceled` outcome uses the request time and supplied value. Each
new terminal outcome takes the next origin-local `settlementSeq`. Settlement
fulfills the corresponding task, disarms its alarm and removes its outstanding
waits. A deadline takes precedence even on a conflicting operation.

The table assumes valid wire inputs, ordinary unversioned functions, a
5,000 ms retry interval and no execution limit. Rejections leave the
post-expiry state unchanged. Missing records give 404 unless stated otherwise.

| Operation | Guard and observable result | Additional committed effects |
| --- | --- | --- |
| `promise.create` | A timer with a target gives 400. Otherwise return the retained or new promise with 200. Retries retain original intent. | A new targeted root creates a version-zero task. A live task produces execute and arms retry, or arms only a future `workflow:delay`. Already due roots settle immediately and have no live offer. |
| `promise.get`, `promise.settle` | Return the promise with 200. Only pending promises can take a new settlement. | Get can commit expiry. A repeated settle returns the winner without another sequence or notification. |
| `promise.timeout` | Silent. A matching early wake re-arms the deadline. | An obsolete wake has no additional effect. Dispatch already handles due expiry. |
| `promise.register_listener` | Require an external promise, else 422. Return its record with 200. | Deduplicate pending registrations by address. Registration after settlement returns the record directly. |
| `promise.register_callback` | Require an external dependency and a targeted awaiter, else 422. Return the dependency with 200. | Deduplicate the wait while both roots are pending. A terminal dependency triggers resume immediately. |
| `task.create` | Require a targeted, non-timer action, else 400. An existing targetless root gives 422. Return task and root with 200 on acquisition or retained fulfillment. Other states give 409. | Atomically create if absent and acquire a pending offer. An already due task starts fulfilled without an attempt. |
| `task.get`, `task.acquire` | Get returns the task. Acquire needs a pending task at the supplied version and live root, else 409. Return task and root with 200. | Acquisition increments version, records PID and TTL, clears resumes and arms the lease. The first attempt is one. Release or revocation starts a new attempt at the next acquisition. |
| `task.heartbeat` | Batch status 200, including skips. Each item requires the current PID, acquired state, live root and exact version. | Matching items renew from request time using retained TTL, even after the deadline if revocation has yet to commit. |
| `task.timeout` | Silent. Require the armed phase, version and exact deadline. Early matches re-arm. | Due lease wakes remove ownership and return to pending without incrementing version. Due retry wakes keep the offer pending. Both issue execute and arm retry. |
| `task.release`, `task.suspend` | Require a live acquisition at the supplied version, else 409. Release returns 200. Suspend requires distinct external dependencies. Duplicates give 400 and missing or internal dependencies give 422. | Release issues a pending offer. Suspend returns 300 and keeps the lease if any dependency already settled. Otherwise register callbacks, disarm and suspend with 200. Resume keeps the attempt. |
| `task.halt`, `task.continue` | Halt a live task idempotently. Continue only a halted task. Return 200 or 409 on conflict. | Halt disarms. Continue offers the task again, preserving the attempt. |
| `task.fulfill`, `task.fence` | Require a live acquisition at the supplied version, else 409. Fulfill settles the same root and returns the winner. Fence targets a different same-origin ID and returns 200 with separate action status and optional child promise. | Fulfill and root settlement commit together. Fence runs a child create or settle under the parent's version guard. |

External promises have a target, a timer, `workflow:external=true` or
`workflow:scope=global`. A callback records a dependency. Settlement buffers a
deduplicated resume on an active task, ignores a fulfilled task or wakes a
suspended task with the trigger, a pending offer and a retry deadline. The
listener instead incurs an `unblock` carrying the complete winning promise.
These are separate obligations. Publication can follow the commit immediately
or during recovery. An exact duplicate publication is legal. Identical
outstanding execute offers can coalesce. The checker cannot distinguish a
duplicate from another send with the same destination, ID and version.

## Checking a trace

From the durable-nats project directory run
`mise exec -- rustup run stable cargo test -j 2 --locked --test lifecycle_model_test`.
A sibling integration test can declare `pub mod lifecycle_model;` and use
[Event](../tests/lifecycle_model/wire.rs) and [check](../tests/lifecycle_model/mod.rs).

| Input | Meaning |
| --- | --- |
| `Event::nats(start..=end, now, &request, response)` | Full JSON envelopes. Match kind and correlation ID. Pass `Some(&reply)` for a received reply. A missing reply is uncertain, except for recorded timeout dispatches which are known silent inputs. |
| `Event::connect(start..=end, now, method, &body, response)` | Method such as `"PromiseService/Get"`, camelCase ProtoJSON request with origin and `Some((http_status, &body))` or `None`. Parse 64-bit strings and project empty data and headers to protobuf defaults. |
| `Event::published(at, origin, address, &message)` | Timestamped execute or unblock message with its logical registered address. Capture all relevant publications for a drainage check. |
| `check(&events, None)` | Accept if some serialization explains every reply and observed publication. Pending obligations may remain. |
| `check(&events, Some(start..=end))` | All calls must have completed before this quiescent recovery interval. Supply the trace through its end. By then all committed publication obligations must have been observed. |

Use one monotonic event order for invocation, completion and publication.
Use distinct positions for ordered events. Overlapping closed intervals may
serialize in either order. A call becomes eligible when its invocation is no
later than the earliest outstanding completion. Search tries each eligible
event, cloning origin state and discarding branches with incompatible
observations. For a lost reply, it explores omission and execution. Bound
that interval by the last possible commit, extending it through later reads
if necessary. Pin a known commit to a point to test pre-commit publication.
Without such evidence a send during a call can follow an unobserved commit.
The supplied `now` is the chosen dispatch sample in milliseconds, independent
of event order. The checker does not infer an unknown server clock from
client receipt times.

Search is exponential and intended for short traces starting from empty
origins. Include every relevant writer and wake. Compare adjacent complete
retained maps separately with `model::retained`, including legacy inputs.
The retention interval spans the trace. Deletion, ID reuse and restoring
the sequence counter from storage are outside v1. Equality preserves state,
value including headers, settlement time and optional sequence, including
absence on pre-sequence records. A changed field or disappearance fails
even if a later snapshot is correct.

## Concrete correspondence and failure cases

| Implementation boundary | Failure exposed by the corresponding case |
| --- | --- |
| [Routing](routing.md) and [stream setup](../src/stream.rs) hash the request token to a durable partition. The envelope keeps the full origin. A scheduled request routes back through that origin. | A timer purge for a shared ID can remove another origin's timer if identity loses the origin. See [timer isolation](../tests/timer_origin_live_test.rs) and [routing vectors](../conformance/routing_subjects.json). |
| [Storage](../src/store.rs) and [blob reads](../src/state_blob.rs) use authoritative leader reads and a revision per origin. A changed snapshot must win a conditional save. | A lagging replica can return pending or absent after a successful settlement. See [freshness](../tests/origin_read_freshness_test.rs) and [competing saves](../tests/concurrent_cas_test.rs). |
| [Pipeline](../src/pipeline.rs) repeats a cached no-change read after eviction, discards failed mutations and retries conflicts with fresh state and a fresh transport clock sample. | A stale cache can regress a read or expose an expiry whose save failed. See [failed save and race cases](../tests/terminal_outcome_race_test.rs). |
| [Dispatch](../src/handler.rs) projects [expiry](../src/promises.rs) before the requested action. A changed read commits the snapshot with its resulting intents before returning. | A lost save acknowledgement can leave a committed timeout. The next read must recover the same result and sequence. See [timeout reconciliation](../tests/terminal_outcome_race_test.rs). |
| [Scheduling](../src/protocol.rs) rounds up to whole seconds. [Task handling](../src/tasks.rs) checks the armed identity and workflow time again on delivery. | An early wake could revoke a live lease. An obsolete wake could revoke its replacement. See [task wake guards](../tests/task_state_machine_test.rs) and [timer recovery](timer-recovery.md). |
| [Outbox recovery](../src/recovery.rs) retries retained intent. The pipeline leases, publishes and conditionally clears it. | Death before sending can strand a parent. A failed clear can resend the same unblock. See [publication faults](../tests/pipeline_fault_test.rs) and [duplicate unblocks](../tests/terminal_outcome_race_test.rs). |
| [NATS serving](../src/server.rs) attempts the client reply then acknowledges the request separately. Retryable execution failures can cause redelivery. [Connect](../src/connectrpc/server.rs) maps the pipeline result to HTTP independently. | Missing replies do not establish rollback. Redelivery can repeat a request after its commit. See [redelivery](../tests/fault_intersection_test.rs) and [mixed transport reads](../tests/interop/connect_write_nats_read.rs). |

## Coverage and limits

The [tests](../tests/lifecycle_model_test.rs) check both serial orders of
fulfillment and revocation at equality. They vary heartbeat PID A or B,
heartbeat and wake versions 0 through 2, retry or lease wake, deadlines
19, 20, 21 and 31, and observation times 21, 30, 31 and 32. The initial
lease ends at 20 and a matching renewal moves it to 31. The takeover case
checks the previous acquisition after version two is issued. Fulfill carries
a version only. The PID check belongs to heartbeat. No caller authentication
or external effect fencing follows from this result.

The examples assume representable times and counters, a trustworthy dispatch
sample and a functioning publisher during the declared recovery interval.
They check finite traces. They establish neither an unbounded proof nor
eventual progress under arbitrary failures. Core NATS publication alone
cannot establish receipt by a listener.

| Surface | Independent check | Examples or implementation cases | Broker case to run separately |
| --- | --- | --- | --- |
| Promise creation, get, settle and expiry | Origin isolation, retained equality, tied deadlines, delayed and immediately due roots, lost replies and transient stale reads | [Wire scenario](../conformance/wire_scenario.json), [sequence](../tests/settlement_sequence_test.rs), [legacy records](../tests/record_compat_test.rs) | [Connect write and NATS read](../tests/interop/connect_write_nats_read.rs), [reverse direction](../tests/interop/nats_write_connect_read.rs) |
| Task create, get, acquire, heartbeat, release, lease and retry wake, fulfill | Version, owner, deadline, attempt, takeover and settlement guards | [Wire scenario](../conformance/wire_scenario.json), [attempts](../tests/task_attempt_test.rs) | [Cross-transport race](../tests/terminal_outcome_race_test.rs), [timer isolation](../tests/timer_origin_live_test.rs) |
| Listeners, callbacks, suspend, resume, halt, continue and fence | Buffered and immediate resume, execute and unblock obligations, duplicate send, failed drainage, child action status | [HTTP translation](../conformance/http_translation.json), [task states](../tests/task_state_machine_test.rs) | [Listener delivery](../tests/listener_delivery_test.rs), [HTTP parity](../tests/connectrpc_parity_test.rs). No dedicated halt, continue or fence broker claim. |
| Version declarations, worker announce, parking, execution limits and charged release retries | Unmodeled. Plain attempt count and unversioned lease transitions only. | [Admission](../tests/version_admission_test.rs), [retry policy](../tests/task_retry_accounting_test.rs), [execution limits](../tests/lease_limit_test.rs) | [Worker routing](../tests/version_admission_live_test.rs), [retry replacement](../tests/retry_accounting_live_test.rs) |
| Cancellation request, get, ack, reconcile and run inspection | Only direct `rejected_canceled` settlement. No propagation, worker notice or reconciliation. | [Cancellation vectors](../tests/cancel_wire_vectors_test.rs) | [Cancellation round trip](../tests/cancel_connect_live_test.rs) |
| Signal send, receive, receipt, bind and close | Unmodeled inbox ordering, deduplication, expiry and rollover | [Signal vectors](../tests/signal_wire_vectors_test.rs) | [Signal round trip](../tests/signal_connect_live_test.rs) |
| Compensation begin, action report, intervention open, resolve and get | Unmodeled settlement refusal, interruption and action replay | [Compensation vectors](../tests/compensation_wire_vectors_test.rs) | [Compensation round trip](../tests/compensation_connect_live_test.rs) |
| Schedule create, get, search, delete and timeout | Unmodeled cron occurrence identity, catch-up, deletion and redelivery. Absolute promise deadlines and delayed task offers are covered. | [Wire scenario](../conformance/wire_scenario.json), [schedule states](../tests/schedule_state_machine_test.rs) | [Catch-up](../tests/schedule_catchup_live_test.rs) |
| Promise and task search, discovery, debug controls, restore and migration | Unmodeled inventory tokens, capabilities, time travel, retention changes and repair | [Search](../tests/search_test.rs), [compatibility](compatibility.md) | [Discovery](../tests/engine_discovery_test.rs), [legacy timers](../tests/timer_origin_live_test.rs) |

The offline comparison replays selected lifecycle examples through
[SimEngine](../tests/simulation/engine.rs) and the production request pipeline
with in-memory storage, clock and publication. It checks actual replies,
adjacent retained promises, selected timer messages and execute/unblock
publications. The history adapter projects status, nested fence status,
promise and task records. It omits preloads, error text, arbitrary malformed
wire inputs and unsupported extension fields. Synthetic Connect histories
check the projection. The [broker replay](../tests/interop/connect_write_nats_read.rs)
also checks an actual NATS create, Connect settlement, conflicting NATS retry
and reads before and after engine replacement. It uses observed record times
for the creating and settling calls. Later calls use the settlement time
because they only observe that already terminal record. Running this target does not run HTTP, JetStream,
replica, election, clock synchronization or SDK tests.
