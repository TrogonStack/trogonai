# Provider journal sealing leases

Managed provider journal writers request short-lived data-key leases from the
platform secrets service. The contract covers two independent series,
`<tenant>.PROVIDER_PRIMARY_COMPLETIONS` and
`<tenant>.PROVIDER_SENDER_RECOVERIES`. Each store has its own grants, queue,
reply inbox, registry binding and invalidation watch. Neither grant authorizes
a Session command, a Files object operation or a read of the sibling journal.
`SESSION_EVENTS` stays on the
[Session sealing lease](./session-sealing-leases.md) profile.

A sealed journal envelope supplies the exact generation and ordered
wraps needed to open it. The service selects the current generation for a seal.
Every managed journal payload stays under one MiB, so a seal always costs
exactly one unit.

[Sealed content and custody](../adr/0083-sealed-content-envelope.md) ·
[Bus principal](../adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md) ·
[Revocation latency](../adr/0049-revocation-latency-target.md)

## Core NATS boundary

The request is a binary `trogonai.platform.sealing.v1.JournalLeaseRequest` sent
in `PLATFORM` on this subject.

```text
<tenant>.sealing.v1.lease.service.<principal_id>.<store>.<seal|open>
```

`<store>` is `PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES`.
The subject's first token is the tenant account NKey and `service` is the
workload's principal kind. The ID uses the ADR 0082 subject-principal mapping.
The terminal is `seal` or `open`. The receiver derives all four authorization
inputs from the delivered subject. NATS publish permissions bind a workload to
its own principal and its exact subject. The service checks a live grant for
the exact tenant, principal, store and operation before dispatching to custody.
It requires the selected request arm and its series to match the subject.
Headers and the requester's public curve key carry no authorization.

Wildcards, non-service kinds, `SESSION_EVENTS`, `OBJ_files` and the sibling
journal store never match. The issuer ignores requests with a missing or
foreign reply inbox before reading keys or spending a unit.

| Store | Issuer queue | Reply inbox prefix |
| --- | --- | --- |
| `PROVIDER_PRIMARY_COMPLETIONS` | `journal-primary-completion-leases` | `_INBOX.<tenant>.service.<principal_id>.journal-primary-lease` |
| `PROVIDER_SENDER_RECOVERIES` | `journal-sender-recovery-leases` | `_INBOX.<tenant>.service.<principal_id>.journal-sender-lease` |

The NATS client appends a nonempty random suffix under that inbox prefix.
Primary completions and sender recoveries never share a queue or inbox suffix.
The issuer joins
`<tenant>.sealing.v1.lease.service.*.<store>.*` on the store's queue only.

| Request arm | Fields and boundary checks |
| --- | --- |
| `seal` | `series_id` for the trusted journal series and `requested_units` equal to one. The issuer reserves that unit against the current generation by compare-and-set before granting. Units are never returned. |
| `open` | `key_ref` and `wrapped_deks` from the stored envelope. Generation starts at one. The list has one or two wraps with distinct opaque KEK references. Custody authorizes the KEKs, wrapping algorithms and order against historical tenant state, then unwraps the exact supplied bytes under the requested series and generation binding. The platform wrap comes first and the customer wrap is mandatory for the customer-managed tier. |
| `requester_xkey` | A new 56-character public curve NKey for each request. The recipient's private key stays with the requester. The service verifies the NKey type and checksum. |

A wrap's KEK reference is 1–4096 UTF-8 bytes, and its opaque adapter payload
is 1–65,536 bytes. The existing `DataKeyRef` and `DekWrap` carry their
published fields. The journal profile applies these bounds without changing
stored envelopes.

## Reply and authenticated plaintext

