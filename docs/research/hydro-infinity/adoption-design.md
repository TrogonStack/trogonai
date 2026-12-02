# Proposed adoption design

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md). Proposed roles and names describe the design baseline, rather than a current API reference.

Everything in this document is a proposal. Conceptual names describe roles, not existing trogonai APIs. Implementation needs a separate behavior change, failing regression or feature acceptance evidence, and the repository's normal verification workflow.

## Target behavior

An agent requests a slow external operation. The host validates and durably records the exact admitted request. The operation can continue after the UI disconnects and the original agent execution resource is released. An authenticated result is durably accepted even if no agent worker exists. A scheduler later claims the session, consumes the input once at the logical boundary, and continues through the existing engine and permission paths.

If dispatch may already have taken effect, recovery reports or reconciles that uncertainty. It never creates a fresh operation merely to make progress. Revoked or expired authority cannot be recovered by replaying stored callback fields. A malformed or duplicate event cannot create a new session, new authority, or unbounded work.

## Separate the records by responsibility

| Record | Meaning | Does it grant execution? |
| --- | --- | --- |
| Durable input receipt | Host accepted one identified event with exact payload | No |
| Scheduling activation | A candidate worker should inspect queued work | No |
| Worker claim | Host permits one epoch to execute within scope | Yes, within its contract |
| Tool intent | Exact operation was admitted and recorded | Only together with current authority and effect rules |
| Dispatch receipt | Tool service accepted the identified operation | Not authority for a different operation |
| Completion record | Result was accepted for that operation | No authority to rerun it |
| Observation cursor | A client has seen a presentation prefix | No |
| Subscription record | Host owns a bounded future-event relationship | Only the registered ingress and scheduling policy |

The existing journal and worker-claim contracts already implement part of this division. Extend them deliberately rather than construct an unrelated workflow store that can disagree about session identity. (F06; F07; F08; F13.)

## Durable external inbox

### Envelope

A conceptual admitted event should bind a schema version, a host-resolved session/journal scope, registered producer identity, operation or subscription identity, producer delivery identity, payload digest and exact bytes or artifact reference, input classification, and receipt status. Include a producer sequence when ordering is meaningful, but do not confuse a sequence with proof of identity.

The host should derive scope and producer identity from an admitted transport/service binding. A callback's group ID is only a lookup candidate. It cannot grant access to a different session's journal. A caller-selected event ID must be scoped to the producer and operation so one producer cannot suppress another producer's work by reusing its identifier.

A stable producer event ID is preferable to a new receiver UUID. A receiver may mint an internal ID once when it first admits a producer identity, but retries must recover that same mapping. If upstream RAP does not carry producer identity, a controlled gateway can provide it from a trusted external source. A hash of the body is insufficient because identical events can be legitimate distinct deliveries.

### Admission order

1. Bound the request's encoded bytes, parsed nesting, content count, and decoded artifacts before expensive allocation.
2. Authenticate the transport and resolve the configured producer binding without logging credentials or the raw body.
3. Resolve the intended operation or subscription under host-owned scope, including one that is cancelled or closed, so its retained receipts stay reachable. Refuse unknown or mismatched identities.
4. Compare the producer delivery ID with retained receipts. An exact retry returns the original acknowledgement, even after the operation or subscription closed. Different bytes under the same identity conflict. Refuse any other event for a cancelled or closed operation or subscription.
5. Persist the admitted event and its receipt under the journal/inbox's atomic comparison rule.
6. Return a successful callback acknowledgement only after durable acceptance.
7. Notify the scheduler after persistence. Notification can be retried or reconstructed from pending work; it must not be the only copy of the event.

If persistence returns an indeterminate result, do not acknowledge success or insert a second event under a new ID. Reopen and compare the same identity. This follows the local journal contract's existing treatment of uncertain writes. (F06:195-226.)

### Relationship to the existing input model

The current portable journal's `InputKind` expresses steer or follow-up, while its event and checkpoint formats retain specific conversational state. A remote completion has additional causality: it must bind to a recorded operation and may resolve a tool result rather than create a free-standing prompt. Do not serialize an arbitrary callback as user text just to fit `FollowUp`.

Options are a versioned extension of the journal's input/event schema, or a host-owned inbox record whose acknowledged consumption is tied to the existing journal. Evaluate each against crash atomicity and old-fixture compatibility. A separate inbox is useful only if the system can prove that consuming it and recording the resulting kernel transition cannot lose or double-apply input. Document the cross-store transaction or reconciliation rule rather than hiding it behind an abstraction.

## Dispatch protocol and outbox

### Why a durable intent is necessary but insufficient

