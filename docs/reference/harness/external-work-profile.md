# External work host profile

This opt-in Rust library profile composes durable input, worker claims,
scheduling and host-approved read-only RAP calls. The embedding application
supplies storage, authentication, transport, permissions and runtime construction.
Enabling the libraries starts no listener or worker.

The selected HYD-11 scope
is portable host adapters and local conformance. Provider deployment, hosted
queues, cloud provisioning and operating costs need separate acceptance.
The Rust adapters evolve with the workspace; the versioned component interface
is documented in [typed session embedding](/reference/harness/embedding).

## Capability boundaries

| Surface | Available behavior | Acceptance boundary |
| --- | --- | --- |
| `WorkerInbox` | Identified prompt intake, committed-history reconstruction and bounded event replay | Native runtime reconnect and cursor fixtures |
| `ExternalInbox` | Register recorded tool intent; retain exact terminal results; explicitly dispatch, reconcile and apply under a claim | Memory/native runtime and separate process-fault fixtures |
| `SubscriptionInbox` | Typed text delivery, lifecycle/generation/order checks, bounded deferral and safe-boundary application | Rust runtime and independent native-store conformance; no automatic idle activation |
| `WorkerScheduler` | Explicit scope registration, bounded hints/rescan, fair local activation and durable policy checks | Local capacity/fairness fixtures; no throughput or wake-latency guarantee |
| `PortableWorkerHost` | Fresh runtime construction, same-store transfer and durable scope admission | Local memory/native restart, race and refusal conformance |
| `ScopeAdminStore` | Durable Active/Stopped/Closed policy, exact change receipts and generation fences | Memory/native transactions and public host/scheduler fixtures; unsupported backends refuse |
| Native child-output registry | Retain, list and reopen capture evidence; fresh review precedes integration | Selected native retention/application/integrity conformance; product routing and broader lifecycle acceptance remain open |
| `RapHost` / `RapOutbound` | Authenticated plain-text terminal intake and bounded host-approved discovery/invocation | Library/mock HTTP and claimed-takeover fixtures; no deployed listener/proxy proof |
| Component durable worker | Durable attach/reopen/activate/suspend implementation and verification are in progress | No completed built-component lifecycle or native/component parity claim |

Selected native tests do not establish whole-product release acceptance or
arbitrary external-server compatibility. MCP remains independent: RAP
configuration adds no MCP server or lifecycle guarantee. See
[protocol capabilities](/reference/harness/protocols).

## Host wiring

The [shared durable session host](/reference/harness/session-host) owns bounded activation and
worker futures independently of attached clients. Applications supply its
executor, trusted session registrations and fresh worker authority.

[Worker handoff](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/src/worker_handoff.rs) and
[portable host admission](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/src/portable_worker_host.rs)
define the Rust composition APIs. The
[capacity example](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/examples/worker_capacity.rs)
uses an offline memory host for scheduling conformance.

`MemoryJournalStore` persists only within its process. Restart persistence
requires a durable backend. Native `DurableJournalStore` takes an admitted
`PrivateStore`, host clock/timer, cancellation and finite limits. A path or
store-domain name does not grant that capability.

1. Resolve the canonical session/journal, producer, permissions and tool registry
   from trusted host configuration. Give callbacks only their installed intake
   binding. Keep `ScopeAdminStore` authority separate from callback-facing
   `HandoffStore`.
2. Supply `WorkerBinding`, `HostProfile`, an exact `ClaimRequest` and
   `FreshWorkerRuntime`. Its `open` constructs destination-owned credentials,
   clients, cancellation and permissions without running a model or tool.
3. Register a scheduler scope explicitly or use the portable host directly.
   Durable scope policy and its generation are checked around runtime opening
   and claim/transfer admission. Obtaining a worker does not run its turn;
   execution requires an explicit `run`.
4. Let the ordinary dispatcher record real tool intent before
   `ExternalInbox::register`. Registration binds the exact provider call and
   request digest under current authority.
5. Dispatch through `ExternalInbox::dispatch`, which durably acknowledges
   `Attempted` before invoking the claimed transport.
6. Authenticate and validate bounded callback input, then call `accept`.
   Acknowledge success only after its durable receipt. Intake can outlive the
   originating runtime; it does not apply the result or invoke a model.
7. Reconstruct work through explicit host scheduling, acquire current authority
   and apply the retained result to its original call before continuing.

