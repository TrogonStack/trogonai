# Durable execution lifecycle specification

**Draft version 0.1.0.** This document specifies origin-scoped promise creation, task acquisition, lease expiry, takeover, and fulfillment through the server's broker and HTTP APIs. This document has its own version, independent of the wire API version. Changes to these rules require corresponding examples and evidence.

## Identity and time

- The server looks up promises and tasks by origin and ID. A task associated with a promise uses the promise ID. A version identifies the current task offer or acquisition within that identity.
- A root is live at time `t` when its state is pending and its promise deadline is strictly greater than `t`. Dispatch projects due promise expiry before applying the operation. Reads can therefore commit expiry, including expiry of other pending promises in the same origin.
- A lease deadline makes a matching timeout eligible to revoke an acquisition. Until revocation commits, the current acquisition can still renew or fulfill a live root. A deployment that needs a wall-clock cutoff for external effects requires a separate fence at the effect boundary.

[Origin dispatch](../src/pipeline.rs) · [Expiry projection](../src/promises.rs) · [Task handlers](../src/tasks.rs)

## State transitions

| Input | Guard and result |
| --- | --- |
| Create promise | A valid create for a retained ID returns its current record. The original parameters and creation intent stay in effect even when the retry sends different values. Creating a new live promise with a target also writes a pending task at version zero. If dispatch is due, the same transition records execute intent. A future dispatch date arms a retry wake. |
| Acquire task | The root must be live, and the task must be pending at the supplied version. A versioned task also requires an exact `workflow:fn` plus `workflow:fn-version` match in the worker declaration; otherwise the engine returns a non-mutating `version_mismatch` conflict. Acquisition increments the version, stores the worker PID and TTL, and arms the lease. The response carries the acquired task and its root. |
| Renew lease | The root must be live, and the task must be acquired at the supplied version by the supplied PID. Matching items extend their lease from the request time. The batch response can succeed with skipped items, so it provides no per-item confirmation. |
| Deliver lease wake | The wake must name the acquired task, its current version, and the exact armed deadline. A stale wake leaves the acquisition unchanged. A matching early wake re-arms the same deadline. A matching due wake moves the task to pending at its existing version, removes the owner, and records execute and retry timer intent in the same state transition. The replacement must acquire that offer, which increments the version. |
| Fulfill task | The root must be live, and the task must be acquired at the supplied version. The settlement action must be valid and name the same promise. The origin commit fulfills the task, settles the root, and records resulting timer and notification intent together. |

Acquire and fulfill return protocol status `404` for a missing task and `409` when the task exists but its state, version, or root fails the guard. A due lease wake and fulfillment may race. If fulfillment commits first, the wake is stale. If revocation commits first, the pending state rejects fulfillment at the old version. After takeover, the replacement's version fences the old fulfillment.

[Create and settlement](../src/promises.rs) · [Action validation](../src/handler.rs) · [Task transitions](../src/tasks.rs)

## Settlement sequence and task attempt

Two optional record fields let a reader order terminal outcomes and count task attempts across workers.

| Rule | Evidence |
| --- | --- |
| `settlementSeq` is absent until a promise settles. The first settlement in an origin gets 1, and each later settlement gets the next integer in the same origin. | `settlement_sequence_increases_in_settlement_order` in [settlement sequence tests](../tests/settlement_sequence_test.rs) |
| Settlement sequence is scoped to one origin. Numbers from different origins are not ordered. | `settlement_sequence_is_per_origin`, `settlement_sequence_does_not_order_across_origins` |
| Due timeouts are settled in `(timeoutAt, id)` order before numbers are assigned. | `batch_timeouts_assign_sequences_by_timeout_then_id` |
| Resolved, rejected, canceled, and timed-out promises all receive a number, including a promise created already expired. | `every_terminal_state_gets_a_settlement_sequence`, `immediately_timed_out_create_gets_a_settlement_sequence` |
| A record that was already settled before this field existed keeps no number, and no number is invented for it. | `settlement_sequence_skips_already_settled_records`, `pre_change_promise_record_decodes_without_settlement_sequence` in [record compatibility tests](../tests/record_compat_test.rs) |
| The number is exposed as `settlementSeq` on the promise record over both transports. | `settlement_sequence_is_exposed_on_both_transports` |
| `attempt` is absent until a worker first acquires the task. The first acquisition sets it to 1; a task created already fulfilled has no attempt. | `first_acquisition_starts_attempt_one` and `task_created_already_fulfilled_has_no_attempt` in [task attempt tests](../tests/task_attempt_test.rs) |
| A release or lease expiry ends the attempt without changing the number. The next acquisition increments it, including a re-acquisition through `task.create`. | `release_then_acquire_starts_next_attempt`, `lease_expiry_then_acquire_starts_next_attempt`, `task_create_reacquire_after_release_starts_next_attempt` |
| Suspend and resume keep the same attempt. Halt and continue also keep the same attempt. | `suspend_resume_keeps_same_attempt`, `halt_continue_keeps_same_attempt` |
| A duplicate acquire or a repeated `task.create` while the task is acquired does not change the attempt. | `duplicate_acquire_does_not_advance_attempt` |
| The attempt is exposed on the task record and in the acquire response over both transports. | `task_attempt_is_exposed_on_record_and_acquire_reply` |
| The engine advertises both fields through `engine.info` capabilities. | `engine_capabilities_include_settlement_sequence_and_attempt` in [settlement sequence tests](../tests/settlement_sequence_test.rs) |
| `engine.info` advertises `signal.inbox.v1` for the durable signal inbox. | `engine_info_advertises_the_signal_inbox_capability` in [signal inbox tests](../tests/signal_inbox_test.rs) |

## Commit and outcome reconciliation

State-changing operations in this slice use an origin revision check. A success returned by the server establishes that the operation found or committed the stated durable record. Publishing a notification, timer, or dispatch message can fail after the commit. Downstream progress depends on subsequent delivery of that intent. Broker acknowledgement and client response delivery are separate events. Clients may observe a transport error after the state has committed.

| Lost reply | Safe interpretation |
| --- | --- |
| Create | Read the origin and ID or send the create again using that identity. A returned record establishes which intent is retained. Compare the values relevant to the caller's intent before treating a retry as equivalent. |
| Acquire | An old offer can return `409` after the first acquire committed or after a different acquisition won. Look up the task and compare its state, version, and owner before proceeding. A read describes the state at observation time. Subsequent server mutations still require the matching version. |
| Fulfill | Read the root to recover any retained terminal outcome. A repeated fulfillment against the old acquisition can return `409` even when the original commit succeeded. The retained outcome is authoritative. |

Task version fencing protects engine state. To repeat an external effect after an uncertain interruption, use provider evidence that establishes what happened or a provider idempotency contract that makes repeating the same operation safe. A timeout, a version conflict, and a missing local receipt each leave the provider outcome unknown on their own.

