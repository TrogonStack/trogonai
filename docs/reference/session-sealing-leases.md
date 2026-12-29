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
grant list. The binary requires the native broker with Connector authority,
the tenant's Key Custody data plane and an initialized registry. Set
`session_lease.boot_file` to the path of a separate TOML document.
`TROGON_SECRETS_SESSION_LEASE_BOOT_FILE` overrides that path.
Keep the issuer's private xkey distinct from the release xkey.
Give workloads only the issuer's public key.

For a broker that maps TLS certificates to NATS identities, use a dedicated
certificate and key for each connection. The following document names
mounted files.

```toml
xkey_seed = "file:///run/secrets/session-issuer.xkey"

[issuer_nats]
url = "tls://nats.internal:4222"
tls_ca = "/etc/trogon/nats-ca.pem"
tls_cert = "/etc/trogon/session-issuer.pem"
tls_key = "/run/secrets/session-issuer.key"

[monitor_nats]
url = "tls://nats.internal:4222"
tls_ca = "/etc/trogon/nats-ca.pem"
tls_cert = "/etc/trogon/session-monitor.pem"
tls_key = "/run/secrets/session-monitor.key"
```

Permit replies on `_INBOX.issuer.>` for the issuer and `_INBOX.monitor.>`
for the monitor. The two roles use separate connections. Neither inherits
shared `NATS_*` settings. Restrict the issuer to the lease queue, authorized
workload reply subjects, registry access and the invalidation permissions
below. Grant the monitor read access only as described under invalidation
and recovery. A missing issuer dependency stops startup of the combined
service. Leaving issuance disabled keeps the ordinary release path.

The issuer waits for monitor catch-up and backend reconciliation. The
broker's configured Session history reader must name the same tenant and
`SESSION_EVENTS` stream. Give that reader stream info and leader message
reads. It inspects sealed envelopes without opening message text. A delayed
append can carry an older generation, so the reader selects the lowest
generation for the tenant across the retained history.

Key Custody must open both the current and oldest retained wraps. The
issuer checks the registry and invalidation watermark again before joining
the queue. It repeats the backend check every 30 seconds. Missing history,
a changed stream, more than 65,536 retained records, or a check that exceeds
five seconds prevents issuance. Restart with fresh reconciliation after
authority loss.

The issuer also needs stream info for `KV_SEALING_KEY_INVALIDATIONS` and
permission to publish to the single subject
`$KV.SEALING_KEY_INVALIDATIONS.<tenant>.SESSION_EVENTS`. Keep this write
permission off the monitor, writer and reader identities. Bind
`SessionInvalidationPublisher` before constructing generation custody.

When a mandatory key refuses use, custody publishes `KeyUseDenied` for
the series and waits for acknowledgment. A failed publish makes custody
unavailable. Malformed envelopes and mismatched wrap order do not revoke
the tenant's other leases. A watch can stop an outstanding request before
the refusal reaches its caller. A missing reply never authorizes a retry.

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

An operator can provision both protected streams before service startup.
Use a separate TOML file with a `url` beginning with `tls://`, an absolute
`creds` file path and an optional absolute `ca` path.

```sh
trogon-secrets-service sealing-streams provision \
  --operator-nats-file /etc/trogon/sealing-operator.toml --replicas 3
```

The command creates missing streams and validates existing ones. It leaves
incompatible streams unchanged. It does not initialize any tenant keys.

### First Session generation

Only an operator can initialize generation 1. Run this command once for
a new series, before enabling writers. Set `TENANT_ACCOUNT` to the account
public key in the authorized tenant owners map.

```sh
trogon-secrets-service --config /etc/trogon/secrets-service.toml \
  session-series initialize \
  --operator-nats-file /etc/trogon/sealing-operator.toml \
  --tenant "$TENANT_ACCOUNT" \
  --session-namespace sessions \
  --minimum-replicas 3 \
  --confirm-first-creation "${TENANT_ACCOUNT}.SESSION_EVENTS"
```

The operator file supplies authenticated TLS credentials for
`SEALING_DATA_KEYS` and `SEALING_KEY_INVALIDATIONS`. The command uses the
same file validation as `sealing-streams provision`. It reads retained
events with the configured Session history reader identity. Its
`ready_session_history` tenant, namespace and minimum replica count must
match the arguments. The namespace never establishes tenant identity.

Enable the broker and configure Key Custody NATS, the OpenBao data-plane
workload JWT and an independently managed restore fence. Provision the
protected streams, Key Custody view and fence before initialization.
Ordinary startup and lease issuance never create a series.

Initialization refuses an existing generation, a registry tombstone,
retained facts for the series, incomplete or malformed history, or a
changed stream incarnation. The operator must confirm that this is a
new series even if no history remains. This command cannot recover
a restored series.

The command checks the restore epoch before creation and verifies the
history, unspent first generation and epoch afterward. If verification fails
or the write acknowledgment is lost, generation 1 may already exist. Keep writers
stopped and inspect the registry, retained history and restore fence.
Do not retry automatically.

The registry uses the protected `SEALING_DATA_KEYS`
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