Enqueue before `WorkerScheduler::notify`: the notification is a readiness hint,
not durable acceptance. A deferred hint leaves work discoverable by `rescan`.
Configure independent limits for registered scopes, ready scopes, hint bytes
and active workers. Retained subscription triggers do not automatically start
an idle turn.

Composite `ExternalTransport` implementations must override
`dispatch_claimed`/`lookup_claimed` and check `ExternalDispatchAuthority`
around each distinct I/O boundary. The outer poll guard cannot insert checks
between effects inside one ready poll. RAP checks discovery headers/body,
status lookup and the boundary before POST. Direct discovery and unclaimed
transport calls do not provide worker dispatch ordering or takeover fencing.

## Identity and uncertain dispatch

Preserve producer, operation, delivery, provider-call and request-digest identity
across acknowledgement loss and restart. Exact result retries return the
retained receipt; changed content conflicts. Application belongs to the
registered call and never becomes a new user prompt.

Outgoing RAP binds `request_digest` to SHA-256 of the exact invocation URL,
one LF byte and the serialized invocation body, excluding credentials.
The body preserves operation, canonical-object arguments, id, call_id,
callback_url and group_id. See the
[outgoing adapter](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-rap-host/src/outbound.rs)
for exact encoding. Changed endpoints, callbacks or payloads require separately
admitted work rather than reinterpretation of an old identity.

Plain RAP HTTP 200 does not establish durable acceptance or idempotency.
`Attempted`/`Indeterminate` cannot automatically resend. An optional
`ControlledStatusService` is a separately admitted host extension, not a RAP
status protocol:

| Evidence | Recovery |
| --- | --- |
| Exact producer/operation/digest-bound acceptance | Retain acceptance without resending |
| Trusted proof that the original operation is absent | Retain `ReconciledAbsent`; permit a later explicit claimed dispatch |
| Unknown, transport error or unproven absence | Preserve uncertainty and refuse automatic resend |
| Exact terminal callback | Retain completion independently; apply under current authority |

An arbitrary HTTP 404 is not proof of absence. Claim revocation cannot recall
an effect already sent or prove that it never happened.

## RAP wire and transport policy

`ReadOnlyTool::admitted` records a host decision about actual tool behavior and
permissions. Discovery annotations cannot prove read-only behavior or widen the
allowlist.

`OutboundBinding` fixes the producer, group, endpoint pair, callback, tool and
secret authorization value. Canonical HTTPS URLs are required; URL credentials
and fragments refuse. Discovery and invocation share an origin, and the
discovered invocation endpoint must equal the configured one. Requests use
`Redirects::Returned`, which the supplied HTTP transport must honor.
The host still owns egress, DNS/TLS, deadlines and cancellation.

Incoming `ProducerBinding` fixes the store, producer, journal, tool and
`CallbackVerifier`. For requests inside the encoded body ceiling,
`RapHost::handle_request` verifies actual optional authorization before parsing,
method/media validation or journal access. The listener must bound streamed
collection before allocating the body passed to this API.

Callbacks require POST and bare `application/json`. Only a plain-text
`tool_result` with exact registered group, operation and provider-call locators
is accepted. The operation ID is the stable terminal delivery ID. Duplicate
fields, unknown fields and scope mismatches refuse. Structured content, display
segments, images, RAP subscriptions, choices and migration are unsupported.
The successful HTTP 200 acknowledgement covers durable intake, not execution.

Discovery validates the complete bounded toolset before exposure or POST.
Its implemented schema subset supports object/string properties, required
fields and boolean additional-property checks. Unsupported schema forms refuse.
The [RAP adapter](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-rap-host/src/lib.rs) supplies no outer
HTTP listener or credential-deployment service.

## Bounds and subscriptions

Backend journal/storage limits apply independently. Capacity refusal retains old
retry evidence rather than evicting identities.

| Resource | Bound |
| --- | --- |
| External operations / completion text / retained serialized external data | 128 / 64 KiB / 1 MiB |
| Encoded RAP callback / decoded text | 96 KiB / 64 KiB |
| Streamed RAP discovery / tools / schema depth / invocation body | 96 KiB / 32 / 32 / 64 KiB |
| Subscription identities including tombstones / retained deliveries | 64 / 256 |
| Text per subscription delivery / retained serialized subscription state | 16 KiB / 1 MiB |
| Accepted producer reordering distance | 16 |