[Origin commit and outbox](../src/pipeline.rs) · [Broker reply and acknowledgement](../src/server.rs) · [Replay and interrupted effects](replay-semantics.md)

## Signal inbox

The optional `signal.inbox.v1` capability adds a logical signal inbox whose
identity is `(inbox, signal, messageId)` and whose per-signal sequence is
assigned in the committing state write. The full contract is in
[signal inbox](signal-inbox.md).

| Rule | Evidence |
| --- | --- |
| Distinct message ids under one signal receive consecutive sequences and are each delivered once in sequence order. | `two_distinct_ids_under_one_signal_are_both_delivered_once_in_committed_order` in [signal inbox tests](../tests/signal_inbox_test.rs) |
| A retry with the same payload returns the original receipt and never delivers a second copy. | `retry_after_a_lost_reply_returns_the_original_receipt_and_delivers_once` |
| A retry with a different payload returns typed `conflict` plus the original receipt and changes no state. | `reusing_a_message_id_with_a_different_payload_returns_conflict_and_changes_nothing` |
| A send before the workflow starts is returned by the first receive without waiting. | `a_message_sent_before_the_workflow_starts_is_delivered_by_the_first_receive` |
| Concurrent senders receive distinct consecutive sequences and exactly one delivery each. | `two_racing_senders_get_distinct_sequences_and_exactly_one_delivery_each` |
| A new message id to a terminal logical run returns `workflow_finished` and stores nothing. | `a_new_message_to_a_finished_workflow_returns_workflow_finished_and_stores_nothing` |
| A send after its deadline returns `expired`; an accepted message that expires while queued is never delivered and its receipt reports `expired`. | `a_send_after_the_deadline_is_expired_and_queued_expiry_is_visible_on_the_receipt` |
| A full inbox or signal queue returns retryable `inbox_full` without consuming a sequence; consuming space allows the retry. | `a_full_inbox_returns_inbox_full_without_consuming_a_sequence_and_recovers_after_consume` |
| Rollover carries an unconsumed message exactly once; an explicit old-generation send returns `generation_closed` with the active generation. | `an_unconsumed_message_crosses_rollover_once_and_an_old_generation_send_is_rejected` |
| A predecessor bind keeps the inbox open when the predecessor root settles, and the successor receives the carried message once. | `predecessor_bind_hands_off_the_carried_message_to_the_successor` |
| Bind activates newer generations without consuming, is idempotent for the same task, rejects a different task, and cannot reopen a terminal inbox. | `bind_rules_enforce_generation_ownership_and_leave_consumption_untouched` |
| Terminal and rollover transitions wake waiting tasks so their next receive observes the typed outcome. | `close_wakes_a_waiting_task_and_its_next_receive_returns_workflow_finished`, `rollover_wakes_an_old_generation_waiter_for_receive_and_bind` |
| A delivered message retried after several rollovers returns the original receipt after terminal payload compaction and is not delivered again. | `a_delivered_message_retried_after_rollovers_returns_its_original_receipt_after_compaction` |
| The receive assignment is replay-stable, and a waiting receive suspends until a send wakes the task. | `receive_wait_suspends_the_task_and_a_send_wakes_it` |

## Proposed mutation receipt contract

Every externally callable mutation needs a durable receipt keyed by caller
intent, independent of the transport correlation ID. The receipt lets a caller
reconcile a lost reply without guessing from current state alone.

| Field | Meaning |
| --- | --- |
| `operationId` | Caller-owned idempotency identity scoped to the principal and origin. |
| `operationKind` | Canonical mutation kind, such as create, acquire, fulfill, schedule create, or schedule delete. |
| `intentDigest` | Digest over canonical operation kind, target identity, expected version, and semantically relevant payload. |
| `origin` | Authorized durable origin to which the intent belongs. |
| `state` | `accepted`, `committed`, `rejected`, `unknown`, or `expired`. |
| `commitRevision` | Origin revision that committed the state transition, when known. |
| `providerReceipt` | Provider-owned receipt or idempotency key for an external effect, when applicable. |
| `owner` | Principal and policy version that may inspect or reconcile the receipt. |
| `expiresAt` | Retention deadline after which the receipt cannot authorize a retry without explicit recovery. |

Canonical intent equality ignores transport correlation IDs and map ordering,
but includes all fields that change business meaning. A matching retry returns
the retained receipt and result. A conflicting retry with the same operation ID
returns a typed conflict without executing the mutation. A lost reply after a
commit is `committed` even when the caller did not observe the response. An
ambiguous provider effect is `unknown` until a provider lookup or an
idempotency contract resolves it. The engine must not turn `unknown` into a
fresh provider call merely because the local receipt is missing.

Receipts are authorized by the operation owner, retained through the declared
reconciliation window, and migrated with mixed-version preservation. The
acceptance matrix covers matching and conflicting retries, lost replies before
and after commit, expiry, owner refusal, provider lookup, idempotency replay,
and a receipt whose external effect remains unknown. This is a proposed
contract and is not release evidence until both transports and provider
integration paths implement it.

## Conformance evidence

| Rule | Existing evidence |
| --- | --- |
| Lease transitions, version checks, and response outcomes | [Task state-machine tests](../tests/task_state_machine_test.rs) · [Protocol fixtures](../conformance) |
| Early and stale wakes, failed revocation save, and rejection after committed revocation | [Fault-injected pipeline tests](../tests/pipeline_fault_test.rs) |
| Shared broker and HTTP behavior | [Transport parity tests](../tests/connectrpc_parity_test.rs) |
| Worker replacement, missing replies, and interrupted effect markers | [Live SDK recovery suite](../sdks/ts/test/workerRecovery.test.ts) |
| Mutation reply reconciliation and operator repair | [Lost-reply and worker-recovery tests](../sdks/ts/test/workerRecovery.test.ts) · [Repair rehearsal](../tests/repair_live_test.rs) |
| Timer publication and clock synchronization | [Timer publication tests](../tests/timer_publish_failure_test.rs) · [Clock synchronization tests](../tests/clock_sync_test.rs) |
| Restore rehearsal | [Historical fixture results](release-evidence-2026-11-19.md) · [Deployment acceptance criteria](release-gate.md) |

## Cross-boundary contracts

The transition rules above describe the engine state that this draft can
observe. The following guarantees require an explicit versioned contract or an
intended deployment receipt before they can become release promises.

