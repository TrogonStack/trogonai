# Verification plan and experiments

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md).

## What this plan proves

The research task executed source acquisition and documentation checks only. This document defines future experiments. Every experiment below is unexecuted. Existing regression names identify real public seams or source claims worth extending; their presence does not mean they passed in this task.

The adoption gate is observable behavior through the real dispatcher, registry, session runtime, journal, and host boundary. A mock that bypasses the authority or persistence seam does not prove the proposed feature. Use controlled providers and durable services to make faults deterministic without weakening the production contract.

## Preparation and receipts

Before any Rust build, read the repository's current build instructions and use its supported build tooling. Verify the exact source tree, and choose isolation without mutating work in progress. Verify the resulting code and evidence independently.

Each execution receipt should retain source HEAD plus the identity of any uncommitted changes, component/WIT identity where used, exact command and environment-variable names, actual subprocess exit code, complete private log path, hardware/OS/tool versions, fault schedule, and observed terminal state. Reference credentials only by variable name. A filtered log, a count of tests, or an interrupted test process is not a result.

Once implementation changes begin, reproduce the missing behavior with a failing public-seam test before fixing it. Keep failure evidence and do not weaken deadlines, coverage, bounds, or assertions to obtain green results. Follow the normal port verification gates for changed crates, including required Wasm portability checks and manifest validation. The current research does not pre-authorize publication.

## Existing test seams to reuse

