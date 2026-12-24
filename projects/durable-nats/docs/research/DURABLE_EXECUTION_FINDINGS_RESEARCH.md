# Durable execution findings

A worker can lose its connection immediately after a provider charges a card. The engine can establish who owned the task, which promise settled, and which deliveries remain due. Only the provider can establish whether the charge succeeded. These findings track the contracts on each side of that boundary.

The identifiers refer to the questions raised during the original investigation. Historical runs are identified in the fixture results. Links to tests identify reproducible cases in this tree. Running them against the intended release requires its own evidence packet. [Historical fixture results](../release-evidence-2026-11-19.md)

Each entry describes the evidence available at that point and the condition that would support a stronger guarantee. A controlled transport, an isolated broker, and a deployed service exercise different failure boundaries. [Lifecycle audit](DURABLE_EXECUTION_LIFECYCLE_RESEARCH.md) · [Lifecycle specification](../lifecycle-spec.md)

## DEX-001. Application retry budgets are worker-local

Losing a task lease can increment the task version even when the application never failed. The JavaScript worker separates those events when calculating the local attempt count. A replacement worker still needs persisted application failure counts, a policy identity and a due date to honor a run-wide retry limit. Recovery also needs a way to represent uncertain provider outcomes. [Worker retry tests](../../sdks/ts/test/workerRetry.test.ts)

## DEX-002. Origin selection needs an authenticated owner

An origin determines state placement and routing. A deployment that serves multiple principals needs an authenticated principal-to-origin mapping for each transport and each administrative operation. Acceptance should exercise permitted and denied access through the deployed service. [Routing](../routing.md)

## DEX-003. A replay verdict is narrower than a deployment gate

Replay can report that a workflow agrees with its retained calls. A deployment decision also needs a complete inventory of the runs the change affects. The SDKs detect explicit caps and some forms of page instability. A bounded inventory witness compares revisions and key digests. Deployment admission also needs a stable snapshot or equivalent completeness evidence across pages, bound to the authorized reader. Classify corrupt, unreadable and skipped histories explicitly. [Replay semantics](../replay-semantics.md) · [Pending-run replay](../../sdks/ts/test/replayPending.test.ts)

## DEX-004. Result waits must retire losing work

When one of a listener and a polling loop wins, the losing operation can keep a timer or subscription alive. SDK regression cases exercise cleanup after successful completion and deadline expiry. The result tests check the final unsubscribe count and whether polling resumes after the listener wins. [Result-wait tests](../../sdks/ts/test/handleResult.test.ts)

## DEX-005. Request and result-wait budgets need an end-to-end deadline

Pass one deadline through subscription setup, request, polling and cleanup. Giving each stage a new timeout can multiply the caller's total wait. The SDKs added bounded request and result paths. A local timeout after a mutation leaves the commit outcome unresolved. [Deadline tests](../../sdks/ts/test/localDeadlines.test.ts)

## DEX-006. Decoding failure can turn into ordinary data

An unreadable argument, result or recorded call needs an explicit decoding failure. Returning the raw value to application code makes a corrupt record indistinguishable from a valid input. SDK tests cover worker and replay paths. Supported payload versions, codecs and key availability also affect whether a new reader can handle old records. [Decode tests](../../sdks/ts/test/decodeFailures.test.ts)

## DEX-007. Workers sharing a queue need compatible registrations

Two workers serving the same queue can have different function registries. A child-run fixture exercises successful delivery and completion on a second worker through the broker and HTTP transports. A deployment still needs a policy for identical registries, capability-based routing, or refusing incompatible workers on startup. Check deployment overlap during rolling upgrades. [Child-run tests](../../runtimes/wasm-worker/tests/live_child_runs_test.rs)

## DEX-008. Result APIs need structured interruption

Callers need to distinguish a rejected workflow, an expired or cancelled promise, their own local deadline, and uncertainty about an external effect. The SDKs expose typed interruptions. A shared durable envelope needs to preserve the reason, effect certainty and compatibility with records written before that envelope existed. [Lifecycle specification](../lifecycle-spec.md)

## DEX-009. Listener registrations need a lifetime

Repeated renewal of an identical address is idempotent. Delivery and retry were exercised on a native broker. An abandoned waiter can still leave retained registration state. Specify who owns the registration, when it expires, how it is revoked and which generation wins if renewal races with expiry. [Listener delivery tests](../../tests/listener_delivery_test.rs)

## DEX-010. Parent cancellation and deadline ownership need a contract

The JavaScript worker uses the retained deadline on worker, client-local and nested paths. A parent cancellation can still race a child completion or a provider call. Specify propagation to attached children, detached-child behavior, treatment of a late result and who reconciles an ambiguous effect. [Root deadline tests](../../sdks/ts/test/rootDeadline.test.ts)