Infinity correctly commits a call before dispatch. trogonai should preserve that ordering. However, the system also needs a way to tell a recorded but unsent request from a sent request whose acknowledgement was lost. A durable outbox supplies a place to recover dispatch attempts; an idempotent tool service or reconciliation API supplies the external half of the contract.

### Conceptual lifecycle

```mermaid
stateDiagram-v2
    [*] --> Prepared: exact admitted intent durable
    Prepared --> Dispatching: current owner records attempt
    Dispatching --> Accepted: service acceptance receipt durable
    Dispatching --> Indeterminate: reply lost or owner dies
    Indeterminate --> Accepted: reconcile same operation
    Indeterminate --> Prepared: service proves no effect
    Accepted --> Completed: admitted completion durable
    Prepared --> Cancelled: revoke before dispatch
    Accepted --> Cancelling: revoke and request remote stop
    Cancelling --> Cancelled: terminal cleanup confirmed
    Cancelling --> Completed: operation already completed
    Indeterminate --> NeedsReconciliation: no safe proof available
```

These states are a design vocabulary. They must be reconciled with existing journal intents and tool outcomes rather than become a competing source of truth. In particular, “Cancelled” must specify whether it means locally revoked, remotely terminated, or terminally accounted. Separate those facts if one state name would conceal uncertainty.

The exact admitted request includes endpoint binding, operation name, arguments digest, approved mutation or command evidence where relevant, host operation ID, and policy provenance. The host owns endpoint selection and credentials. A model-provider call ID is preserved for transcript compatibility but is not the idempotency key for a remote mutating service.

### Required external contracts

An idempotent service must treat the same operation ID and same payload as the same operation, and a changed payload under that ID as a conflict. It should expose status or an acceptance receipt. If the service does not provide that, automatic retry of a potentially mutating operation after a lost acknowledgement is unsafe. Surface `NeedsReconciliation` and retain the exact original request.

This is not exactly-once execution in general. It is at-least-once transport with durable deduplication where supported, single logical acceptance, and explicit uncertainty where the remote boundary cannot prove an outcome. A durable outbox alone cannot prevent a remote service from executing duplicates.

### Fencing

Worker A can lose its lease after a request has reached the remote service. Worker B's newer journal epoch prevents A from writing further local state, but cannot recall that request. Where possible, include an external fencing token enforced by the service; otherwise use the stable operation ID and reconciliation. Do not claim that a host epoch alone prevents every duplicate external effect.

## Subscription owner and lifecycle

### Persistent state

A subscription record should bind the producer, operation, session, lifecycle generation, ingress credentials reference, retention bounds, expiry/renewal policy, last accepted producer position when available, cancellation status, and the policy for delivering events. Tokens remain host-owned and should be referenced, not serialized into conversational history.

The lifecycle should distinguish pending establishment, active, cancellation requested, locally revoked, remotely confirmed closed, expired, and indeterminate. A final event is a lifecycle transition tied to a producer identity and sequence, not merely a boolean that deletes every receipt. Retain enough tombstone information to reject delayed events and exact duplicates after closure.

### Event policy

An event may append an inline observation, enqueue a later input, wake a worker, or request a bounded child task. The tool may suggest associative or independent processing, but the host decides. A progress line should not necessarily trigger a model call. Coalesce display-only progress under a documented loss policy while retaining terminal state durably.

Define ordering separately for producer sequence, durable arrival sequence, and application order. They may differ. A delayed event must not be presented as current after a newer terminal state. If a producer offers no sequence, document an arrival-order contract and require the external operation to make stale events harmless.

### Deferral

Classify user steering, external terminal results, progress, subscription triggers, child reports, and permission answers independently. Preserve current trogonai steering semantics. During an unrelated active tool call, a synthetic event can remain durably queued rather than create a transcript interruption. Draining must be bounded and fair so an event storm cannot starve the tool result that unblocks the queue.

If multiple hosts intentionally choose different policies, record the policy with the session or deployment and test each. Do not promise parity merely because they call the same core function. Infinity's local/Lambda deferral difference is the cautionary example. (U07; [U18:174-178](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-lambda/src/event_handler.rs#L174-L178).)

## Bounded scheduler and execution lifecycle

### Control flow

The portable core consumes admitted work and emits typed outcomes or pending effects. A host scheduler maintains ready session identities and grants execution through existing worker claims. It should schedule one session's transitions serially while allowing unrelated sessions to run within explicit limits.

Use independent budgets for queued events and bytes, ready sessions, loaded histories, active model calls, active tools, child tasks, artifact bytes, callback connections, and retained receipts. One semaphore for “agents” cannot explain these different costs. Return a typed capacity failure or durable deferred status; never acknowledge acceptance and silently drop the input.

