# Session sealing leases

Session writers need a seal lease for each lifecycle fact. Replay readers
need an open lease for the generation stored in the fact's envelope.
The two operations require separate grants under
[ADR 0083, decision 4](../adr/0083-sealed-content-envelope.md).
Neither grant authorizes a Session command or a read of the event stream.

## Request and reply

Send a binary `trogonai.platform.sealing.v1.SessionLeaseRequest` over core
NATS in the platform account. The delivered subject identifies the tenant
account NKey, service principal, stream and operation.

```text
<tenant>.sealing.v1.lease.service.<principal_id>.SESSION_EVENTS.<seal|open>
```

The issuer must match the subject to a live grant and to the selected
request arm. Each request supplies a fresh public curve NKey for the reply.
The key identifies the recipient and carries no authority.

| Operation | Request | Grant |
| --- | --- | --- |
| `seal` | The series `<tenant>.SESSION_EVENTS` and exactly one unit | The issuer's current generation, ordered wraps and a single-use reservation |
| `open` | The exact series, generation and ordered wraps from the envelope | The same key reference and wraps, with no reservation |

The outer `SealingLeaseReply` uses the
[shared refusal codes and authenticated box](./files-sealing-leases.md#reply-and-authenticated-plaintext).
The box contains a `SessionLeaseGrant`. The holder authenticates the issuer
against its boot material, checks the operation and series, and rejects a
revision below its invalidation watermark. The 54 to 60 second lifetime
starts on the holder's monotonic clock when it sends the request.
`stream_cutover_sequence` must be zero because the stream requires sealing
from its first fact. A missing or refused lease never permits plaintext.

## Broker permissions and startup

Use separate TLS identities for the issuer and each workload. Give a workload
publish access to its exact request subjects and subscribe access only to
`_INBOX.<tenant>.service.<principal_id>.session-lease.>` on this connection.
Pass `SessionLeaseClientConfig::inbox_prefix` to
`trogon_nats::connect_once_with_inbox_prefix`. The NATS client appends a
random suffix. The issuer ignores requests with a missing or foreign inbox
before reading keys or spending a unit.

`SessionLeaseServer::bind` joins the `session-event-leases` queue on
`<tenant>.sealing.v1.lease.service.*.SESSION_EVENTS.*`. Only the issuer
needs registry access. It publishes replies to authorized workload inboxes.
Each replica needs the same boot identity and an independently reconciled
view of the tenant's keys and permissions.

## Issuer policy

Session issuance is disabled by default. Set `session_lease.enabled` to
`true`, supply the tenant's public account NKey in `session_lease.tenant`
and set a positive `session_lease.capacity`. List each permitted operation
separately. A writer that also reads history needs two slots.

```toml
[[session_lease.grants]]
service = "session-writer"
operation = "seal"

[[session_lease.grants]]
service = "session-writer"
operation = "open"
```

The service rejects duplicate entries, wildcards and an empty or oversized
grant list. Use `SecretsService::run_with_session_lease_issuer` with a
`NativeSessionLeaseIssuer` built from that exact policy, a private issuer
xkey and the tenant's custody backend. Pass separate authenticated clients
for the lease queue and invalidation monitor. Ordinary release entry points
refuse an enabled policy. Configuration alone cannot start an issuer.

The issuer waits for monitor catch-up and backend reconciliation. It opens
the current generation and checks the registry and invalidation watermark
again before installing grants and joining the queue. The backend retains
the sender of its readiness channel for the serving lifetime. A change or
closure stops serving and withdraws outstanding leases at the issuer.
Restart with fresh reconciliation after authority loss.

## Invalidation and recovery

Provision the `SEALING_KEY_INVALIDATIONS` KV bucket in PLATFORM with file
storage, at least three replicas, history one and a one-hour maximum age.
Use a separate authenticated monitor connection for each watch. It needs
stream info, leader message reads, ordered consumer creation and flow
control for `KV_SEALING_KEY_INVALIDATIONS`, plus its own reply inbox.
Those JetStream permissions span the bucket. Keep them with trusted
monitors, separate from the workload's lease request credentials.

Bind `SessionInvalidationWatch` to the exact tenant's `SESSION_EVENTS`
series. Subscribe before running it and wait for `require_ready`. The watch
starts with history, fixes a stream boundary and reads the latest entry for
that series from the leader. It checks the stream incarnation again before
reporting readiness. Any update for that key advances its watermark, even
if the body cannot be decoded. Other tenants' revisions leave it unchanged.

After backend reconciliation and catch-up, use
`SessionLeaseGrants::from_watch` and install each operation separately.
A writer that replays history needs both grants. A replay reader uses
`SessionLeasePermission::OpenOnly` and receives only the open subject.
Retain the installation handle to withdraw that operation. A later
invalidation cancels in-flight issuance under the older revision.

Use `SessionInvalidationReceiver::holder` for the client's watermark.
The client checks before sending and after opening each reply. It waits
two seconds by default and accepts a timeout up to five seconds. Neither
endpoint retries a missing reply. A new seal can spend another unit even
when the first reply never reached the writer.

Watch loss invalidates existing issuer and holder bindings. On resume,
the watch subscribes from the next revision and reads the exact key again.
Even if recovery finishes before a caller observes the outage, the old
bindings stay invalid. Reconcile the issuer and build fresh bindings after
catch-up. A replaced stream requires a new watch.

## Generation accounting

Provisioning initializes the series in the protected `SEALING_DATA_KEYS`
JetStream bucket with at least three replicas. Each `SessionGenerationRecord`
tracks the current generation, creation time, last reservation time and
units spent. The platform wrap comes first. Customer-managed tenants require
a second wrap under a distinct customer key.

The registry verifies the wraps before charging a unit by compare-and-set.
After 30 days or 2³⁰ units, the same write installs the next generation
and charges its first unit. A conflicting writer reloads the winning record.
An uncertain acknowledgement yields no receipt. The issuer never refunds
a unit after a lost reply or failed append.

`LeasedSessionFactCodec` limits plaintext to 131,072 bytes and the encoded
envelope to 262,144 bytes. It binds each fact to its tenant, stream, subject,
event ID and type. The registry retains only the current generation, so
replay must preserve the historical envelope's exact wraps.

The Session profile excludes the Files object bucket, primary completion
journal and sender recovery journal. Each needs independent store authority.