## DEX-011. Worker admission and fairness have different scopes

The SDKs provide a per-process limit on active handlers. A worker limit bounds local application execution. Shared admission, lease-aware waiting, and progress for healthy origins during saturation require separate measurements. Include queue residence time and oldest runnable work when testing that a configured limit has the intended effect. [Worker admission tests](../../sdks/ts/test/workerAdmission.test.ts)

## DEX-012. SDK shutdown needs a joined drain

A graceful stop must retire intake, admitted handlers and heartbeat loops. If the drain deadline expires, a handler may have called a provider and lost its local opportunity to record the result. The SDKs expose joined drains, and several implementations distinguish admitted handlers from deliveries still waiting for admission when reporting forced stops. Replacement and downstream reconciliation need deployment evidence. [Worker lifecycle tests](../../sdks/ts/test/workerLifecycle.test.ts)

## DEX-013. Replay and application authority

Ordinary replay invokes application code with the worker process's ambient privileges. SDK-level restrictions on workflow writes only govern calls through that SDK. Diagnostic replay of untrusted code requires an isolated host with immutable input and a restricted capability set. [Replay semantics](../replay-semantics.md)

## DEX-014. Branch versioning and payload evolution

A branch marker selects an execution path. It does not establish that a retained payload remains readable by the deployed decoder. Specify writer and reader versions, schema and codec identity, key availability, migration identity, and how old writers preserve fields they do not understand. [Removing version branches](../removing-version-branches.md)

## DEX-015. Restore must be accepted as an engine operation

One same-version, single-broker exercise recovered a committed result and a scheduled timer. A service-level restore must recover authoritative origin heads, referenced chunks, timer intent and retained read compatibility at a stated recovery point and within a stated time. Reconcile provider receipts before restoring workers' authority to perform effects. [Timer recovery](../timer-recovery.md)

## DEX-016. Deployment durability requires a verified broker profile

Record stream storage, replica count, retention, consumer settings, permissions, partition coverage, and the required response to loss of quorum. The historical results cover a request-stream leader loss on one host and one partition. Separate KV and consumer leader loss, reconnect and storage recovery have different consequences. [Specification research](DURABLE_EXECUTION_SPEC_RESEARCH.md)

## DEX-017. Mutations need operation-specific lost-reply semantics

A client may lose a reply after create, acquire, fulfill or schedule mutation commits. Reading authoritative state can confirm the intended operation when its identity and content survive. Reusing an identifier with different intent must be distinguishable from retrying the same request. The worker recovery suite exercises lost replies at the SDK boundary. Provider-side effects need their own receipt. [Worker recovery tests](../../sdks/ts/test/workerRecovery.test.ts)

## DEX-018. Task lease expiry depends on a committed transition

Passing a wall-clock deadline makes revocation due. A matching committed timeout transition changes ownership. A heartbeat or fulfillment can arrive around that transition. Verify early wakes, renewal, delayed delivery, stale versions and clock skew under the declared time policy. [Task state-machine tests](../../tests/task_state_machine_test.rs) · [Clock synchronization tests](../../tests/clock_sync_test.rs)

## DEX-019. Timer reconciliation after outbox clear

A successful timer publication can precede loss of the broker registration. Bounded reconciliation compares the retained timer intent to the broker record and repairs missing or mismatched registrations. An isolated broker exercise covered this case. Establish the repair interval, retention requirements and overdue behavior on the intended topology. [Timer recovery](../timer-recovery.md)

## DEX-020. Recovery needs isolation for persistent failures

A retryable failure can remain permanent in practice. Operator repair must preserve the original committed intent, expose which operation is blocked, and allow unrelated work to progress. Broker fixtures exercised repair and healthy-origin progress under a finite delivery limit. A separate case with two persistently failing origins and unlimited retries stalled healthy work. The deployment still needs a chosen retry limit, an observable repair queue and a recovery time objective. [Repair tests](../../tests/repair_live_test.rs)

## DEX-021. Telemetry needs to show progress and uncertainty

A reachable broker and a running consumer can coexist with overdue work. Inspect delivery and acknowledgement backlog together with lease ages, overdue timers, stranded outboxes, state size and scan completeness. A changing inventory makes an apparent zero backlog inconclusive. The operator needs thresholds tied to a workload's acceptable delay. [Status command](../../src/cmd/status.rs)

## DEX-022. Release acceptance needs evidence from the intended topology

Bind the engine and SDK artifacts to their protocol version, broker configuration, test exits, skips, operator evidence, and workload recovery objectives. Exercise process loss, mixed-version readers and writers, authorization, restoration and provider reconciliation. Laboratory results keep their documented scope across releases. [Release gate](../release-gate.md)