Fairness should be explicit: per-session quantum, per-tenant or workspace share if relevant, priority for terminal completions that release resources, and backoff on repeated failures. Limits need test coverage for release on success, refusal, cancellation, drop, panic, takeover, and indeterminate persistence.

### Hibernation is a release protocol

Before releasing a worker or guest resource, prove there is no unacknowledged accepted input, all pending external operations have durable identities, required subscriptions have a separate owner, no authority exists only in guest memory, and a later activation can reconstruct the exact state without replaying ambiguous effects.

Do not reuse an active worker claim indefinitely as a wake token. A resumed worker obtains current host authority. Durable receipts remain readable after claim expiry or takeover, but read access to evidence is not permission to produce new effects.

The existing embedding documentation says dropping a session cancels its work and releases producers. Therefore a hibernation API cannot be implemented as an undocumented synonym for ordinary drop. Either transfer the durable operation to a host owner first, or design an explicit suspend boundary whose effects and cancellation semantics are testable. ([F04:36-45](../../reference/harness/embedding.md); [F04:153-174](../../reference/harness/embedding.md).)

### Wasm placement

Keep the Wasm kernel independent of Tokio and concrete networking. Add or version WIT contracts only if the host/guest boundary actually needs new semantics. A guest should receive an admitted resource or opaque operation reference, not raw callback credentials or the power to choose arbitrary journals and destinations.

A fresh store can provide useful isolation but has compilation, instantiation, linear-memory, and teardown costs. A persistent store can amortize those costs but retain more memory. The research does not choose between them without measurement. Preserve the repository's component provenance and same-WIT-source requirements when testing either design.

## RAP adapter shape

The first adapter should be opt-in and support a deliberately small surface: configured tool discovery, one delayed read-only invocation, authenticated result callbacks, exact identity binding, bounded payloads, and cancellation/reconciliation reporting. Keep subscription-driven child spawning, remote approvals, and mutation-capable tools out until the foundational lifecycle passes.

Parse wire types into an untrusted representation, then validate into admitted internal value objects. Preserve provider `call_id`, multimodal result ordering, declared media type, decoded byte limits, and explicit missing-content errors. Apply the existing model and UI redaction boundaries. A pretty display segment is not an execution receipt or an authoritative file mutation.

A host-side wrapper can use the upstream protocol crate if its concrete dependencies are acceptable at that layer. A serialization-only fork or upstream split would need a separate maintenance decision. Do not invent a feature flag or types-only mode that the pinned crate does not declare.

MCP remains an independent first-class path. A RAP-to-MCP bridge retains an owner process or connection somewhere; it does not make the remote MCP server disappear. Document the owner and its budget. Interoperability tests must state which progress, elicitation, URL interaction, resource updates, cancellation, and reconnect cases are supported.

## Reconnect, display, and human authority

An attach operation should produce an observation snapshot/cursor and transition atomically to live delivery at that sequence. Preserve separate identifiers for work-inbox consumption, committed-history replay, and UI observations. UI acknowledgements do not settle tool calls.

A remote `user_choice` or OAuth message is untrusted interaction data. The host must bind it to the retained operation, exact offer, producer, session, and expiry. A reply may complete that specific question; it must not silently become Allow Always for a broader file, command, server, or child scope. Reconnect and retries must preserve which interaction was actually answered.

Render differences and images through bounded, escaped projections. Never execute a tool-supplied display script with host effects. If a script engine is considered at all, constrain operations, output size, and execution budget, and preserve a safe plain-text fallback.

## Coding workspace output as a separate extension

Infinity's per-thread worktree pattern suggests a future `ChildOutput` contract: source revision, isolated workspace identity, base revision, patch or artifact digest, validation receipt, and explicit integration disposition. Keep this separate from child conversation completion.

A child can finish successfully while its patch conflicts or has not been reviewed. Preserve its branch/artifact so it can be inspected later. Integration is an authorized host mutation that verifies the base and preview, never a side effect of deleting the child session. Worktree isolation does not supply process isolation; retain the existing command, filesystem, environment, egress, and publishing controls.

## Incremental rollout

Begin with an inventory of existing contracts and a failing acceptance scenario for a delayed external result after guest teardown. Implement durable ingress and a controlled idempotent operation fixture. Establish crash safety and admission bounds. Then pilot an adapter with one configured read-only tool and measure retained resources.

Add subscriptions only with explicit lifecycle rules and a stated delivery contract. The contract is stable delivery identity from the producer or a controlled gateway. Where neither can supply one, it is a documented weaker contract: a retry cannot be told apart from a new event, so duplicates can reach the session, and identity is never invented from the payload. Consider a user-facing detached-work interface after the underlying owner model is proven. Choose a cloud scheduler only if a concrete deployment needs it. Every phase can be rejected independently if its measured value is low or its guarantees are weaker than the existing path.
