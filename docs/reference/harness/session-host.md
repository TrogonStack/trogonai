# Shared durable session host

`trogonai_harness_acp::session_host` composes the existing durable inbox and
bounded worker scheduler into an application-driven Rust service. Sessions keep
their durable identity while active workers and attached clients have separate
lifetimes.

The application supplies the executor, trusted registrations, storage and worker
activation sources. Constructing a host starts no thread, listener, provider
request or tool. This API does not change the experimental SDK's volatile
session profile or install a CLI daemon.

## Ownership

| Resource | Owner and lifetime |
| --- | --- |
| Session history and accepted input | The host-admitted durable store, addressed by the canonical session and journal binding |
| Pending activation and running worker futures | `SessionHost`, including their scheduler permits |
| Intake and committed-history replay | A session-bound `SessionClient` |
| Credentials, permissions and fresh claims | The application-supplied activation source |
| External operations | The existing admitted external-work service and its durable receipts |

Dropping a client detaches that client. It does not cancel a worker. Cancelling
one borrowed `drive_next` wait also leaves activation and worker futures owned
by the host. The application must continue driving the host for work to advance.

`shutdown` stops admission, cancels in-flight activation and drains received
workers through recoverable engine-stop settlement. An activation source may
have persisted a claim before returning a worker. Cancelling that activation
does not prove that claim absent or settled: the source must retain the exact
request and reconcile it through its existing admission contract.

Drive shutdown to completion before acknowledging that owned execution has
drained. If its wait is cancelled, retain the host and finish draining it later.
Ordinary host drop cancels and releases owned futures but cannot acknowledge an
asynchronous durable settlement.

## Registration and intake

Use `SessionHost::new` with `SchedulerBounds` to set independent limits for
registered sessions, ready sessions, hint bytes and active workers. Register a
trusted `WorkerBinding`, store capability and `WorkerActivationSource`. Registering
or attaching a client does not activate the session.

`SessionClient::enqueue` accepts an identified prompt through `WorkerInbox`.
Its successful `AcceptedInput` separates the acknowledged input identity from
the readiness-hint result:

- `input` identifies input already retained by the durable inbox.
- `scheduling` reports whether the independent scheduler hint was queued,
  duplicated, deferred or refused.

A failed or deferred hint does not undo durable acceptance. Retain the original
input identity across lost replies. An exact retry preserves the existing input;
changed content under that identity is refused. `rescan` reconstructs readiness
from registered durable inboxes without consuming input or running a model.

The store capability and canonical registration come from trusted application
configuration. A session ID alone does not authorize access to another store or
register a new session.

## Unregistering a session

Use trusted `SessionHost::unregister` to release a quiescent registration and
reuse its registered-session capacity. It removes queued readiness and retained
hints and releases the host's activation-source and store handles. Durable
history, accepted inputs and subscription receipts remain in the store. Restore
a trusted registration and rescan to discover that retained work again.

An activation reservation, a running worker or an admitted local store operation
makes the registration busy. `unregister` returns
`SessionHostError::Scheduler(SchedulerError::Busy)` without removing it. This
includes pending client intake and history reads, subscription intake and
rescans, and the scope currently being read by a host rescan. Complete or drop
the local operation, or drive the worker to settlement, then retry removal.
An unrelated idle registration can still be removed.

Successful removal revokes existing clients and subscription ingress. Their
store-accessing methods return `SessionHostError::Unregistered` before accessing
the store, even after the same canonical session and journal are registered
again with the same producer binding. Obtain new handles from the replacement
registration. A client may still report its admitted session ID; that metadata
does not restore access. A closed or dropped host retains its existing
unavailable behavior.

A rescan keeps the registration IDs present when it starts. It skips an ID
removed before that scope is visited, and does not discover a replacement
registration through the removed ID. Rescan the replacement explicitly to
rediscover its durable work.

Dropping an intake or read future releases its local operation reservation. It
does not prove that a remote store cancelled an append or that an uncertain
append had no effect. Reconcile durable state and retain the original input or
delivery identity across a lost acknowledgement before retrying. Unregistration
does not settle uncertain external operations.

Removal releases host-owned handles after both registration maps and their
accounting have been revoked. Resource destructors may reenter the host,
including registering the same identity, without old cleanup removing the new
registration. Other application owners may retain the resources. Handle release
does not establish an RSS reduction, destruction of a shared store backend or
remote-resource reclamation.

Scheduler stop and close retain their existing execution-control semantics;
neither substitutes for registration removal. Unregistration does not change
the existing shutdown and worker-settlement requirements.

## Driving work

`drive_next` drives host-owned activation and execution until one worker settles,
or returns `None` when no work remains. Its `SessionCompletion` includes the
canonical `WorkerBinding` and actual `Settlement`. A slow activation does not
own the entire host: unrelated eligible sessions can advance within the active
worker limit. One session remains serialized by the existing scheduler and
worker claim.

The application can await or select a borrowed drive call on its local executor.
When the host is idle, the application can await its own ingress and drive again
after durable intake. Keep service ownership separate from a particular client's
connection or request future. The library adds no executor or background task.

An activation source must issue a fresh host-authorized invocation for later
work and retain the exact request when resolving an ambiguous admission. A
single `PortableWorkerHost` describes one idempotent invocation; repeatedly
reopening that fixed invocation does not mint a fresh claim for another prompt.

## Background results and restart

Accept external results through the existing `ExternalInbox` with its admitted
producer and operation binding. Acknowledge receipt only after durable intake.
The original client and worker need not remain alive for that acceptance.