| Boundary | Current contract and required evidence |
| --- | --- |
| Caller authorization | Origin syntax and physical partitioning are enforced. HTTP and broker requests still need principal-to-origin ownership, matching permissions, and allowed/forbidden proofs for callbacks, listeners, tasks, and debug operations. |
| Retry and outcomes | SDK retry counters are process-local. A run-wide policy needs durable failure count, policy identity, failure classification, and next retry date. Shared interruption, expiry, cancellation, rejection, and caller-timeout reasons need a versioned envelope and legacy migration. |
| Payload compatibility | `Value` carries opaque data and headers. Schema, codec, encryption-key, reader-range, migration, and refusal semantics need explicit metadata before mixed-version retained data can be admitted. |
| Replay authority | Ordinary SDK replay restricts engine requests while executing application code in its host process. Isolated diagnostics require immutable input, denied ambient authority, and a separate execution boundary. |
| Replay inventory | SDK replay scans consume a revision-bound `promise.search` inventory token and fail closed for missing or inconsistent metadata, truncation, and observable page instability. Status-wide inventory and deployment admission remain open. |
| Cancellation and admission | Cancellation records, worker acknowledgement, child propagation, and ordinary child-create fencing are implemented. Arbitrary-handler interruption still depends on cooperative worker checkpoints. Per-process concurrency bounds leave cross-worker fairness, lease-aware queues, and saturation recovery unspecified. |
| Listener lifetime | Identical listener renewal is idempotent. Distinct abandoned listeners still require an explicit unregister, lease, expiry, generation, or capacity policy before near-cap settlement evidence can become a release guarantee. |
| Timer and failure recovery | Timer reconciliation verifies retained broker records and repairs confirmed gaps fail-closed. Persistent-failure isolation, listener capacity, outbox progress, restore, leader change, and multi-node scheduling require the intended profile. |
| Deployment and release | Broker topology, readiness owner, retention, restore objectives, artifact identity, mixed-version evidence, authorization, and hosted receipts are deployment inputs. The offline gate remains local evidence until those inputs are bound to one packet. |

## Proposed release acceptance contract

Release acceptance is a binding over artifacts, protocol version, deployment
profile, and receipts. A local green gate is evidence only when every input is
identified and the required failure classes have an applicable result.

| Binding | Required receipt |
| --- | --- |
| Artifacts | Exact engine and SDK commits, build inputs, generated protocol artifacts, dependency locks, and executable digests. |
| First-party contract | Lifecycle specification version, wire version, schema/codec/key identities, and documented compatibility constraints. |
| Deployment profile | Broker topology, storage/retention, partitions, permissions, readiness owner, RPO/RTO, delay, and reconciliation objectives. |
| Compatibility | Mixed-version reader/writer, legacy record, migration, and rollback results for retained data. |
| Fault evidence | Real-broker failover, process loss, timer loss, persistent failure, admission saturation, cancellation, and lost-reply receipts. |
| Security | Principal-to-origin authorization, callback/listener ownership, debug/repair authority, replay mode, and denied-capability evidence. |
| Restore | Quiescence, retained inventory, validation, rollback, resume fencing, and provider-effect reconciliation receipts. |
| Operations | Status, consumer health, work-age thresholds, alert policy, diagnostic retention, and incident recovery evidence. |

Acceptance is `ready` only when required receipts are present, exact heads and
profile values match, and no applicable check is skipped or unknown. A receipt
may be marked not applicable only with a profile-bound rationale. Hosted,
cluster, provider, and restore evidence cannot be inferred from local tests.
Any artifact, profile, schema, authorization, or retained-data change starts a
new acceptance packet.

## Cancellation and child-lifecycle contract

Cancellation is a protocol of observable stages, not a single promise state.
The engine implements `cancel.request`, `cancel.get`, `cancel.ack`, and
`cancel.reconcile`, and retains one cancellation record per run for the root
record lifetime. See [cancellation](cancellation.md).

| Stage | Implemented contract |
| --- | --- |
| `accepted` | The caller records cancellation intent and the pending run settles as `rejected_canceled` in one origin revision. New normal child work is refused after this point. |
| `worker_observed` | The recorded lease holder's heartbeat item names the run. The record and the heartbeat notice carry the stage. |
| `acknowledged` | The recorded lease holder reports one bounded cleanup outcome and explicit effect certainty. This does not prove an external effect stopped. |
| `reconciled` | A caller records provider state as `no_effect`, `effect_kept`, or `effect_reverted` with evidence. |

Normal children receive the cancellation in the same origin revision,
recursively. Detached children remain independent and are reported
separately. A scheduled occurrence is its own root and is independent of its
schedule. A late cancellation cannot rewrite a committed result, and a late
result cannot settle a canceled run through the leased task path. Ordinary
child creates are fenced by `parent_canceled`.

The record retains the winner, reason, lease holder, worker acknowledgement,
effect certainty, child and detached summaries, and timestamps. Effect
certainty is separate from the promise state, so a canceled run with a pending
non-idempotent marker reports reconciliation instead of an authoritative
terminal outcome.

The engine implements `compensation.begin`, `compensation.action_report`,
`compensation.intervention_open`, `compensation.resolve`, and
`compensation.get`. Compensation is an engine-visible, SDK-executed phase,
not a new promise state. See [compensation](compensation.md).

| Phase | Implemented contract |
| --- | --- |
| `declared` | A leased writer records the original failure and action plan. Action ids map to reserved child ids outside the numbered journal sequence. |
| `running`, `waiting` | The SDK executes ordinary recorded children and reports progress. Waits use the same durable primitives as workflow code. |
| `needs_intervention` | A failed or unknown action has a structured intervention. An unknown outcome never counts as completed. |
| `completed` | Every action completed. The root settles once as `rejected` with the original failure value. |
| `compensation_failed` | At least one action failed. The original failure, all action outcomes, and the intervention are retained. |
| `interrupted` | Cancellation or the absolute root deadline won while compensation was open. Unfinished effects are not reported as a clean rollback. |

While compensation is open, every external root settlement path returns
`compensation_open`. The record survives later lease versions. Settled
action outcomes replay by action id and outcome. A different outcome on a
terminal or interrupted record returns `compensation_closed`, while
`compensation_action_outcome_conflict` is reserved for live records.
Operator resolution is idempotent across the retained intervention history
and never rewrites the original failure or earlier reports. An exact replay
returns the current record in every phase, including `completed`,
`interrupted`, and `compensation_failed`; a non-replay on a `completed` or
`interrupted` record returns `compensation_closed`. A terminal
`compensation_failed` record accepts acknowledgment of its open
intervention: `mark_completed` and `mark_failed` are accepted even when
`allowedResolutions` does not list them, any other resolution must be
allowed, a non-replay `retry` is refused, and an unsettled action needs a
definite `actionOutcome`. `actionOutcome: "unknown"` is rejected with 400
`invalid_resolution` in every phase. Provider idempotency, effect lookup,
and effect claims remain the application's responsibility.

Authenticated principal binding and cancel-specific permissions remain
unimplemented. The cancellation requester is caller-supplied and marked
unauthenticated until the identity work lands.

## Proposed admission and fairness contract

Per-process handler limits protect one worker, but deployment fairness requires
an engine-level budget and a queue policy that does not let one origin consume
all leases or acknowledgement capacity.