The outer reply remains binary `SealingLeaseReply` on the request's original
inbox. A reply contains exactly one outcome. `xkey_sealed_grant` contains the
NATS authenticated `xkv1` box for one binary `JournalLeaseGrant`. The sender
uses the secrets service's private curve key and the request's public curve
key. The holder opens it with its ephemeral private key and the service public
key authenticated in boot material. Framing, refusal codes and size ceilings
match the
[shared sealing lease reply](./files-sealing-leases.md#reply-and-authenticated-plaintext).
A refusal, missing reply or malformed reply grants no access.

| Grant field | Validation after opening the box |
| --- | --- |
| `key` | The exact journal series, nonzero generation and bounded ordered wraps. An open requires equality with the entire request key and wrap list. A seal names the issuer-selected generation and retains the returned wraps with the ciphertext. |
| `data_key` | The 32-byte derived data key for this generation. |
| `seal` or `open` | Must match the request arm. The seal arm carries a naming key. The seal holder requires `reserved_units == 1` before using the grant and can spend that unit once before its deadline. The open arm is empty. |
| `lifetime` | A duration between 54 and 60 seconds inclusive. The holder computes its deadline from request send time using a monotonic clock. Receipt, retry and cache access never extend it. |
| `issuer_invalidation_revision` | The greater of the issuer's fixed initial catch-up boundary and its highest applied invalidation revision for the granted series. The holder requires this revision to be at least its own applied revision for that series. |
| `stream_cutover_sequence` | Must be zero. Managed journals require sealing from the first retained record. |

The inner grant holds derived keys only. Shares, provider locators and private
curve keys stay out of it. Implementations keep decrypted buffers and usable
key copies zeroizing and exclude them from logs, traces and durable records.

## Roles

Separate TLS identities keep each role least-privileged. No role inherits
another's JetStream or publish rights.

| Role | Authority |
| --- | --- |
| Holder | Publishes only its exact lease subjects for one store and operation set. Subscribes only under its store-scoped reply inbox. Holds live grants for that store alone. A writer that also opens history needs both seal and open grants. An open-only client refuses seal locally so a miswire cannot spend a unit. |
| Issuer | Joins the store's lease queue, publishes only to authorized holder inboxes, reads and compare-and-sets the journal series in `SEALING_DATA_KEYS`, and may publish invalidations for that series. Needs registry access and Key Custody for the pinned store. |
| Invalidation monitor | Read-only watch on `SEALING_KEY_INVALIDATIONS` for the exact journal series. Needs stream info, leader message reads, ordered consumer creation and flow control for that bucket, plus its own reply inbox. Never publishes leases, invalidations or registry writes. Issuer and holder each use a separate monitor connection. |
| Registry authority | Privileged owner of `SEALING_DATA_KEYS` for the journal series. Ordinary issuance never creates a series, bucket or stream. |
| Oldest-retained reader | Independent JetStream identity limited to stream info and sequence reads on the pinned journal. Scans sealed envelopes for the lowest retained generation and wraps. Never opens plaintext, never returns a data key and never invents a tenant from unauthenticated metadata. |

A recovery journal record cannot issue a new assignment, restore a retired
binding or rewrite history. Journal leases authorize sealing and opening of
stored journal ciphertext only.

## Invalidation and expiry

`SEALING_KEY_INVALIDATIONS` is a history-one KV bucket in `PLATFORM`. Each
entry's key is the exact journal series ID. Ordering comes from the KV entry
revision. The body carries a reason for disablement, destruction, mandatory
backend use denial or compromise. It does not duplicate the series or revision.
The watch and publisher never create the bucket.

The client requests a fresh lease for each operation. It keeps no grant
cache. It checks the issuer revision against its live series watermark
before returning the key. The issuer advertises the greater of the fixed
initial catch-up boundary and the highest revision applied for this series.
An undecodable entry still advances the series watermark.

Both sides bind to one healthy interval of a watch. Loss of that interval
ends the monitored operation, even if the watch catches up again before
the caller observes the interruption. Re-enter through startup with new
grants after checking for an uncertain outcome. A later stream sequence
cannot raise the initial boundary.

When a mandatory key refuses use, custody publishes `KeyUseDenied` for the
exact journal series and waits for acknowledgment. A failed publish fails
closed and is never reported as a successful denial. Malformed envelopes and
mismatched wrap order do not revoke the tenant's other stores. A watch can stop
an outstanding request before the refusal reaches its caller. A missing reply
never authorizes a retry that reuses a spent unit.

Revisions only compare within the same bucket history. After bucket loss
or replacement, operators must reconcile retained history and re-establish
a trusted boundary before serving. The [revocation target](../adr/0049-revocation-latency-target.md)
applies independently to each holder.

## Generation accounting

The registry uses the protected `SEALING_DATA_KEYS` JetStream bucket. Each
journal generation record tracks the current generation, creation time, last
reservation time and units spent for one boot-pinned store. The platform wrap
comes first. Customer-managed tenants require a second wrap under a distinct
customer key. A registry bound to the sibling journal, `SESSION_EVENTS` or any
other store is refused.

The registry verifies the wraps before charging the single seal unit by
compare-and-set. After 30 days or 2³⁰ units, the same write installs the next
generation and charges its first unit. A conflicting writer reloads the winning
record. An uncertain acknowledgement yields no receipt. The issuer never
refunds a unit after a lost reply or failed append.

The registry retains only the current generation, so an open must preserve the
historical envelope's exact wraps. Delayed appends may store a lower generation
after a higher one, so the oldest-retained reader selects the lowest generation
across the retained history. Key Custody must open both the current and oldest
retained wraps before issuance continues. Missing history, a changed stream,
incomplete prefixes or a failed reconciliation fail closed.

Ordinary startup and lease issuance never create a series, stream or
invalidation bucket. There is no replay that regenerates spent units and no
destructive recovery that rewrites retained journal ciphertext or registry
history. Replacement hosts must retain access to prior key generations for
both journals.

## First generation for a new tenant

Keep writers offline. Enable the credential broker with an authorized tenant
owner, an attested restore fence, Key Custody access and OpenBao data-plane
credentials. [Provision the protected accounting and invalidation streams](./session-sealing-leases.md#generation-accounting)
and both protected journal streams first. The initialization command does
not create streams, repair history or change the restore fence.

Use two independent NATS files per command. Each contains a `tls://` URL
in `url`, an absolute `creds` path and an optional absolute `ca` path.
Give the operator access to the registry and invalidation bucket. Give
the history reader only stream info and sequence reads on its journal,
plus permission to receive replies. Keep both identities separate from
credential releases. Check the broker's principal mapping as well as file
paths. Different paths can authenticate the same principal.

Set `TENANT_ACCOUNT` to the authorized account public key. Run each command
once, only for a new series. Inspect the first result before proceeding.

```sh
trogon-secrets-service --config /etc/trogon/secrets-service.toml \
  journal-series initialize \
  --operator-nats-file /etc/trogon/sealing-operator.toml \
  --history-nats-file /etc/trogon/primary-history.toml \
  --tenant "$TENANT_ACCOUNT" --store PROVIDER_PRIMARY_COMPLETIONS \
  --confirm-first-creation "${TENANT_ACCOUNT}.PROVIDER_PRIMARY_COMPLETIONS"
```

```sh
trogon-secrets-service --config /etc/trogon/secrets-service.toml \
  journal-series initialize \
  --operator-nats-file /etc/trogon/sealing-operator.toml \
  --history-nats-file /etc/trogon/recovery-history.toml \
  --tenant "$TENANT_ACCOUNT" --store PROVIDER_SENDER_RECOVERIES \
  --confirm-first-creation "${TENANT_ACCOUNT}.PROVIDER_SENDER_RECOVERIES"
```

Creation requires a missing registry entry and no retained envelope for
the series. A tombstone, corrupt record or incomplete history prevents
creation. The operator checks the fence again before the conditional write
and verifies generation 1, zero spent units, absent retained history and
an unchanged fence afterward. On an uncertain result, keep writers offline
and inspect the registry, history and restore fence. Never automatically
retry creation or delete a record to start over.

## Configure the paired issuers

Use the Secrets binary with `connector-authority`, an enabled broker and
[Session issuer](./session-sealing-leases.md). Both journals use the
authorized Session tenant. Add this section to the service configuration
or set `TROGON_SECRETS_JOURNAL_LEASE_BOOT_FILE` to the absolute path.

```toml
[journal_lease]
boot_file = "/etc/trogon/journal-issuers.toml"
```

Omit the setting to leave both issuers disabled. The resolved configuration
dump reports the path without opening the file. A configured service
refuses to start without Session issuance or with an incomplete pair.

The following boot document grants Quinn and Remy access to their primary
completion history. Only Quinn can use the sender recovery journal. Replace
the service IDs with the exact outcome writer principals from the gateway.
Each operation occupies one grant. Duplicate grants and wildcards are refused.

```toml
[primary_completions]
capacity = 4
xkey_seed = "file:///run/secrets/primary-issuer"
grants = [
  { service = "quinn", operation = "seal" },
  { service = "quinn", operation = "open" },
  { service = "remy", operation = "seal" },
  { service = "remy", operation = "open" },
]
issuer_nats = { url = "tls://nats.internal:4222", creds = "/etc/trogon/primary-issuer.creds" }
monitor_nats = { url = "tls://nats.internal:4222", creds = "/etc/trogon/primary-monitor.creds" }
history_nats = { url = "tls://nats.internal:4222", creds = "/etc/trogon/primary-history.creds" }

[sender_recoveries]
capacity = 2
xkey_seed = "file:///run/secrets/recovery-issuer"
grants = [
  { service = "quinn", operation = "seal" },
  { service = "quinn", operation = "open" },
]
issuer_nats = { url = "tls://nats.internal:4222", creds = "/etc/trogon/recovery-issuer.creds" }
monitor_nats = { url = "tls://nats.internal:4222", creds = "/etc/trogon/recovery-monitor.creds" }
history_nats = { url = "tls://nats.internal:4222", creds = "/etc/trogon/recovery-history.creds" }
```

For a private CA, set `tls_ca` on each connection. For certificate
authentication use the absolute `tls_cert` and `tls_key` paths together.
Use six distinct identities separate from Session and release credentials.
For replies allow each role its own
`_INBOX.journal.<primary|recovery>.<issuer|monitor|history>.>` subscription,
replacing both selectors with single tokens. The issuer handles exact
lease requests and registry accounting. The monitor follows invalidations.
The history reader needs only stream info and sequence reads.

Dedicated overrides use `TROGON_SECRETS_JOURNAL_LEASE_`, then `PRIMARY_`
or `RECOVERY_`, then `CAPACITY`, `XKEY_SEED` or a role and NATS field such
as `HISTORY_NATS_TLS_CA`. Set secret fields to `env://NAME` or
`file:///absolute/path` references. Keep the two issuer curve keys distinct
from each other, Session and releases. Pin their public keys independently
in the [gateway](../how-to/serve-team-rosters.md).

The service starts broker, Session and release traffic only after both
journal issuers report readiness. Losing either issuer stops the other
and shuts down the service. Reconcile stored history before restarting.

## Runtime owners

The runtime owners provide the admitted service principal IDs and per-tenant
grants for each journal store, the authenticated issuer xkey in boot material,
the authoritative registry and stored-wrap validation, the shared invalidation
bucket, separate monitor connections and the least-privileged oldest-retained
readers. The native issuer repeats the retained history and current key
checks every 30 seconds. A failed proof, a proof exceeding five seconds or a
changed generation stops serving. The supervisor must reconcile before
restarting.

`NativeJournalLeaseIssuers` supervises one primary issuer and one recovery
issuer for the same tenant. It requires a different curve key for each store
and signals readiness only after both issuers confirm authority. If either
issuer stops, the supervisor cancels and joins the other. See
[serving team rosters](../how-to/serve-team-rosters.md) for gateway setup.