| Existing source | Useful claim or fixture |
| --- | --- |
| [F23:44-109](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Versioned interrupted turn identity and accepted inputs across snapshot/withdrawal |
| [F23:110-187](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Poisoning on append failure, epoch takeover, exact append retry and conflict |
| [F23:257-321](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Input acknowledgement after successful durable append |
| [F23:490-598](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Cancelled persistence futures, checkpoint retry identity, snapshot/tail consistency |
| [F23:636-749](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Durable intent and immutable open-turn authority |
| [F23:810-849](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Explicit rerun retains ambiguity through snapshot and restart |
| [F23:899-983](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Input rebase without losing execution barriers or replaying ambiguous acknowledgement |
| [F23:1009-1143](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/tests/portable_session_journal.rs) | Recorded tool results prevent rerunning already completed calls |
| F24 | Retained guest handles cannot learn or guess successor epoch to append, checkpoint, or access blobs |
| `crates/platform/trogonai_harness_wasmtime_host/tests/guest_queue_crash_acceptance.rs` | Killed guest preserves acknowledged input order and consumes identities once |
| F26 | Built guest resource counts, provider lifetime and repeated lifecycle fixtures |
| F27 and its included owner modules | Owner cleanup, cancellation, bounded admission, and epoch journeys |
| F30 | Typed MCP owner/broker integration, cancellation and selection lifecycle |

Read the actual test bodies before extending them. Some acceptance files include supporting modules; an empty-looking root file does not mean there is no coverage.

## E1: Durable external input after total guest teardown

**Question:** can a callback be accepted and later consumed when the original session resource, guest store, and worker no longer exist?

Use a controlled external operation with one stable producer delivery ID. Start it through an actual admitted tool. Record dispatch acceptance. Release the original execution resource under the proposed suspension contract and verify which host owner retains the operation. Deliver the result while no guest exists. Kill and restart the accepting process after its durable acknowledgement but before worker activation. Reopen under a new claim, consume the pending result, and verify the engine sees the correct tool result exactly once at the logical input boundary.

Control: the same sequence without process loss must produce the same committed outcome. Negative control: an unknown operation callback must not create a session or provider request. A callback for an old epoch may be retained as evidence but cannot revive stale execution authority.

Acceptance requires a durable acceptance receipt, a fresh worker claim, stable transcript causality, no second tool dispatch, and no live guest/stream/claim leak. Failure is informative if current drop semantics cancel the operation; that establishes the missing owner transfer rather than justifying a test workaround.

## E2: Exact retry and conflicting payloads

**Question:** does an uncertain callback acknowledgement preserve one input identity across redelivery?

Inject a store response loss after persistence. Retry the same delivery ID and bytes, before and after restart. Require the original receipt and unchanged logical queue length. Retry the same ID with changed bytes and require a typed conflict before model or tool activity. Repeat after snapshot/checkpoint and near the input-retention bound.

Use identical text under two distinct producer IDs as a control: both legitimate events must be retained. This prevents an implementation from “solving” duplicate delivery by hashing the body. Also reuse an ID from a different producer and verify scope behavior follows the declared identity tuple.

Acceptance requires exact retry identity, conflict evidence, retained causality through compaction, and no admission after capacity exhaustion that would forget old replay identities.

## E3: Dispatch ambiguity and remote idempotency

**Question:** what happens at each side of the network boundary?

Inject termination after intent append but before send; after a dispatch attempt is recorded but before it reaches the service; after service acceptance but before the HTTP response; after the response but before local dispatch receipt; and after result acceptance but before terminal queue consumption.

The service fixture maintains an independently inspectable operation table keyed by host operation ID and payload digest. The test compares actual effect count with runtime receipts. Repeated exact dispatch must reuse that operation. A changed payload under the same ID conflicts. If the service intentionally omits idempotency/status support, require a visible indeterminate state and no automatic fresh dispatch.

Acceptance is not “the model eventually answered.” It is a proven relationship between intent, remote effect count, local receipt, completion, and reconciled uncertainty. Retain the first failure and actual test exits.

## E4: Writer takeover and stale handles

**Question:** can an old worker or guest publish after a new claim exists?

Pause worker A just before a journal append, before a provider call, before tool dispatch, and before observation publication. Let worker B acquire the successor claim. Release A and require the existing fences to reject its writes and effects where they have not already crossed the remote boundary.

Retain A's guest resources and try guessed successor cursors, checkpoint, blob reads/writes, and pending-event consumption through the public WIT/host paths. Combine this with a callback arriving during takeover. Then expire B or move the authority clock backward and verify fail-closed behavior without resetting recovery budgets.

Acceptance requires current-owner execution, durable pending input preserved, terminal evidence readable after takeover, and explicit reconciliation for any effect already sent by A. Reuse F24 rather than inventing a weaker in-memory fence test.

## E5: Deferral and transcript conformance

**Question:** do progress, child reports, callbacks, user steering, and cancellation interact consistently?

Create a pending tool operation, then deliver an unrelated subscription trigger, a child report, progress, user steering, and the operation's terminal result under controlled arrival orders. Test the declared application order, not only final text. Inspect the actual provider request transcript for answered-call pairing, synthetic-event provenance, retained user guidance, and absence of duplicate results.

Run the same admitted-input schedule through native and component/step-style hosts. If policy intentionally differs, encode the difference in expected behavior and product documentation. Kill the process while events are deferred and verify durable redelivery. Cancel during deferral, then deliver a late terminal event and require a deterministic terminal classification.

Acceptance requires no lost terminal result, no unbounded deferred queue, no accidental restart of stopped sessions, and no synthetic event interpreted as a model-originated command.

## E6: Subscription lifecycle and ordering

**Question:** can an established subscription survive idleness without losing ownership or admitting stale events?

Establish a subscription, settle its initial result, release idle execution state, and deliver sequenced events. Test duplicate identity, identical content under distinct IDs, out-of-order delivery within and beyond the reorder bound, final event before a delayed earlier event, cancellation before final, final before cancellation, callback after expiry, and callback after restart.

Verify admission against the host-owned subscription registry, not a tool name or transcript search. Check tombstone retention and cleanup. Force credential rotation or producer revocation and confirm the declared behavior without printing tokens. If independent events spawn children, fill the child budget and prove fair deferral or explicit rejection.

Acceptance includes exact lifecycle transitions, bounded retained receipts/artifacts, no events after local revocation being applied as active work, and cleanup evidence for remote orphans. A remote best-effort stop acknowledgement alone is insufficient.

## E7: RAP conformance and bounded security

**Question:** is the adapter interoperable at the declared surface without granting extra authority?

Use fixtures for discovery schemas, operation validation, 200 acknowledgement, alternative 2xx policy, 4xx refusal, 5xx retry policy, connection loss, result `text` versus `content`, missing result content, provider `call_id`, unknown callback type, multimodal ordering, malformed base64, and invalid media type. Test both invocation and callback authentication through the actual listener/middleware boundary.

Try cross-session group substitution, wrong producer, stale operation, closed subscription, changed payload identity, oversized encoded and decoded bodies, deep JSON, many content items, redirect to a disallowed destination, and concurrent callback floods. Assert no unauthorized provider request, tool execution, history append, journal access, or raw-body log.

For MCP interoperability, retain existing servers and cover initialize, tools/list, call, progress, cancellation, elicitation, URL interactions, resource update subscriptions, reconnect, and catalog/authentication generation changes as applicable. If the pilot supports less, fail explicitly for unsupported cases and retain that scope in the capability matrix.

Acceptance includes complete protocol receipts, preserved host admission, no implicit HTTP/credential capability in core, and no fallback that bypasses the adapter's authority rules.

## E8: Observation attach and reconnect

**Question:** can a client attach during streaming without losing or duplicating the boundary event?

Attach before and after each observation publication, during reasoning, during a pending permission offer, after a committed tool result, and after cancellation. Capture the replay snapshot/cursor and live suffix. Reconnect with the last acknowledged observation cursor, with a cursor from another session, beyond retained history, and after committed-history rewrite/compaction.

Acceptance requires ordered bounded observations, explicit cursor refusal where required, no duplicate effect execution, and no promotion of a UI acknowledgement into a work receipt. Redaction should be tested at the consumer/export boundary with a harmless synthetic secret marker, never a real credential.

## E9: Coding output isolation and integration

**Question:** can child work remain reviewable without mutating the parent's checkout automatically?

In a dedicated disposable repository, give parent and child separate workspaces based on a known revision. Let the child produce a patch and validation receipt. Complete and close the child without integrating it and verify its output remains available. Then integrate explicitly, refuse a stale base/preimage, and surface conflicts without destructive cleanup.

Test concurrent child edits to one file, ignored and untracked files, symlink boundaries, process cleanup, output truncation, and cancellation. A real VCS fixture is required for integration behavior; a copied diff string is insufficient. Never use this experiment to commit or publish the actual user's work.

Acceptance separates conversation completion, validation success, review disposition, patch application, commit, and publication. Only explicitly authorized transitions may mutate the parent.

## B1: Idle identity versus active execution footprint

**Question:** where does memory go, and which retained objects can safely disappear?

Use the same scripted model and tool behavior across baselines. Start with completed sessions retaining a fixed history. Compare fresh idle identities, idle after realistic turns, idle with a registered subscription, waiting on an unanswered tool result, active provider streaming, active local process, active MCP operation, and suspended/reopened component sessions. Infinity's source benchmark measures an idle-after-roundtrips workload; reproduce that category separately rather than compare it to trogonai active Wasm stores.

For each category, vary session count, retained history bytes, event backlog bytes, and active fraction independently. Sweep concurrency separately from identity count. Start small, expand within host limits, and use explicit stop thresholds for memory pressure and system responsiveness. A 75,000-agent run is not required to establish an early slope.

Record process RSS and platform-specific memory metric, guest linear memory current/peak, live Wasmtime stores, instances and table resources, tasks/futures, provider streams, MCP/process owners, journal caches, file descriptors, queue bytes, artifact bytes, and steady-state CPU. Count durable data separately from resident state. Report allocator retention and whether the measurement is before or after cleanup settling.

Use measured slope across a stable range rather than RSS divided by identity count. Shared component code, caches, runtime initialization, allocator behavior, and fixed daemon cost distort a single division. Repeat with equivalent history content and after churn, and retain raw points and actual exits. No numerical budget is asserted here without product targets.

## B2: Cold wake and lifecycle latency

**Question:** what does releasing execution state cost the next event?

Measure callback arrival to durable acknowledgement, durable acknowledgement to scheduled claim, claim to history load, guest instantiation, provider request start, first observation, and terminal completion. Separate cold engine/JIT, warm engine/new store, retained store, cached history, disk-backed restore, and background load. Report p50, p95, p99 and failures only from actual repeated samples, with sample size and methodology.

Also measure release time independently. The existing local follow-ups include terminal/component teardown and process timing issues; do not hide them inside a broad startup metric or claim a source-level design solved them. A passing narrow experiment does not close those platform acceptance items.

Acceptance requires an explicit footprint/latency tradeoff against the present implementation. A scheduler is justified only if the measured benefit is useful at the target workload and recovery semantics remain intact.

## B3: Event burst fairness and pressure

**Question:** can one noisy subscription starve unrelated sessions or terminal completions?

Feed controlled producers with both bounded bursts and sustained rates. Keep independent user sessions and completion callbacks active. Vary event size and child-spawn policy. Measure queue age, per-session service time, rejected/deferred counts, provider concurrency, memory high-water mark, and time to release resources after the burst.

Acceptance requires bounded memory, documented overload disposition, no successful acknowledgement for silently lost input, and service for unrelated sessions within the agreed budget. Include cancellation and restart at high queue depth so bounds are not only a happy-path property.

## B4: Cost model for hosted work

If a cloud pilot is later approved, estimate cost from measured active execution, invocation counts, storage reads/writes, queue messages, callback traffic, history/artifact volume, remote tool workers, and provider tokens. Treat provider waiting time as part of billed execution where the platform does. Include retries and failure recovery.

This is an accounting model to populate, not a cost saving claimed by the research. Compare equal workloads and equal durability/authority guarantees. Do not compare a synthetic local provider with a deployed real model and attribute the entire difference to scheduling.

## Decision gates

Proceed from source inventory to durable-ingress acceptance, then dispatch ambiguity and fencing, then a small read-only RAP pilot, then footprint/latency measurement. Add subscription automation only after event identity and lifecycle pass. Expand to remote mutation, detached product UX, or cloud deployment only with separate proof and explicit scope.

Stop or redesign if the producer cannot supply safe identity, the adapter bypasses current authority, suspension requires retaining nearly all resources anyway, cold-wake latency exceeds the target, or native/component semantics cannot be made clear. Record negative results as useful findings rather than expanding scope until a demonstration looks successful.