| Boundary | Contract |
| --- | --- |
| Admission scope | Declare whether limits apply per origin, function, worker, partition, or deployment, and expose each budget in status. |
| Queueing | Work waiting for local capacity must remain pending without holding a lease. A lease must not expire solely because a handler is queued. |
| Fairness | Use a defined allocation policy such as weighted round-robin or bounded per-origin shares. Record origin, function, queue age, and dispatch reason for each admission decision. |
| Saturation | Refuse or defer new work with a typed overload result when the declared budget is full. Do not silently grow queues without a bounded age or storage policy. |
| Recovery | Reconnect, worker replacement, and lease expiry preserve the budget and do not allow duplicate active handlers beyond the declared limit. |

The acceptance matrix must cover one noisy origin with a slow handler, multiple
origins with burst traffic, worker replacement, reconnect, a queued lease near
expiry, and recovery after saturation. It records active handlers, queued work,
oldest runnable age, lease age, memory, dispatch order, and overload outcomes.
The current per-process SDK bounds and broker acknowledgement window are
evidence for local capacity only, not this deployment-wide contract. The
read-only `durable-nats status --all` report exposes the finite acknowledgement
capacity sum, `ackCapacityUnknown` when a consumer has an unlimited or unknown
limit, and `ackSaturated` when a finite consumer is full. These fields make
broker pressure observable without choosing the deployment budget or claiming
fairness.

## Proposed drain and forced-exit contract

Worker shutdown is a lifecycle protocol across intake, heartbeats, handlers,
engine leases, and downstream effects.

| Stage | Required behavior |
| --- | --- |
| Intake stop | Stop new deliveries and acknowledge the drain start before the deadline begins. |
| Cooperative drain | Keep ownership and heartbeats for admitted handlers while they finish or explicitly release. |
| Deadline | Return a typed result with active handler identities, heartbeat state, and whether any effect outcome is unknown. |
| Forced exit | Retire heartbeat loops, abort remaining handlers, and preserve the task as pending/acquired according to the engine fence. Never report a safe retry for an unknown provider effect. |
| Replacement | A successor may acquire only after the prior lease or generation is fenced. It reconciles any retained interruption or provider receipt before invoking work again. |
| Detached children | Children declared detached outlive parent drain under their own policy and are visible to status and reconciliation. |

The acceptance matrix covers normal drain, queued work, active handler, heartbeat
loss, deadline expiry, forced exit, worker restart, late fulfillment, and a
provider effect whose receipt is missing. It records intake stop, heartbeat
retirement, task state, active identities, effect certainty, and replacement
behavior. This is a proposed contract and is not release evidence until the
engine-side reconciliation and provider receipt paths are implemented.

## Complete-inventory contract

A replay or deployment verdict that claims completeness needs an inventory
boundary stronger than a sequence of paginated reads.

The `promise.search` path now exposes this boundary as a revision-bound
inventory token. The token travels over both transports, and all four SDK
replay summaries validate it before accepting a complete scan. The token binds
the request origin string and reader, but the current protocol has no
authenticated principal field. `status --all` now emits a bounded inventory
token witness with the bucket, filter, revision, key digest, count, expiry,
truncation, and uncertainty. A later run may pass `--inventory-token` to
compare the prior revision and key digest, while deployment admission still
lacks an authenticated binding.

| Boundary | Required rule |
| --- | --- |
| Snapshot | The server issues a snapshot or inventory token that pins the visible origin-key set and its revisions for the entire scan. |
| Token binding | The token records bucket identity, stream revision, filter, page size, expiry, and reader authorization. |
| Mutation during scan | Writes after the snapshot are either outside the verdict and reported as newer work, or invalidate the token. They must not be silently omitted. |
| Pagination | Every page carries a cursor bound to the token. Duplicate, missing, out-of-order, or expired cursors fail closed. |
| Completion | A complete verdict includes the token digest, ending revision, scanned key count, corruption count, and explicit newer-work marker. |
| Deployment use | `safe_to_deploy` is true only when the token completed, no corruption or newer work exists, and every report is compatible. |

The token is not a retained server-side snapshot. It is a digest and revision
witness that invalidates when the matching inventory changes. An unchanged
revision and digest protect the paginated `promise.search` inventory. The
status witness records the bounded scan receipt, while deployment admission
still requires a server-accepted boundary. The acceptance matrix covers
inserts, deletes, rewrites, page replay, token expiry, authorization changes,
and a deployment decision while newer work arrives. This contract is
implemented for replay and status reporting, but it is not release evidence
until authenticated admission and the intended deployment profile are
exercised.

## Run-wide retry accounting

The engine retains one optional retry envelope on a task. A worker commits a
retry decision by releasing the task with a `retry` object. The engine charges
the attempt and writes the envelope in the same origin revision as the pending
transition, its execute intent, and its retry timer. A replacement worker reads
the retained envelope from the task record and acquire reply. Exhaustion stays
the SDK's responsibility: the engine exposes the count and never settles a task
because a budget is spent.

| Field | Meaning |
| --- | --- |
| `attemptCount` | Number of application attempts charged to the retained policy. The engine increments it; the worker never sends the new count. |
| `policyId` | Stable identity of the retry policy that owns the count. Written by the first charged decision and retained across worker replacement. |
| `failureClass` | Most recent classified failure. One of `business`, `infrastructure`, `lease_loss`, `cancellation`, `timeout`, or `unknown_provider_outcome`. |
| `nextRetryAt` | Engine-authoritative earliest retry time, computed from the engine clock and the worker's relative delay. |

The release request carries the decision as an optional `retry` object:

| Field | Rule |
| --- | --- |
| `policyId` | Non-empty, at most 256 bytes, and stable for the retained count. |
| `failureClass` | One of the six classes above. The worker classifies; the engine does not infer a class from lease loss or transport behavior. |
| `retryAfter` | Relative delay in milliseconds from 0 through 31536000000. The worker never sends an absolute due time. |