After a service restart, restore trusted registrations from application
configuration and call `rescan`. The activation source supplies fresh authority
and composes any required claimed result application before continuing the
worker. For native pending turns, `ExternalInbox::apply_result` must apply the
retained receipt under that claim before `WorkerSession::run`; a readiness hint
alone does not perform this step. Preserve uncertain dispatch and stale-claim
refusals from the existing external-work contract.

`SessionClient::reconnect` reads acknowledged state. `events_after` projects
committed observations using the existing bounded replay cursors. Neither read
activates a worker or consumes pending input. Consumers remain responsible for
redacting observations before exposing them to a less privileged audience.

## Subscription intake

`SessionHost::subscription_ingress` binds trusted producer identity and credential
generation to an already registered session. Its `SubscriptionIngress` accepts
events through the existing `SubscriptionInbox`; callback fields cannot select
another session, store or producer. The application supplies authenticated input
and admitted host time.

`accept` returns an `AcceptedSubscription` only after durable acceptance. Its
`receipt` preserves the exact delivery, while `scheduling` independently reports
scoped readiness or an error. Scheduling pressure or failure does not revoke an
acknowledged receipt. This path retains no fabricated prompt or input-hint ID.

Readiness requires an existing open turn with no unanswered tool call and an
ordered retained prefix containing a trigger or final observation. Progress-only
events, producer gaps, idle sessions, stale credential generations and expired or
revoked relationships do not request execution. A progress event that fills a
gap can make an earlier retained trigger ready. Discovery examines the bounded
retained prefix even when leading progress spans multiple application pages.

Subscription scheduling retains its producer binding separately from prompt
hints and explicit host rescans. The scheduler reloads eligibility before
activation and captures the first eligible observation per relationship within
the existing retention bounds. At least one exact captured observation must
have been applied before executing its worker. A bounded application page may
apply any member of that eligible set. Withdrawal cannot turn a stale subscription hint
into a model request, while an independent host rescan retains its own reason
to resume. Retained subscription bindings are bounded by the journal's
subscription identity limit per session; refusal preserves durable receipts.

Expiry uses admitted host time. Later ingress rescans update an existing queued
binding even when they discover no eligible work. The library installs no expiry
timer; applications supply current admitted time and the activation source
rechecks the lifecycle when applying data.

The activation source obtains fresh authority and calls
`SubscriptionInbox::apply_ready` before `WorkerSession::run`. Each application
pass remains bounded by `SubscriptionDrainLimit`; the source must account for
leading progress when choosing its bounded drain policy. Applied observations
remain external data. Intake does not create user intent or interrupt a live
provider or tool future.

Claimed drains select only the configured producer credential generation.
Receipts belonging to another still-valid generation remain pending. The drain's
`deferred` count includes retained producer deliveries across generations; stop
a bounded drain policy when a pass applies no eligible data.

Current portable journal writers use a new version epoch for every event and
checkpoint, including sessions without subscriptions. Readers retain historical
formats, but any new append or checkpoint requires a reader that supports the
current epoch. Earlier readers refuse these writes with `UnsupportedVersion`
before replay instead of treating newly valid credential-generation applications
as corrupt history. Reading an old journal alone does not upgrade its bytes.

A snapshot or history replacement larger than the store's record size, or than
one event, is written by reference: history turns are kept as blobs beside the
journal and the record names their digests. Once a session has such blobs, later
snapshots and replacements stay by reference. These records need a reader that
supports the by-reference version band; earlier readers refuse them with
`UnsupportedVersion`. A store keeps every blob a record names readable for as
long as that record is, since a journal with a missing turn does not open.

A code-mode script that starts changing a file puts events about that change in
the journal, and the snapshots that hold them, in a further version band. Earlier
readers refuse them with `UnsupportedVersion`, so none can rerun the script
without knowing that it changed something. A script that runs a command puts the
same events in a band of their own again, and so do the snapshots that hold them:
a reader that knows file changes but no commands refuses those too. Sessions whose
scripts do neither are written as before, those whose scripts only change files as
the last writer wrote them, and journals from before these records load unchanged.

After restart, restore the trusted session and producer bindings, then call the
ingress's `rescan` with current admitted time. This inspects only its bound scope
without applying data, consuming prompts or running a model. An exact callback
retry retains its original receipt. If the host is absent, an independently
admitted `SubscriptionInbox` can retain deliveries for later discovery. An old
ingress becomes unavailable after host shutdown or drop. Unregistration revokes
it before store access; bind a fresh ingress after registering that session
again.

## Verification scope

The public integration tests exercise client and driver-wait detachment,
concurrent sessions, pending activation and the actual native external-work
journey. The native journey dispatches a real admitted tool to an independent
controlled service, drains its worker, accepts a callback without that worker,
terminates the callback process after acknowledgement, then reopens storage and
continues the original result under a fresh claim without redispatch.

Subscription journeys exercise deferred scheduling, ordered gap recovery,
progress prefixes, producer rotation, lifecycle refusal and safe continuation
without adding user input. The native subscription journey reopens independent
storage handles and reconstructs the host after worker-free acceptance.

These contracts do not establish hosted deployment, registry/API stability,
automatic light/deep sleep thresholds, session capacity or latency budgets.
Compiled-code caching and model/tool-service sharing remain application-owned
choices with their own authority and resource bounds.

See the [external-work host profile](/reference/harness/external-work-profile),
[scheduler contract](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/src/worker_scheduler.rs),
[public host journeys](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/session_host.rs) and
[native callback journey](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/session_host_native.rs).
The [subscription journeys](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-acp/tests/session_host_subscriptions.rs)
cover the bound intake and recovery path.