Rust `SubscriptionInbox` is separate from the unsupported RAP subscription
wire profile. Establishment names an exact registered operation; activation
follows application of its initial result. Producer credential generation,
subscription generation, producer position and delivery identity remain distinct.
Gaps defer application rather than changing order.

The [shared session host's subscription ingress](/reference/harness/session-host#subscription-intake)
binds this intake to a registered session and producer generation. Durable
acknowledgement remains separate from scoped scheduling. Restart discovery can
request an eligible existing continuation; fresh claimed application remains the
activation source's responsibility.

Subscription data is an untrusted inline observation. Display-only Progress
does not schedule a model. Claimed application is bounded at a safe provider
boundary and selects only the configured producer credential generation;
ambiguous tool calls defer it. Final/cancel/expiry preserve lifecycle
evidence, and local cancellation remains distinct from uncertain remote cleanup.
Renewal cannot revive terminal work. Callbacks cannot answer permissions,
select child execution or grant integration authority. Hosts supply authenticated
producer bindings and admitted time for expiry.

## Lifecycle, replay and retained output

| Action | Meaning |
| --- | --- |
| Runtime cancel | Signal the active turn and release response/permission waits |
| Runtime close/drop | Close that runtime resource and cancel its work; no permanent journal closure |
| `WorkerSession::engine_stop` | Recoverable per-invocation `Settlement::EngineStopped` |
| Scheduler stop/close or local `HostScopeState` | Tighten live admission; use the separate admin API for durable policy |
| Durable scope stop/close | Fence old claims and claimed writes while retaining acknowledged input and remote uncertainty |
| Trusted durable resume | Advance generation and require a fresh invocation; old claims/reservations stay fenced |
| Component suspend | In progress; ordinary drop is not a durable suspension receipt |
| Owner transfer | Explicit same-store preparation/admission with fresh destination authority and resources |

Closed durable scope policy is final for that journal identity. Supporting
backends read genuine legacy policy absence as Active at generation one without
writing policy; unknown backends return `Unsupported`. Exact admin retries
retain original receipts. The finite change budget reserves a revocation slot;
callback intake cannot resume a stopped scope. Restore host admission
configuration explicitly and let it tighten durable policy.
A custom backend must enforce policy and claim-generation checks in its atomic
claim/effect transactions; adapter checks alone do not fence writes.

`StoreDomain` and `SnapshotFormat` express admitted compatibility rather than a
serialized process, credential or filesystem snapshot. The decoder-policy
version is not a journal wire version. Transfer validates current authority and
the actual prefix; incompatible profiles, changed prefixes and cross-store
transfer refuse.

Native child output is review evidence separate from worker execution.
The registry retains complete patches, base/source revisions, postimages and
actual validation evidence after capture closes. It stores no executable command,
arguments, environment or approval. Validation metadata includes the program,
working directory, timeout, status and original output. Native worktrees are not
sandboxes; the host must admit validation separately. Reopening grants no integration authority.
Fresh review binds the reopened instance and current parent preimage; integration
preserves HEAD/index/refs, and indeterminate mutation never authorizes automatic
retry or rollback. Unbound older catalogs refuse rather than silently upgrading.
Selected native fixtures cover process-loss reopening, lost publication
acknowledgements, explicit integration and selective catalog mutation; product
routing and broader process/lifecycle acceptance remain open.

`WorkerInbox::reconnect` and `events_after` read acknowledged committed work
without activating a runtime. Validated cursors and bounded pages are separate
from transient permissions and active model output. Live observation replay is
documented in [embedding events](/reference/harness/embedding#events-and-replay). Hosts must
redact source content before exposing it to less privileged readers.

## Conformance references

- [External intake/application](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/external_inbox.rs), [actual native runtime journey](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/external_worker_e1_process.rs) and [process dispatch/reconciliation](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/external_dispatch_process.rs)
- [Rust subscriptions](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/external_subscriptions.rs), [portable host/scope admission](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/portable_worker_host.rs) and [observation reconnect](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/worker_reconnect_conformance.rs)
- [Shared-session subscription intake and recovery](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/session_host_subscriptions.rs)
- [Native retained output](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-host-native/tests/child_output_durable.rs), [fresh integration](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-host-native/tests/child_output_durable_apply.rs) and [catalog integrity](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-host-native/tests/child_output_catalog_integrity.rs)
- [RAP ingress](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-rap-host/tests/ingress.rs) and [outgoing RAP](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-rap-host/tests/outbound.rs)