| Rule | Evidence |
| --- | --- |
| The first committed retry decision sets `attemptCount` to 1. A later decision with the same policy increments it. The count saturates instead of overflowing. | `retry_release_charges_one_and_writes_envelope`, `retry_release_increments_retained_count_for_same_policy`, `retry_count_saturates_instead_of_overflowing` |
| A decision naming a different retained `policyId` returns status 409 with `data.code` equal to `retry_policy_mismatch` and leaves the task unchanged. Policy migration is not provided. | `retry_release_policy_mismatch_is_typed_and_leaves_task_untouched` |
| `nextRetryAt` is the engine's `now` plus `retryAfter`, not a worker timestamp. | `retry_schedule_uses_engine_now_plus_the_worker_delay` |
| A task whose `nextRetryAt` is in the future has no execute intent, and `task.acquire` and `task.create` return 409 until the engine clock reaches it. The retry timer then publishes the execute intent without charging. | `retry_not_due_task_is_not_offered_until_the_engine_clock_reaches_it` |
| The envelope, release, execute intent, and retry timer commit in one origin revision. | `retry_release_commits_envelope_release_and_execute_intent_together` |
| The envelope is exposed on the task record and in the acquire reply over NATS and HTTP/Connect. | `retry_envelope_is_exposed_on_record_and_acquire_reply_over_both_transports` |
| `engine.info` advertises `task.retry_accounting.v1`. | `engine_capabilities_include_retry_accounting` |
| A record written before the envelope existed decodes with no envelope and keeps acquiring and releasing as before. | `pre_change_task_record_decodes_without_retry_envelope`, `pre_change_task_release_and_acquire_do_not_invent_an_envelope` |
| Malformed decisions are rejected: empty or overlong policy identity, unknown failure class, missing class, negative, fractional, string, or excessive delay. | `retry_decision_rejects_malformed_wire_input`, `retry_decision_vectors_match_engine_reader` |
| Exhaustion does not settle the promise or enqueue a terminal engine outcome. | `retry_accounting_never_settles_the_promise` |

| Transition | Charges an application attempt | Effect on the retained envelope |
| --- | --- | --- |
| `task.release` with a valid `retry` decision | Yes, exactly one | Writes or increments `attemptCount`, retains `policyId`, replaces `failureClass` and `nextRetryAt`. Evidence: `retry_release_charges_one_and_writes_envelope`. |
| `task.release` without `retry` | No | Unchanged, including an already retained envelope. Evidence: `plain_release_leaves_retry_envelope_absent`, `plain_release_preserves_an_existing_retry_envelope`. |
| `task.acquire` and `task.create` re-acquisition | No | Unchanged. Evidence: `acquisition_does_not_charge_retry_envelope`, `task_create_reacquire_does_not_charge_retry_envelope`. |
| Heartbeat | No | Unchanged. Evidence: `heartbeat_preserves_retry_envelope`. |
| Lease expiry and worker loss | No | Unchanged. Evidence: `lease_expiry_preserves_retry_envelope`, `lease_loss_does_not_charge_the_application_retry_budget`. |
| Suspend and resume | No | Unchanged. Evidence: `suspend_and_resume_preserve_retry_envelope`. |
| Halt and continue | No | Unchanged. Evidence: `halt_and_continue_preserve_retry_envelope`. |
| Transport redelivery of release or acquire | No | Unchanged; a committed release is fenced by task version. Evidence: `transport_redelivery_does_not_charge_twice`. |
| Retry timer delivery | No | Unchanged; only the execute offer is published. Evidence: `retry_not_due_task_is_not_offered_until_the_engine_clock_reaches_it`. |
| Fulfill | No | Retained on the fulfilled record. Evidence: `fulfillment_does_not_charge_or_clear_the_retry_envelope`. |

The acceptance slice fails an application once, replaces the worker, and
verifies that the next worker sees the retained count, policy, failure class,
and due time. A second live test loses a lease before and after a charged
failure and verifies that neither loss changes the envelope. Evidence:
`replacement_worker_reads_the_retained_retry_envelope`,
`lease_loss_does_not_charge_the_application_retry_budget`.

Still proposed and not implemented: mixed-version admission must refuse
writers that could overwrite the envelope or require a read-modify-write
migration that preserves unknown fields. Explicit policy migration is not
provided. The `workerEpoch` diagnostic field is not written. Engine-side
terminal settlement on exhaustion is not provided.

## Function-version admission and routing

A run or child may carry `workflow:fn-version`, an opaque deployment version
matching `[A-Za-z0-9_-]{1,64}`. The tag is independent of `workflow:version`,
which remains the `ctx.version` branch marker. A promise without the
deployment tag is legacy. The full routing contract is in
[Origin and worker routing](routing.md#function-version-admission-and-routing).

| Rule | Evidence |
| --- | --- |
| An invalid `workflow:fn-version` is rejected at promise creation with `data.code` equal to `invalid_function_version`, including nested task and schedule creation paths. | `function_version_tag_is_validated_at_promise_creation`, `nested_create_paths_reject_an_invalid_function_version` |
| `durable-nats versions check` does not count `workflow:fn-version` as a `ctx.version` marker. | `function_version_tag_is_not_counted_as_a_change_marker` |
| `task.acquire` takes an optional declaration of `(function, version)` pairs. A versioned task requires the exact `workflow:fn` and version pair; a missing or non-matching declaration returns 409 with `version_mismatch` and changes no task state. | `acquire_fence_refuses_a_missing_or_wrong_declaration_without_mutating`, `acquire_declaration_vectors_match_the_engine` |
| A legacy task ignores the declaration, so a worker serving legacy and versioned runs must declare both. | `legacy_task_ignores_the_worker_declaration` |
| A versioned execute intent uses `workers.<group>.<version>` and the worker queue group `<fn>.<version>`. The target tag is unchanged and the address is recomputed on every resume. | `versioned_task_routes_to_the_versioned_subject_and_parks`, `resume_recomputes_the_same_versioned_subject`, `suspended_v1_run_resumes_on_the_v1_subject` |
| A dispatched versioned task stays pending with its lease version unchanged and reports `parked.reason` equal to `version_unavailable`, the required function and version, subject, dispatch count, and last dispatch time on the task and through `run.inspect`. The reason means no compatible worker has claimed it, not that no capacity exists. | `versioned_task_routes_to_the_versioned_subject_and_parks`, `parked_task_reports_version_unavailable_and_announce_wakes_it` |
| `worker.announce` (NATS) and `WorkerService.Announce` (HTTP/Connect) re-offer matching parked tasks without storing a roster. One announce re-offers at most 256 tasks and reports `truncated`; repeated announces rotate. | `announce_wakes_matching_parked_tasks_and_keeps_the_versioned_subject`, `announce_reoffer_is_bounded_and_rotates`, `version_transport_vectors_preserve_declaration_and_announce` |
| A fixed 30 second backstop re-offers a versioned task when no announce arrives. Legacy tasks keep the configured retry interval. | `versioned_task_routes_to_the_versioned_subject_and_parks`, `untagged_task_keeps_its_subject_and_has_no_parking` |
| Declarations carry at most 256 pairs, and `run.inspect` reports at most 256 parked tasks with `truncated` set when more exist. | `declaration_lists_are_bounded`, `inspect_parks_are_bounded` |
| A pre-change task record decodes with no parking and keeps acquiring and releasing as before. | `pre_change_task_record_decodes_without_parking` |
| `engine.info` advertises `task.version_admission.v1` and `task.version_routing.v1`. | `engine_advertises_version_admission_and_routing` |

Out of scope: worker rosters, operator adoption of existing runs, dynamic
registration after worker start, and version ordering.

## Proposed shared outcome envelope

Result APIs should expose one versioned outcome envelope while retaining
language-specific exception types as adapters. The envelope preserves durable
identity and the reason needed to reconcile a lost reply.

| Field | Values and meaning |
| --- | --- |
| `schemaVersion` | Outcome envelope version. Readers reject versions they cannot interpret. |
| `promiseId` | Durable root or child identity used to recover the retained record. |
| `taskId` | Task identity when the outcome came from worker execution. |
| `durableState` | Server-settled state such as `resolved`, `rejected`, `rejected_canceled`, or `pending`. A local wait timeout never changes this field. |
| `reason` | Structured code and bounded detail for business rejection, server expiry, cancellation, interruption, caller deadline, legacy data, or unsupported outcome. |
| `callerDeadlineElapsed` | Whether the caller stopped waiting before observing a durable outcome. This is transport evidence and is not a server settlement. |
| `effectOutcome` | `none`, `confirmed`, or `unknown`. Interrupted or forced-exit effects remain `unknown` until provider evidence or an idempotency contract resolves them. |

Durable server state and provider-effect certainty are independent. A root may
be durably rejected while an external provider effect remains unknown. A caller
deadline may also elapse while the root later settles as resolved. SDK adapters
may map these combinations to native exceptions, but they must preserve the
envelope fields for callers that need reconciliation.

Existing settled records have no structured reason metadata. A compatibility
reader maps them to `schemaVersion: 0`, reason `legacy`, and effect outcome
`unknown` when the record cannot establish whether an external effect occurred.
It preserves current language-specific exception behavior during migration. New
writers must not overwrite a legacy record with a versioned envelope unless the
origin revision still matches. Mixed-version admission must either preserve
unknown fields through read-modify-write or refuse the writer.

The acceptance slice must cover business rejection, server expiry, cancellation,
caller wait timeout, forced worker exit, header-only interruption, a lost reply
after settlement, and a legacy settled record. Each case must assert durable
state, reason code, caller-deadline flag, effect certainty, and the language
adapter's public result. This section is a proposed contract and is not release
evidence until the envelope exists on both transports and all SDKs.

## Proposed listener lifetime contract

Listener delivery needs a durable registration identity separate from the
destination address. The address-only operation is currently idempotent for an
identical pending registration, but it cannot distinguish an abandoned wait
from a newer wait that reuses the same address.

| Field or operation | Contract |
| --- | --- |
| `listenerId` | Caller-owned opaque identity scoped to the awaited promise. Re-registering the same identity is idempotent. |
| `generation` | Monotonic registration generation used to fence a late unregister or settlement from an earlier wait. |
| `expiresAt` | Server-authoritative expiry for the registration. An expired listener is removed before settlement fan-out. |
| `promise.unregister_listener` | CAS-removes one identity and generation. A stale generation is a no-op or conflict according to the selected API policy. |
| Capacity | Registration refuses new distinct identities once the origin or promise budget is reached. The refusal is durable and must not leave an outbox entry. |
| Settlement | Fan-out includes only live registrations at the committed generation. Delivery failure retains the outbox entry for retry and does not resurrect an expired registration. |

Legacy address-only listeners need an explicit migration mode. The engine may
map them to a synthetic generation-zero identity while preserving current
delivery, or refuse new legacy registrations after a declared cutoff. It must
not guess ownership from the address or silently delete retained listeners.

The acceptance slice registers two identities, renews one, unregisters the
other, advances time past expiry, and settles the promise while a late delivery
and a stale unregister race. It asserts bounded retained state, exactly one
live fan-out, retryable delivery failure, and no resurrection after expiry. This
contract is proposed and is not release evidence until the wire and SDKs expose
the identity and generation fields.

## Proposed payload compatibility contract

`Value` currently carries opaque data and headers. A retained value needs
explicit provenance before mixed code, codec, or key versions can safely read
and rewrite it.

| Field | Meaning |
| --- | --- |
| `schemaId` | Application payload schema identity and major version. |
| `codecId` | Encoding and decoding algorithm, including canonicalization rules. |
| `keyId` | Encryption or signing key identity when the value is protected. |
| `writerVersion` | Runtime that produced the value and its migration capabilities. |
| `readerRange` | Declared reader versions known to interpret the value without migration. |
| `digest` | Digest over the canonical envelope and payload bytes for corruption and provenance checks. |
| `migrationId` | Explicit migration applied to the value, when a reader rewrites it. |

Admission checks all metadata before a workflow transition mutates state. An
unknown schema, codec, key, or reader range fails closed and preserves the
original bytes. A reader must retain opaque fields it does not understand when
performing a read-modify-write. Key rotation uses dual-read and single-write
only after the new key is admitted, and the old key remains available until
all retained values have migrated. A migration changes the digest and records
its migration identity in the same origin revision as the rewritten value.

Mixed-version deployment must refuse a writer that cannot preserve an envelope
it does not understand. A branch or context version is not schema proof, and an
argument digest alone does not prove decodability. Legacy values without this
metadata require an explicit legacy reader mode and cannot be silently promoted
to the new compatibility contract.

The acceptance matrix must cover old reader/new writer, new reader/old writer,
unknown codec, unavailable key, key rotation, malformed metadata, digest
mismatch, migration retry after a lost reply, and a reader that observes an
unsupported future field. Each case must assert no partial state mutation and
the exact refusal or migration receipt. This is a proposed contract and is not
release evidence until the envelope and mixed-version admission exist.

## Proposed origin authorization contract

Origin syntax and physical key partitioning do not establish caller authority.
The deployment must select one principal source before accepting multiple trust
domains.

| Boundary | Contract |
| --- | --- |
| HTTP | A trusted gateway or engine authentication middleware supplies the principal. A request-supplied origin is treated as a requested resource and is authorized against that principal. Arbitrary headers are not identity. |
| Broker | The broker account or authenticated connection identity supplies the principal. Subject permissions must prevent a caller from publishing requests or replies for an origin it does not own. |
| Single-tenant mode | An explicit deployment setting may bind every request to one configured origin. This mode is safe only when the broker account and HTTP listener are isolated for that tenant. |
| Callbacks and listeners | A destination is admitted only when its owner is authorized for the awaited origin. Delivery address syntax does not grant ownership. |
| Debug operations | Debug and repair capabilities require an operator principal or an explicitly isolated debug deployment. A server-wide boolean is not a multi-tenant authorization policy. |

Authorization runs before state reads, outbox creation, listener registration,
or debug mutation. Refusal must not reveal whether a foreign origin exists.
Principal-to-origin grants are evaluated at every mutation, and a grant change
does not retroactively rewrite retained state. The audit identity, decision,
origin, and authorization policy version belong in the operation receipt without
including credentials.

The acceptance matrix must cover an allowed origin, a foreign origin, a missing
principal, a callback or listener owned by another principal, task ownership,
debug start/stop/reset, repair, and matching broker account permissions on both
transports. It must also cover a principal whose grant is revoked between a
read and a mutation. This is a proposed trust contract and is not release
evidence until one authority owner and its deployment binding are selected.

## Proposed replay authority contract

Ordinary SDK replay is a trusted diagnostic that intercepts durable engine
requests, but the workflow body still runs in its host process. It must not be
advertised as an isolation boundary. A separate diagnostic mode is required
before replay may run untrusted workflow code or retained data from another
trust domain.

| Boundary | Required rule |
| --- | --- |
| Input | Replay reads an immutable, content-addressed journal and root snapshot. The input digest and SDK/runtime identity are recorded before execution. |
| Engine calls | Only an allowlisted non-mutating set of reads is available. Mutation, timers, listeners, debug, repair, and external callbacks are denied. |
| Ambient authority | Filesystem writes, network sockets, credentials, environment secrets, subprocesses, and host IPC are denied by the execution boundary, not only by SDK convention. |
| Time and randomness | Clock, randomness, process identity, and resource limits are deterministic or explicitly recorded. |
| Output | The result includes the input digest, code/codec identity, journal match verdict, denied-capability events, resource limits, and an explicit `trusted` or `isolated` mode. |
| Failure | Capability denial, malformed history, nondeterminism, and resource exhaustion fail closed and cannot produce a deploy-safe verdict. |

Trusted replay may continue to use the existing host process for local
diagnosis, but its receipts must say `trusted` and must not be used as proof of
isolation. Isolated replay requires a separate process or sandbox whose policy
can be inspected and tested independently of application code.

The acceptance matrix must exercise a workflow that attempts filesystem,
network, credential, subprocess, and mutation access. It must assert denial,
retained input immutability, deterministic output, bounded resource use, and a
distinct isolated receipt. A positive replay match alone is not deployment or
security acceptance.

## Proposed restore and disaster-recovery contract

A restore is an engine operation with a consistency boundary, not a file copy.
The receipt must identify the captured inventory, the recovery point, and the
conditions under which writers and workers may resume.

| Boundary | Required rule |
| --- | --- |
| Quiescence | Stop or fence request writers, workers, timer publishers, outbox sweepers, and external-effect dispatch before capture. Record the last accepted request and consumer acknowledgements. |
| Retained inventory | Capture origin roots and chunks, workflow and KV streams, consumers, scheduled timers, manifests, receipts, configuration, schema/codec/key identities, and the exact artifact that reads them. |
| Consistency | Every captured object carries a digest, revision or stream sequence, and source timestamp. A mixed point-in-time inventory is rejected unless the receipt records the allowed loss window. |
| RPO/RTO | Declare the maximum accepted loss and restore time before relying on the backup. Report the observed recovery point, restore duration, and work that needs reconciliation. |
| Rollback | Validate the restored inventory in isolation before publishing it. A failed validation leaves the original deployment authoritative and prevents partial promotion. |
| Resume | Resume writers only after schema, authorization, stream, consumer, timer, and receipt checks pass. Stale workers and timers must be fenced by the restored deployment epoch. |
| External effects | A restored journal does not prove provider state. Missing or ambiguous provider receipts remain unknown and require lookup, idempotency, or operator reconciliation before replay. |

The acceptance matrix must cover a committed result, pending task, acquired
lease, queued outbox, scheduled timer, consumer cursor, blob chunk, lost reply,
failed validation, rollback, duplicate restore, and an external effect whose
receipt is missing. It must assert no writer resumes against an unvalidated
restore and that the original deployment remains usable after a rejected
restore. This is a proposed contract and is not release evidence until the
intended topology and RPO/RTO are selected.

## Proposed deployment profile and readiness contract

Lifecycle guarantees are conditional on a named deployment profile. The release
receipt must bind the engine and SDK artifacts to the profile that carries
retained work.

| Profile input | Required declaration |
| --- | --- |
| Broker topology | Broker version, node count, placement, quorum, client routes, TLS/authentication, and account permissions. |
| Durable storage | Workflow and KV stream names, storage type, replicas, retention, payload limits, duplicate window, and backup destination. |
| Work partitioning | Partition count, origin routing rule, consumer names, acknowledgement limits, max-deliver policy, and worker placement. |
| Readiness owner | The component that declares startup ready, the checks it performs, and the degraded states it reports after startup. |
| Objectives | Maximum accepted request delay, data loss, restore time, lease takeover time, timer delay, and reconciliation window. |
| Dependencies | Schema/codec/key registry, authorization source, provider receipts, clock source, and observability sink. |

Readiness must verify stream and KV configuration, partition coverage,
consumer health, clock synchronization, authorization dependencies, and
recovery completion before accepting work. A process that is serving reads but
cannot safely mutate retained state is degraded, not ready. Readiness changes
must be observable without issuing workflow mutations.

The acceptance matrix must exercise a single-node loss, quorum loss, client
reconnect, unavailable partition, delayed consumer, stale timer, recovery-loop
failure, and return to healthy progress. Each case records successor election,
retained-read availability, fresh-work availability, duplicate effects,
reconciliation work, and the declared objective. The existing three-node
leader-cut rehearsal is evidence for its lab profile only and cannot select the
intended production profile by itself.

## Authoritative time contract

Workflow deadline decisions across NATS and Connect-RPC share one broker-authoritative deadline clock (`ServerClock::deadline_now() -> Option<i64>`), sampled on each dispatch attempt and CAS retry. The deadline clock is independent of the outbox lease clock (`ServerClock::now() -> i64`): it reads only JetStream KV probes against `WORKFLOW_STATE` paired with the process monotonic clock (`MonotonicMillis`), ignores host wall time, ignores request-stream delivery timestamps (`msg.info().published`), ignores ordinary request `workflow:debug_time`, and returns `None` rather than falling back to host time whenever authority is unready.

### Time roles

| Role | Clock source and boundary rule |
| --- | --- |
| Workflow expiry and timer resolution | `ServerClock::deadline_now()`. A pending promise with deadline `d` stays pending at `t = d - 1` (`t < d`) and settles once at `t = d` and `t = d + 1` (`t >= d`): `rejected_timedout` for ordinary promises and `resolved` for `workflow:timer` promises. |
| Task lease revocation and retry wake | `ServerClock::deadline_now()`. A wake matching the stored state, version, and armed `timeout_at = d` re-arms at `t = d - 1` (`t < d`) and fires at `t = d` and `t = d + 1` (`t >= d`). Until revocation commits, the current lease holder can still renew or fulfill a live root. |
| Scheduled cron fire time | Logical occurrence instant `fired_at` from the schedule cursor. Catch-up anchors occurrence identity, `created_at`, and `timeout_at = fired_at + promise_timeout` to `fired_at` without changing `deadline_now()` for unrelated promises or granting a live lease to an already-expired run. |
| Controlled debug tick | Explicit `--debug` `debug.tick` time `data.time` while debug mode is enabled. Ordinary NATS and Connect requests never override `deadline_now()`. |
| Outbox publication leases | `ServerClock::now()`. Uses the probe midpoint plus recent first-delivery offsets with local wall-clock fallback for `OUTBOX_LEASE_MS` (`5,000` ms) publication coordination, where JetStream `Nats-Msg-Id` and worker deduplication absorb duplicate sends. |

### Probe bound and policy limits

Each probe writes this process's reserved `clock.<id>` key in `WORKFLOW_STATE`, reads back the server-stamped `entry.created` (`server_millis`), purges the probe subject, and verifies stable `KV_WORKFLOW_STATE` stream authority (`stream_created_nanos` and clustered Raft `leader`) before and after the round trip.

- **Conservative lower bound**: The KV leader stamped `server_millis` at an unknown local monotonic instant in `[sent, received]` (`received >= sent`). The deadline clock uses `offset_ms = server_millis - received`, returning `deadline_now(now) = server_millis + (now - received)`. True broker time at `now` lies in `[deadline_now(now), deadline_now(now) + uncertainty_ms]`, where `uncertainty_ms = received - sent`, so a deadline is never declared reached before the broker clock has reached it.
- **Host skew independence**: Constant or stepped host wall-clock offsets in either direction do not shift `deadline_now()` because host wall time is never read.
- **Maximum probe uncertainty**: `DEADLINE_MAX_UNCERTAINTY_MS = 1,000` ms (`PROBE_TIMEOUT / 5`, derived from the `5,000` ms `PROBE_TIMEOUT`). Probes with `0 <= uncertainty_ms <= 1,000` ms are accepted; probes with `uncertainty_ms >= 1,001` ms (or `received < sent`) are rejected as `ExcessiveUncertainty` so a round trip stalled across a multi-second pause inside `PROBE_TIMEOUT` cannot introduce multi-second deadline lag.
- **Maximum sample age**: `DEADLINE_MAX_SAMPLE_AGE_MS = 65,000` ms (`2 * PROBE_INTERVAL + PROBE_TIMEOUT`, derived from the `30,000` ms `PROBE_INTERVAL` and `5,000` ms `PROBE_TIMEOUT`), where `age_ms = max(0, now - received)`. Samples with `age_ms <= 65,000` ms remain usable across a single failed periodic probe while the next scheduled probe completes; samples with `age_ms >= 65,001` ms become `StaleSample` and return `None`.

### Readiness states and diagnostics

`ServerClock::deadline_diagnostics()` reports `state` (`Healthy`, `Degraded`, or `Unready`), `deadline_now_ms`, conservative `offset_ms`, `age_ms`, `uncertainty_ms`, `failure_cause` (`NoSample`, `StaleSample`, `ExcessiveUncertainty`, `ProbeFailed`, `ProbeTimedOut`, or `LeadershipChanged`), and bound `authority`.

| Condition | Readiness and deadline clock behavior |
| --- | --- |
| Startup before valid probe | `Unready`, `deadline_now() == None`, `failure_cause = NoSample` (or `ProbeFailed`, `ProbeTimedOut`, `ExcessiveUncertainty` when the startup probe fails). Rejected excessive-uncertainty probes expose their observed `offset_ms`, `age_ms`, and `uncertainty_ms` without enabling `deadline_now()`. |
| Healthy probe | `Healthy`, `deadline_now() == Some(t)`, `failure_cause = None`, recording conservative `offset_ms`, `age_ms <= 65,000` ms, `uncertainty_ms <= 1,000` ms, and `authority`. |
| Probe outage | While a previously recorded valid probe remains within `DEADLINE_MAX_SAMPLE_AGE_MS`, a failed, timed-out, or excessive-uncertainty probe preserves that last valid sample, reports `Degraded` with the failure cause, and continues serving its conservative bound. Once `age_ms > 65,000` ms, readiness becomes `Unready` with `StaleSample` and `deadline_now() == None`, never local wall time. |
| Stale sample | `Unready` at `age_ms >= 65,001` ms with `failure_cause = StaleSample` and `deadline_now() == None`, retaining `offset_ms`, `age_ms`, and `uncertainty_ms` for inspection. |
| Delayed or early delivery | Transport wakes re-evaluate the stored version and exact deadline against `deadline_now()`. Stale wakes are no-ops, early matching wakes re-arm, and due matching wakes perform the fenced transition. |
| Leadership change and recovery | A change in `KV_WORKFLOW_STATE` `stream_created_nanos` or clustered Raft `leader`, a leaderless interval, a mid-probe authority change, or explicit invalidation immediately drops the prior sample (`Unready`, `failure_cause = LeadershipChanged`, `deadline_now() == None`) and requests an immediate resync. Only a fresh probe within `DEADLINE_MAX_UNCERTAINTY_MS` under a stable authority restores `Healthy` readiness. |

[Server clock](../src/clock.rs) · [Clock synchronization](../src/clock_sync.rs) · [Clock synchronization tests](../tests/clock_sync_test.rs)

Transport dispatch admission when `deadline_now()` returns `None` and multi-host replicated failover receipts remain separate integration and release-verification layers outside the clock module.

## Proposed timer reconciliation contract

Timer registrations are derived state whose durable intent lives in the origin
record. Reconciliation may recreate a confirmed-missing registration, but it
must not treat an unreadable or ambiguous broker state as absence.

| Condition | Required behavior |
| --- | --- |
| Missing registration | Compare the retained timer payload, subject, schedule, version, deadline, and origin before enqueueing one repair intent through the outbox. |
| Matching registration | Leave it unchanged and clear no durable intent that has not been acknowledged. |
| Mismatched registration | Preserve the retained origin state, report a conflict, and require explicit operator or migration policy. |
| Unreadable broker state | Fail closed and retry reconciliation later. Never create a replacement from a failed read. |
| Restore or leader change | Re-run bounded reconciliation after the restored consumer and scheduler state are authoritative. Use a shared claim so multiple engines do not duplicate repair work. |
| Stale wake | Re-evaluate origin, object identity, version, and deadline. A stale wake is harmless and must not advance the workflow. |
| Retention boundary | Declare the timer and stream retention needed to repair a missing registration. After that evidence expires, report unknown rather than asserting absence. |

The acceptance matrix covers missing, matching, mismatched, unreadable, stale,
restored, leader-changed, and duplicate reconciliation cases, including cron
catch-up and a timer whose publication succeeded before its clear operation was
lost. Each case records the origin revision, broker sequence, repair owner,
outbox result, and whether a duplicate wake was observed. This is a proposed
contract and is not release evidence until retention and multi-node scheduler
behavior are proven.

Before promoting this draft to a release contract, bind the transition rules to an independent model and exercise the same public cases on both transports. Measure delayed and lost wakes, clock skew, outbox recovery, and restore on the deployment profile that will carry retained work. [Release verification](release-gate.md)
