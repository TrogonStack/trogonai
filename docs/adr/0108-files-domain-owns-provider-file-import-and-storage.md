---
number: "0108"
slug: files-domain-owns-provider-file-import-and-storage
status: draft
date: 2026-12-10
---

# ADR#0108: A Files Domain Imports and Stores Provider Files Through the Connector Relay, and Board Keeps Only a Provider Reference and Its Availability

## Context

Board ingests Slack and GitHub through `trogon-gateway`
([ADR#0107](./0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md)). Provider messages carry attachments: a Slack message lists files, a
GitHub release lists assets, and an issue or comment body links uploaded user
attachments. None of these arrive as bytes. Each is a provider handle that only
a holder of the provider credential, or for public content an anonymous client,
can redeem.

Three constraints shape where redemption happens:

1. **Board must not hold provider credentials.** Connections, custody and the
   authorized relay ([ADR#0092](./0092-third-party-connection-model.md) to [ADR#0096](./0096-connection-use-by-agents.md)) exist so that no business service
   holds a provider token. A Board that fetched provider files would need one.
2. **Board should not hold provider file bytes.** Board today stores direct
   uploads in its own object store bucket, `board-attachment-blobs`, keyed
   `{board}/{attachment_id}`, with a 4 MiB limit for inline attachments
   (`attachments/constants.rs`) and 100 MiB for direct uploads
   (`attachments/direct/constants.rs`). It reads them back through
   `readable_attachment`, which loads the attachment record, uploader included,
   from the stored object's description and then authorizes the caller. That
   store was sized for user uploads into a message, not for provider files that
   need integrity checks against the provider, sealing and garbage collection.
3. **The gateway stays a verbatim transport.** [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) already rejected
   fetching in the gateway, and [ADR#0107](./0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md) keeps the gateway ignorant of boards.

[ADR#0044](./0044-inbound-media-fetch-out-of-band.md) placed redemption in a per-platform downloader that holds the platform
token. That fits a bot channel whose token the downloader already shares with
the bridge. It does not fit a connected provider: the token lives in custody,
and only the relay may inject it. A component that fetches provider files must
therefore use the relay, under a grant, and never see the credential.

Today the Slack and GitHub translators record no attachments at all: both build
the Board message with an empty attachment list, and Slack's `file_share`
subtype is ignored. Provider files are dropped, not fetched.

The project has no deployments and no stored data, so the contracts can be
chosen cleanly without migration.

## Decision

### 1. A bounded context named Files owns provider file import and storage

The new bounded context is **Files**. Its Rust crates live under
`rsworkspace/crates/files/` and its protobuf packages under `trogonai/files/*`,
following [ADR#0034](./0034-rust-crate-domain-grouping.md) and [ADR#0045](./0045-event-sourced-service-module-layout.md). The name "Media" is not used, because channel
media ([ADR#0044](./0044-inbound-media-fetch-out-of-band.md)) already owns it.

The first aggregate is `FileImport`: one provider file that a tenant asked to
have imported. A later sibling aggregate, `FileUpload`, will cover bytes a
person uploads directly. Both will share the storage, integrity and read rules
below.

Files owns:

- the import lifecycle of a provider file, from request to stored or failed;
- fetching the bytes through the connector relay under a workload grant
  ([ADR#0109](./0109-workload-held-connection-grants.md));
- storing, sealing and serving those bytes.

Files does not:

- hold, resolve or refresh provider tokens, or see a `SecretRef`;
- decide which end user may see a file; Board does;
- parse provider messages or webhooks; the Board translator does;
- know about threads, issues, boards or any other caller concept;
- scan content for malware;
- deduplicate content, within a tenant or across tenants (section 13).

Version 1 covers Slack files and GitHub release assets. GitHub user
attachments, in public and private repositories alike, are future work
(section 13).

### 2. A FileImport is identified by its tenant and its provider reference

`FileImportId` is a UUIDv5 under a fixed Files namespace over a canonical
encoding of the tenant account id followed by the `ProviderFileRef`. The
canonical encoding is domain-separated, the same technique [ADR#0107](./0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md) uses for
command ids: the tenant, the variant tag and the variant's identity fields
each follow their length, as Board's gateway ingress encodes its command id
inputs, so two imports that differ in tenant or in any identity field never
share an id.

The tenant is in the id, not only in the stream's location, because the id
leaves the tenant account: it travels in download tickets (section 10), relay
audit context ([ADR#0109](./0109-workload-held-connection-grants.md)) and platform logs, all of which are read by shared
components. A globally unique id means that a ticket, a log line or a cache key
can never name another tenant's import, even if a later bug drops a tenant
check. The id still means nothing outside its tenant's stream.

`ProviderFileRef` is a oneof. Identity fields form the id; locator fields help
the fetcher reach the file and are excluded from the id, because they can
change while the file stays the same:

| Variant | Identity fields | Locator fields |
| --- | --- | --- |
| Slack file | `team_id`, `file_id` | none |
| GitHub release asset | `installation_id`, `repository_id`, `asset_id` | `owner`, `repo` |

Each variant may carry an optional `provider_revision` identity field for a
provider that replaces content under a stable id. A different revision is a
different import.

The ref includes the receiving installation: the Slack team, or the GitHub App
installation. A provider handle is only meaningful to the credential that
received it, for the reason [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) gives for keying readiness by account, so
the same file seen through two installations is two imports. The
installation is also the provider account every fetch is checked against
([ADR#0109](./0109-workload-held-connection-grants.md), section 3).

GitHub's release asset endpoint is addressed by owner and repository name
(`/repos/{owner}/{repo}/releases/assets/{asset_id}`), so `repository_id` alone
cannot build the path. The translator copies `owner` and `repo` from the
webhook payload into the ref's locator. If the fetch answers `404` and the
repository may have been renamed, the worker resolves the current name once
with `GET /repositories/{repository_id}` and retries; the id is unaffected.

The `FileImport` stream lives in the tenant's own NATS account. Tenant
isolation comes from the account ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md)) and the resolver declares the
subject scope it writes into ([ADR#0027](./0027-decider-multi-tenancy-primitive.md)). The stream name, for example
`FILES_EVENTS`, is fixed by the wire contracts, not by this ADR.

### 3. Stored content is a claim check that names one exact object

`FileStored` records a `ClaimCheck { StorageLocator storage_ref; Digest digest; }`
in the shape [ADR#0068](./0068-reference-fields-say-they-are-references.md) requires, matching
`trogonai.library.skills.v1alpha1.ClaimCheck` and
`trogonai.connections.types.v1alpha1.Digest` (algorithm `sha256`, 32-byte
value). Files declares its own copies in a Files types package, as each domain
already does. The `StorageLocator` names the exact object the stored bytes were
written to (section 7); a claim check never names a prefix or a "latest"
object.

### 4. Events

Package `trogonai.files.imports.v1alpha1`. Names follow [ADR#0014](./0014-command-and-query-naming.md) and field
vocabulary follows [ADR#0040](./0040-contract-field-vocabulary.md); exact field numbers belong to the protobuf PR.

| Event | Fields | Meaning |
| --- | --- | --- |
| `FileImportRequested` | `provider_ref`, location hint, `declared { file_name, media_type, declared_size }`, `connection`, `requester_ref`, `max_bytes` | The import exists and attempt 1 is open |
| `FileImportShared` | `requester_ref` | A new requester reference joined the requester set |
| `FileImportConnectionChanged` | `requester_ref`, `connection` | A later `ImportFile` or `RetryFileImport` replaced the connection after a `CONNECTION_UNAVAILABLE` failure |
| `FileImportAttemptStarted` | `attempt`, `started_at`, `attempt_deadline` | A worker holds a fetch slot for the open attempt, and its deadline starts |
| `FileStored` | `attempt`, `claim_check`, `size`, sniffed `media_type`, `stored_at` | Terminal success for the open attempt |
| `FileFetchFailed` | `attempt`, `reason`, `retryable`, `detail`, and for an abandonment the sweeper's `observed_at` | Terminal failure for the open attempt |
| `FileImportRetried` | `requester_ref`, `attempt` | A new attempt opens after a failure |
| `FileExpunged` | `reason` | Bytes are removed (later phase) |

Attempts are numbered from 1. `FileImportRequested` opens attempt 1 and each
`FileImportRetried` names, in `attempt`, the number of the attempt it opens, so
the `attempt` of every other event names one attempt that an earlier event
opened. There is no separate retry counter: the number of user retries is the
latest attempt minus one.

The location hint is provider metadata the fetcher may use to reach the file,
for example a Slack `url_private_download`. It is never authority: the grant's
fixed ceiling decides what may be fetched ([ADR#0109](./0109-workload-held-connection-grants.md)), and the hint must match
it.

`requester_ref` is the opaque reference of section 5, which Board fills with
`(board_id, attachment_id)`. It is a payload field, trusted because only
Board's service principal may send the commands that carry it.

`connection` names the credentialed connection the import fetches under. It
is a `ConnectionResourceName`, the connection's custody project and
`ConnectionId`. [ADR#0040](./0040-contract-field-vocabulary.md)'s `<referent>_id` spelling is for a bare id, and
this field holds the whole resource name, so it is named for its referent,
as connector control contracts already name a `ConnectionResourceName` field
`connection`. The import never records a `ConnectionRef`.
A `ConnectionRef` also pins the configuration digest and connector release,
and `UpgradeConnector` changes those under the same id
([ADR#0092](./0092-third-party-connection-model.md), section 4; token rotation
and `ReplaceCredentialBindings` keep the `ConnectionRef`); the relay
rejects a request whose `configuration_digest` is no longer the connection's
current one. The worker therefore resolves the connection's current
`ConnectionRef` from connection state at fetch time, for every attempt, and
uses a grant issued for that reference (section 6).

A GitHub release asset download redirects to a storage host, which is fetched
under the custody project's anonymous connection instead. There is one
anonymous connection per custody project, and the worker resolves it from the
credentialed connection's project at fetch time, so the import records only
the credentialed connection ([ADR#0109](./0109-workload-held-connection-grants.md), section 4).

The Files stream is a sensitive stream in [ADR#0083](./0083-sealed-content-envelope.md)'s sense: `declared.file_name`
and the location hint describe customer content, so the stream is sealed for
customer managed key tenants like the session streams.

`FileFetchFailed.reason` is one of:

| Reason | Typical cause | Retryable by default |
| --- | --- | --- |
| `NOT_FOUND` | Provider 404, deleted file | No |
| `ACCESS_DENIED` | 401 or 403, Slack HTML sign-in page | No |
| `TOO_LARGE` | Declared or received size over `max_bytes` | No |
| `UNSUPPORTED_SOURCE` | A ref variant or host this deployment cannot fetch | No |
| `INTEGRITY_MISMATCH` | Relay digest, local digest, or provider digest disagree | Yes |
| `CONNECTION_UNAVAILABLE` | No permitted connection, reconnect required, grant refused, grant account differs from the ref's | Yes |
| `CREDENTIAL_ECHO` | The relay found the credential in the response | No |
| `ATTEMPT_ABANDONED` | A started attempt passed its deadline, or an unstarted one ran out of deliveries, with no recorded result (section 6) | Yes |
| `PROVIDER_UNAVAILABLE` | 5xx, timeouts, or retry budget exhausted | Yes |
| `STORAGE_UNAVAILABLE` | The object store refused or timed out the write on the last delivery | Yes |

`retryable` says whether a user retry can plausibly succeed. It does not cause
an automatic retry; transient retries happen before a failure is recorded
(section 6).

### 5. Commands are authorized by principal kind and type, carry the requester as payload, and answer the same way when they arrive again

All commands run through `CommandExecution` with a caller-supplied
`command_id` ([ADR#0057](./0057-decider-command-nats-binding.md), section 6), and every Files command declares
`WritePrecondition::StreamUnchanged`: the host appends the decided events
only if the import's stream is still at the revision its replay observed
(`resolve_write_precondition` in `trogon-decider-runtime/src/execution.rs`).
Files callers never send [ADR#0057](./0057-decider-command-nats-binding.md)'s optional `expected_revision` (section 4),
so the declared precondition alone guards every append. The guarantee of one
terminal result per attempt depends on it: two commands that each decide
against the same open attempt, such as a slow worker's `RecordFileStored` and
the sweeper's `AbandonFileImportAttempt`, cannot both append. The second
fails as a write conflict, is sent again, and is decided against the attempt
the first one closed. A weaker precondition such as `Any` would let both
append, and an attempt would record two terminal results. The command id only makes event ids deterministic
(`CommandExecution::with_command_id`), so a redelivered command that decides
the same events again is dropped as a duplicate append. It is not a reply
cache: a retried command is decided again against current state, which by then
may include its own effect. Every command below is therefore written so that,
arriving after its own effect, it still answers success.

The reply to an accepted command is [ADR#0057](./0057-decider-command-nats-binding.md)'s `DecideResponse`: the stream
position and the events appended, nothing else. It carries no import status. A
caller that needs the status, including after a command that appended nothing,
asks the `GetFileImport` query below.

`decide(state, command)` receives no principal, and the host does not persist
the `CommandPrincipal` it derived from the subject. Authorization therefore
happens entirely in the host's `CommandAuthorizer`, before state is read, on
what it can see: the principal ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md), section 2) and the command type. No
runtime change is needed.

| Command | Accepted only from |
| --- | --- |
| `ImportFile`, `RetryFileImport` | Board's service principal |
| `StartFileImportAttempt`, `RecordFileStored`, `RecordFileFetchFailure` | The Files worker's service principal |
| `AbandonFileImportAttempt` | The Files sweeper's service principal |

Who asked for a file is a payload field, not the principal. `ImportFile` and
`RetryFileImport` carry a `requester_ref`, which Files treats as opaque and
compares for equality only; Board fills it with its `(board_id,
attachment_id)`. The import's requester set is a set of these references.
Because only Board's service principal may send these commands, only Board
adds references, and Board fills them only from its own attachment records.

`decide` also has no clock. `StartFileImportAttempt` carries a `started_at` and
`AbandonFileImportAttempt` an `observed_at`, each supplied by the trusted
worker or sweeper and recorded in the event, and the decider compares
deadlines against those values only.

- `ImportFile` on a new id emits `FileImportRequested` with the
  `requester_ref`. On an existing id with a new `requester_ref` it emits
  `FileImportShared`, adding that reference to the requester set. On an
  existing id with a known reference it emits nothing.

  `ImportFile` and `RetryFileImport` both carry a `connection`, the
  connection Board resolves for the ref's provider account when it sends the
  command. The decider cannot see a connection's live standing, so it replaces
  a connection only from recorded state, and only when the import's latest
  attempt failed with `CONNECTION_UNAVAILABLE` and the command names a
  different connection. `ImportFile` replaces it only when it also adds a new
  `requester_ref`, emitting `FileImportConnectionChanged` after
  `FileImportShared` in the same append, so a later retry fetches under the
  new connection. An `ImportFile` from a requester already in the set emits
  nothing, whatever connection it names: it is the same request arriving
  again, possibly after the stream's duplicate window, and deciding it anew
  could put back a connection that a later command had already replaced. A
  known requester changes the connection with `RetryFileImport`, whose floor
  orders it against other commands. While an attempt is open, after
  `FileStored`, or after a failure with any other reason, the recorded
  connection stays and a different `connection` is ignored. An `UpgradeConnector` keeps the connection's id
  and needs no replacement, because the worker resolves the current
  `ConnectionRef` on every attempt (section 4). A replacement naming
  another provider account is caught before any fetch, by the worker's and the
  relay's account checks ([ADR#0109](./0109-workload-held-connection-grants.md), section 3).
- `StartFileImportAttempt` names the open attempt and its `started_at`, and
  emits `FileImportAttemptStarted` with the attempt's deadline, `started_at`
  plus the delivery budget (section 6). For an attempt already started it
  answers success with no events and keeps the recorded deadline. For a closed
  attempt it is refused, and the worker acknowledges the delivery without
  fetching, so a start that arrives after an abandonment never spends a fetch.
- `RecordFileStored` names an attempt and a claim check. The claim check's
  `storage_ref` must lie under `imports/{file_import_id}/{attempt}/` for this
  import and the named attempt (section 7); any other `storage_ref` is refused,
  so the worker cannot record an object another import or attempt wrote. For
  the open attempt it emits `FileStored` and closes the attempt. For an attempt
  that a `FileStored` with the same claim check already closed, it answers
  success with no events, as already applied, so a worker that retries its own
  record after a lost reply settles as accepted. Any other `RecordFileStored`
  is refused: a different claim check for a stored attempt, or any claim check
  for a failed or superseded attempt.
- `RecordFileFetchFailure` closes the open attempt with `FileFetchFailed`. For
  an attempt already closed by a `FileFetchFailed` with the same reason it
  answers success with no events; for any other closed attempt it is refused.
- `AbandonFileImportAttempt` closes an open attempt with `FileFetchFailed`,
  reason `ATTEMPT_ABANDONED`, under one of two causes (section 6):
  `DEADLINE_PASSED`, accepted only for a started attempt whose
  `attempt_deadline` is before the command's `observed_at`, and
  `DELIVERIES_EXHAUSTED`, accepted only for an attempt that was never started.
  For an attempt already abandoned it answers success with no events; for any
  other closed attempt, or a started one inside its deadline, it is refused.
- `RetryFileImport` requires its `requester_ref` to be in the requester set
  and carries a floor N, the attempt the requesting attachment last settled
  from. It opens attempt N+1 with `FileImportRetried` only when the import's
  latest attempt is N and that attempt failed. In every other state, an
  attempt open, a later attempt already opened by another retry, or
  `FileStored`, it answers success with no events. The floor makes the
  command idempotent by state, not only by `command_id`: a replay outside the
  stream's duplicate window, which would otherwise be decided again and open
  another attempt, finds the latest attempt past N and appends nothing. When
  it opens N+1 after a `CONNECTION_UNAVAILABLE` failure and names a different
  `connection`, it emits `FileImportConnectionChanged` before
  `FileImportRetried`, in the same append, so the new attempt fetches under
  the new connection. After any other failure the new attempt keeps the
  recorded connection.

`GetFileImport` is a query, answered from the import's stream by the Files
host, never from the decider reply. It takes a `file_import_id` and a
`requester_ref`, is accepted only from Board's service principal, and answers
only when the reference is in the requester set. It reads through the
decider store's `StreamRead::read_stream`, which resolves the stream's current
position from the Files stream itself and reads up to it. The Files stream
never enables `allow_direct` or `mirror_direct`, and the query is never
answered from a projection, so its answer never comes from a replica or view
behind the stream. It returns the latest attempt with its status (`PENDING`, `STORED`, or `FAILED` with its
reason and `retryable`) and, when stored, the claim check.

`GetFileImport` serves Board only. Files' own components read state without
it: the Files worker and the Files sweepers, orphan and abandonment alike,
read the import's stream directly through the same `StreamRead::read_stream`,
at the stream's current position, under read-only access to the Files stream
that tenant provisioning grants to the worker's and the sweeper's service
principals. They decide from the replayed events themselves, never from a
requester-scoped answer, because they act on an attempt, not on behalf of a
requester, and hold no `requester_ref` to present. Board never reads import
state this way: its wake-up consumer (section 9) only learns when to ask, and
the answer always comes from `GetFileImport`.

### 6. Transient retries stay in the worker; the decider's answer, not the transport, settles a delivery

A Files worker reads the Files stream on its own durable consumer and acts on
`FileImportRequested` and `FileImportRetried`. JetStream cannot select those
two types for it: `trogon-decider-nats` stores every event on its stream's
subject and puts the event type in the `Trogon-Event-Type` header
(`stream_store.rs`), so a subject filter can narrow the consumer to the Files
stream's subjects, never to an event type. The worker filters in process: it
reads the header and acknowledges any other type at once, before decoding the
payload. The consumer's `max_ack_pending` therefore counts every unacknowledged
message, ignored types included, not only fetches. It is set to the fetch cap,
4 per tenant (section 7), which keeps the cap a hard upper bound on concurrent
fetches; an ignored event holds a slot only until its immediate
acknowledgement, so it can briefly lower the number of fetches in flight but
never raise it. Raising the fetch cap raises `max_ack_pending` to the same
value, never above it.

A running worker or sweeper refuses to start against a worker consumer whose
policy drifted from what it expects, and names the field. Provisioning
updates the fields NATS can change in place, such as `max_deliver`,
`ack_wait`, `max_ack_pending`, the backoff, the subject filter and
`headers_only`. NATS cannot change `deliver_policy` or `ack_policy` in place,
so provisioning refuses those too, with a recovery that recreates the
consumer instead: delete it and provision again. The new consumer delivers
the Files stream from the start, the worker acknowledges every delivery of an
attempt that already closed, and the backstop and the advisory path ignore
evidence the old consumer left (below).

For each delivery of an opening event the worker:

1. Reads the import's current state with `read_stream` (section 5) and stops,
   acknowledging the message, if the attempt the message opened is no longer
   open. A closed attempt never spends a fetch under a grant. A failed read
   of the store is negatively acknowledged and redelivered, and so is a
   stream that holds an event the worker cannot decode or fold, or an import
   field it cannot turn into a fetch request: the event may come from a newer
   format, which a newer worker can read during a rollout, and exhaustion and
   the advisory close the attempt otherwise. Only an import subject no
   version can read is acknowledged and reported.
2. Sends `StartFileImportAttempt` with its own clock reading as `started_at`,
   which starts the attempt's deadline on its first delivery and leaves it
   unchanged on later ones.
3. Checks that the provider account recorded in the FILE_IMPORT grant it is
   about to use (the Slack team or GitHub installation, [ADR#0109](./0109-workload-held-connection-grants.md), section 3)
   equals the account in the import's `ProviderFileRef`, before every use of
   the grant, including a reused one. The grant must be one issued for the
   recorded connection's current `ConnectionRef`, which the worker resolves
   from connection state on each delivery (section 4); a grant for an earlier
   configuration is renewed first. A mismatch, or a connection that no longer
   resolves, is a terminal `CONNECTION_UNAVAILABLE` failure, never a fetch. It
   then fetches under that grant and writes the bytes to an object named for
   this delivery (section 7).
4. Records the outcome with `RecordFileStored` or `RecordFileFetchFailure`.

A transient provider failure (a 429 or 5xx, a relay capacity refusal, a dropped
connection) is negatively acknowledged with a delay. A fetch or object write
that has not finished by the delivery's work deadline, `ack_wait` less a
reserve for the outcome record after the delivery arrived, counts as one: it is
cut short and negatively acknowledged, so no delivery outlives its `ack_wait`
and is handed to a second worker while the first still holds it. On the last
delivery a fetch cut short is recorded as `PROVIDER_UNAVAILABLE`, and a write
the object store refused or timed out as `STORAGE_UNAVAILABLE`. The worker's consumer
keeps a fixed `ack_wait` and sets no JetStream `BackOff`, because a `BackOff`
list replaces `ack_wait` with its first entry and would cut a slow fetch short.
Instead the worker holds its own list of redelivery delays and sends the i-th
retry as a nak with delay `backoff[i]`; a provider `Retry-After` is honored
only up to that value, never beyond it, so the delivery budget below stays
fixed. Those retries never reach the stream. An integrity mismatch (section
8) is also retried in place by the next delivery, up to the consumer's limit,
before it is recorded.

A terminal failure, or the last delivery the consumer allows, is recorded with
`RecordFileFetchFailure` before the message is acknowledged, as [ADR#0044](./0044-inbound-media-fetch-out-of-band.md)
requires of its downloader. Settling then depends on the decider's answer,
told apart by the `ErrorInfo.domain` of the `google.rpc.Status`
([ADR#0057](./0057-decider-command-nats-binding.md), section 5):

- **Accepted**, including already applied: the message is acknowledged.
- **Refused by the Files module:** a `FAILED_PRECONDITION` whose
  `ErrorInfo.domain` is the Files module's domain. The decider has a settled
  answer that a redelivery cannot change, and the message is acknowledged.
- **Anything else redelivers:** a transport error (the decider cannot be
  reached or does not answer), and every status the host decided rather than
  the module, whose domain is `trogonai.decider.v1`: `RESOURCE_EXHAUSTED` load
  shedding, a write conflict, `UNAVAILABLE`, `INTERNAL`, and also
  `PERMISSION_DENIED`, which for a correctly deployed worker can only be a
  transient authorizer or configuration fault. The message is negatively
  acknowledged and redelivered, so a host fault is never mistaken for a
  settled refusal.

After a module refusal the worker never deletes the object it wrote. A refusal
is decided against a state the worker did not see, and deleting on it would
race the sweeper's reading of the same stream; the orphan sweeper removes the
object once the stream proves no `FileStored` can name it (section 7).

If even the last delivery cannot write its record, the consumer may never
deliver the message again (as [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) notes for an exhausted consumer), and
the attempt would stay open, with `RetryFileImport` a no-op. A Files sweeper
closes such an attempt with `AbandonFileImportAttempt`, under one of the two
causes below. It supplies its own clock reading as the command's
`observed_at`, since the decider has no clock of its own (section 5), and it
reads import state with `read_stream` (section 5).

Both causes measure against the same delivery budget, the longest a message
can keep being delivered after its first delivery:

`delivery_budget = sum(backoff) + max_deliver x ack_wait + margin`

- **A started attempt past its deadline** (`DEADLINE_PASSED`). The deadline is
  set by `FileImportAttemptStarted`, so it counts from the first delivery that
  held a fetch slot, never from when the attempt opened: an attempt queued
  behind the per-tenant concurrency cap has no deadline yet and is never
  abandoned for waiting. The deadline is the delivery budget from that point:

  `deadline = started_at + delivery_budget`

  In the budget, `backoff` is the worker's list of nak delays, one per
  redelivery, each a cap that `Retry-After` never exceeds, and `ack_wait` is the consumer's
  fixed acknowledgement wait, at least the longest fetch plus the object write
  and the outcome record, so that every delivery can finish before it is
  redelivered. A delivery that ends by timing out instead of a nak is
  redelivered after `ack_wait` with no added delay, which the formula already
  covers. In version 1, with `max_deliver` 5, nak delays of 10, 30, 60 and 120
  seconds, an `ack_wait` of 60 seconds (the finite profile's 30 second
  operation, a whole-object write of at most 8 MiB and the record) and a
  60 second margin, the budget is 220 + 5 x 60 + 60 = 580 seconds, and the
  deadline 580 seconds after `started_at`. A larger fetch under [ADR#0110](./0110-bounded-download-relay-transport-profile.md)
  raises `ack_wait`, and the budget and deadline with it. The sweeper finds
  such attempts by the periodic scan below.
- **An attempt that was never started** (`DELIVERIES_EXHAUSTED`): the worker
  could not reach the decider on any delivery of the event that opened it, so
  `StartFileImportAttempt` never landed. Two paths detect it. The advisory is
  the fast path, and the scan is the backstop that cannot be lost.

  The fast path: the worker consumer's max-deliveries advisory names the
  opening event. The advisory is published on core NATS, at
  `$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.{stream}.{consumer}`, and a
  core message with no subscriber is lost, so a Files advisory stream in the
  tenant account captures that subject for the worker's consumer. The
  sweeper reads the advisory stream on its own durable consumer, looks up the
  event at the advisory's stream sequence, and acknowledges the advisory only
  after `AbandonFileImportAttempt` is accepted or refused by the module. The
  advisory can still be lost, for example when the advisory stream has no
  leader at the moment it is published, or was provisioned after the worker
  consumer, so it is never the only path.

  The advisory stream outlives the consumer it reports on, so the sweeper
  acts on an advisory only when it describes the current worker consumer:
  the server raised it at or after that consumer's creation time. An earlier
  advisory is stale, because the consumer it names was replaced and the
  current one delivers the event again; the sweeper acknowledges it and does
  nothing. An advisory raised under a lower `max_deliver` than the consumer
  has now still counts: raising the limit in place never redelivers a
  message that was already exhausted.

  The sweeper reads the import's stream for an advisory the way the worker
  does. A failed read of the store, or a stream that holds an event the
  sweeper cannot decode or fold, is negatively acknowledged and redelivered,
  so a newer sweeper can close the attempt during a rollout. Only an import
  subject no version can read is acknowledged and reported.

  The sweeper's durable consumer on the advisory stream gives up on an
  advisory after a bounded number of deliveries, so one advisory the
  decider keeps faulting on, or whose stream no running sweeper can fold,
  cannot hold the consumer forever; the backstop still covers that attempt.

  The backstop: JetStream proves exhaustion only by publishing the advisory.
  An exhausted message never advances the consumer's acknowledgement floor,
  and the server registers exhaustion only when a worker pulls again, so
  neither the floor nor the pending count can tell an exhausted event from
  one a worker still holds. The evidence is therefore written by the worker
  itself. When a delivery is the last one the consumer allows, the worker
  first records the delivery count and the consumer sequence JetStream
  reported, and the creation time of the consumer it pulls from, in a
  per-tenant key-value bucket keyed
  `{file_import_id}.{attempt}`, then handles the
  delivery as usual. The record holds no clock reading of the worker: the
  delivery time is the NATS server's timestamp on the bucket entry. A
  failed write is logged and does not stop the delivery. Stopping would not
  help: a negative acknowledgement of the last delivery is never
  redelivered, and only leaves the attempt unstarted with no record, while
  going on lets the delivery start the attempt and hand it to the deadline
  pass, and the advisory still covers the case where it cannot.

  The periodic scan below considers each open attempt that was never started
  and whose opening event the worker consumer has delivered at least once:
  the consumer's `delivered.stream_seq`, read from the consumer's info, is at
  or past the opening event's stream sequence. That value is the highest
  stream sequence the consumer has delivered for the first time, and the
  consumer delivers every Files event, since it has no type filter. For such
  an attempt the scan reads the last-delivery record. A record left by a
  replaced consumer is deleted with an expected-revision delete, and so is a
  record that cannot be decoded. A record older than the consumer's creation
  time was written for an earlier incarnation of the consumer, which
  delivers the event again. A record naming another creation time than the
  current consumer's was written after the consumer was recreated, by a
  worker that started before: a recreated consumer restarts its sequences at
  1, so only that creation time tells its deliveries apart. Such a worker
  keeps naming the consumer it started with until it restarts, so its
  records are all deleted and the max-deliveries advisory alone closes those
  attempts. A record whose consumer sequence is past the last one the
  current consumer delivered names a delivery that consumer never made, and
  is deleted too. The scan reads the consumer again before deleting either
  record, since a worker of the current consumer may have written it after
  the first read.

  Provisioning can also update the consumer in place, which keeps its
  creation time and sequences. A record whose delivery count is below the
  consumer's current `max_deliver` was written under a lower limit, and is
  kept but not acted on. If its message is still in flight, the consumer
  delivers it again and the worker overwrites the record at the new last
  delivery. If the message was already exhausted, raising the limit never
  redelivers it, and its advisory closes the attempt. If that advisory was
  lost, nothing else will: once the attempt is older than the delivery
  budget, the scan reports it for an operator, apart from attempts with no
  record, with the recorded delivery count and the current limit. This assumes
  `max_deliver` is the only setting that changes how many deliveries an
  event gets: a record written under a higher limit than the current one is
  still trusted, which is safe, because that consumer has no delivery left
  either. Once a scan at clock
  reading T finds T past the recorded delivery time plus `ack_wait` and the
  margin, and `read_stream` still shows the attempt open and unstarted, it
  sends `AbandonFileImportAttempt` with `DELIVERIES_EXHAUSTED` and T as
  `observed_at`. Records never expire: the bucket has no age limit, since a
  record may be the only evidence left after the advisory was lost and the
  sweeper was down. The record is deleted once its attempt is closed: when
  the sweeper folds the closing event, whether or not it still holds a row
  for the attempt, and when a worker takes the last delivery of an attempt
  that already closed, since the sweeper may have folded the closing event
  before that record was written. Provisioning removes an age limit from an
  existing bucket, and a running worker or sweeper refuses to start on one. The delivery time is server time and T is the
  sweeper's, so the sweeper's clock must stay within the margin of the NATS
  server's: a sweeper running ahead by less than the margin still waits
  past the full `ack_wait` after the delivery began.

  The backstop is safe. The last delivery is the last the consumer will make
  of that event, and a delivery never outlives `ack_wait`, because the
  worker cuts its work short before then, so once `ack_wait` and the margin
  have passed since the last delivery began, no delivery can still start
  the attempt. It does not depend on a worker still running: the record is
  durable, and the scan reads only the record, the consumer's info and the
  stream. A slow or late `StartFileImportAttempt` against the abandoned
  attempt is refused, because the attempt is closed, and the worker then
  acknowledges without fetching (section 5). The two commands decide under
  `StreamUnchanged`, so only one of them can append: if the start lands
  first, the abandonment is refused, and the started attempt is left to its
  deadline. An event still waiting in the queue, behind the per-tenant
  concurrency cap or a backlog, has a stream sequence past
  `delivered.stream_seq`, has not been delivered yet, and is never
  abandoned, however long it waits; the scan only reports unstarted attempts
  older than the delivery budget as an alert, because waiting in the queue is
  not failure.

  An unstarted attempt older than the delivery budget with no record is
  also checked against `read_stream`. A sweeper that replays old events
  after another one projected them can recreate the row of an attempt that
  has since closed; the check finds it closed and drops the row, and adds
  the deadline of an attempt it finds started. An attempt it finds open and
  unstarted, with its opening event delivered, is reported for an operator:
  a worker died holding its last delivery before writing the record, or no
  worker pulled since. Age alone never closes it, since the event may still
  be eligible for delivery, and JetStream raises its advisory as soon as a
  worker pulls again.

The periodic scan reads the Files stream's attempt events in order to find
open attempts, started or not, and confirms each candidate with `read_stream`
before it acts. Under either cause the attempt fails as `ATTEMPT_ABANDONED`,
Board marks the attachment unavailable, and a user can retry.

Abandonment is safe against a worker that is merely slow. The decider accepts
one result per attempt, so a `RecordFileStored` arriving after the abandonment
is refused, and its object is left to the orphan sweeper; a later retry opens a
new attempt with new object names. The margin keeps abandonment rare for a
worker still inside its budget.

Readers never wait on absence alone: Board shows a pending attachment as
pending, and Files moves it to an outcome. The next delivery records one, and
when no delivery can, the abandonment sweep closes the attempt, through either
the deadline or the unstarted backstop, neither of which depends on a message
that can be lost. A user retry does not move a pending attachment: Board's
`RetryAttachment` accepts only an `UNAVAILABLE` one (section 9), so a user can
retry only after the attempt fails.

### 7. Bytes live in a sealed tenant object store, under a name unique to each delivery

Bytes are written to a NATS object store in the tenant account, in the
`OBJ_files` bucket series, and sealed under the tenant's series by [ADR#0083](./0083-sealed-content-envelope.md).
[ADR#0083](./0083-sealed-content-envelope.md) Decision 1 lists its sealed classes exhaustively, and Files objects are
none of them, so they are a new class, sealed for every tenant like claim-check
blobs; the note on [ADR#0083](./0083-sealed-content-envelope.md) adds it.

Each delivery writes a new object named
`imports/{file_import_id}/{attempt}/{delivery_nonce}`, where `delivery_nonce` is
a fresh UUIDv7. The claim check in `FileStored` records that exact name. An
object a `FileStored` points to is never written again: names are unique per
delivery, and a worker never writes to a name it did not generate. Two
concurrent deliveries of one attempt therefore write two objects; at most one
becomes the recorded claim check, and the orphan sweeper deletes the other.

This replaces [ADR#0083](./0083-sealed-content-envelope.md) section 6's keyed-digest naming for Files objects. A
streamed object cannot be named by a digest it does not have yet, and the name
derives from no content, so it is no confirmation oracle for the bytes. It does
reveal the `FileImportId`, which is a hash of the tenant and provider ref; that
confirms a guessed (tenant, provider file) pair to a reader of object names, a
weaker exposure than content confirmation and one the stream itself already
carries.

An orphan sweeper deletes objects only on proof from the stream, never on age
alone, because a slow worker's `RecordFileStored` can still arrive for an open
attempt. For each object `imports/{file_import_id}/{attempt}/{delivery_nonce}`
it reads the import's stream up to a known revision and deletes the object
only when that revision shows the named attempt closed and the object
unreferenced:

- the attempt failed (`FileFetchFailed`, abandonment included);
- the attempt was stored under a different claim check; or
- the attempt was superseded by a later attempt, which only a failure permits.

An object of an open attempt, or of an attempt with no recorded event at all,
is never swept, however old. A closed attempt never reopens and its accepted
claim check never changes, so a decision taken at a known revision stays true
at every later one. An object whose import id or attempt names nothing in the
stream (a worker that crashed before its first record, then a stream deletion)
is reported, not deleted. The sweeper covers failed, refused and superseded
attempts and crashed workers, and it ships with the first worker, not with
garbage collection of stored files.

An object store writes an object's chunks before the metadata that names
them, and deletes an object by marking its metadata deleted before purging
its chunks, so a write that fails midway or a deletion that stops after the
mark leaves chunks no live object names. The orphan sweeper also reconciles
chunks. It reads the newest metadata entry of every object directly from the
bucket's stream, deleted ones included, since the object store's own listing
skips deleted objects and so cannot show a deletion whose purge stopped. It
then lists the chunk subjects of the object bucket and purges each chunk set
that no live object names: at once when a deleted object names it, and
otherwise only once its newest chunk is a whole delivery budget older than
the moment the pass began reading metadata, so a write still in progress
keeps its chunks. Before purging chunk sets no object names, the pass reads
the metadata again and keeps any set a live object now names, so a write
that published its object after the first read keeps its chunks. A pass
that cannot read some metadata entry, on either read, does not know every
live object, so it purges only the chunk sets of deleted objects and leaves
the rest to the next pass. A failed purge is retried by the next pass.

Version 1 seals each object whole, with [ADR#0083](./0083-sealed-content-envelope.md)'s object layout, which is
specified there but not yet implemented in code (only the stream-event layout
is). Streaming downloads ([ADR#0110](./0110-bounded-download-relay-transport-profile.md)) later need a chunked object layout: each
chunk sealed on its own, with the chunk index and a final-chunk flag in the
AAD so chunks cannot be reordered, dropped or truncated undetected. Because a
large object outlives a data-key lease of at most sixty seconds ([ADR#0083](./0083-sealed-content-envelope.md),
section 7), the chunked layout must name the data key per chunk, so a writer
can renew its lease, and a generation can change, in the middle of an object.

Limits:

- Version 1 caps a file at 8 MiB, the finite relay profile's response ceiling.
  Under [ADR#0110](./0110-bounded-download-relay-transport-profile.md) the cap becomes 25 MiB by default, configurable per tenant up
  to a 100 MiB ceiling. `max_bytes` on the import fixes the cap in force when
  it was requested.
- A declared size over the cap fails as `TOO_LARGE` without a fetch. A missing
  or false declared size is still caught by the relay's response cap.
- At most 4 concurrent fetches per tenant, enforced by the worker consumer's
  maximum of acknowledgements pending, which counts every unacknowledged
  Files event and not only fetches (section 6); further attempts wait in the
  stream unstarted.
- A per-tenant storage quota is deferred (section 13).

`StorageLocator` is opaque, so an S3 backend remains possible later without a
contract change.

### 8. Integrity is checked by Files, by the relay where it streams, and against the provider where it can be

Files computes SHA-256 over the bytes it receives, and the stored `Digest` is
that value. Where the provider publishes a digest, as GitHub does for release
assets, it must match. Under [ADR#0110](./0110-bounded-download-relay-transport-profile.md) the relay also reports a SHA-256 in its
verdict, and that must match too. On any disagreement no `FileStored` is
recorded: the worker leaves its object to the orphan sweeper and retries the
fetch in place on the next delivery, as a transient failure (section 6). Only
when the consumer's last delivery still disagrees does it record
`RecordFileFetchFailure` with `INTEGRITY_MISMATCH`, which stays retryable by a
user. Every read verifies the claim check's digest on the opened bytes.

### 9. Board records provider attachments, and a process manager links them to Files

The Board translators record the provider reference for each attachment. This
is new work: Slack `file_share` messages and GitHub release assets become
Board attachments instead of being dropped.

Board's attachment value (`threads.v1.Attachment` today: `id`, `name`,
`content_type`, `size`) gains:

- a source: the existing direct upload, or a provider source carrying the
  `ProviderFileRef` and, once known, the `FileImportId`;
- an availability: `PENDING`, `AVAILABLE` or `UNAVAILABLE`, with the import
  attempt it last settled from, below which it accepts no outcome, and, while
  it is pending after a retry, the retry floor: that same attempt, which
  every outcome it then accepts must exceed.

Only Board's gateway ingress translator path may create a provider source. An
end-user command that posts a message or an issue accepts direct-upload
sources only and refuses a provider source, so no user can name a provider
file and have Board, the only service Files accepts imports from, import it
under a tenant connection on that user's behalf. The translator takes the ref from the
verified webhook payload, never from message content.

`issues.v1.Attachment` (`number`, `name`, `size`) does not gain these fields in
version 1. The translators record provider messages as thread messages, so
provider attachments arrive only on `threads.v1.Attachment`; issue attachments
remain direct uploads. If a translator later records into issues, the issue
attachment gains the same source and availability then.

An `AttachmentImports` process manager runs on Board's reactor infrastructure
and records its steps on `BOARD_REACTORS`, in its own per-board stream keyed
`{board}.attachment_imports` beside the existing `{board}.schedules` and
`{board}.watchers`, recording each step before the command it issues, as
those reactors do. Those reactors may resume a step more than once, and
concurrently, so every write below must be safe when a stale copy of a step
runs after a newer one. The process manager is level-triggered:
`GetFileImport` is its only source of truth for an import's outcome, and Files
events only tell it when to ask.

It keeps a tenant-wide index of attachments that still wait for an outcome,
because one import can back attachments in many messages and boards of the
tenant (its id depends only on the tenant and the ref) while the process
manager's steps live in per-board streams. The index is a key-value bucket in
the tenant account keyed `{file_import_id}.{board}.{message}.{attachment}`,
and each entry stores only a retry floor: the attempt the attachment last
settled from, or 0 for an attachment that has not settled yet. The key names
the attachment's `requester_ref`. A `GetFileImport` answer is decisive for an
entry when it is `STORED`, or when it is `FAILED` and its latest attempt is
greater than the entry's floor. `PENDING`, or `FAILED` at or below the floor,
means keep waiting.

Index writes are monotonic. A step that writes an entry with floor F creates
it if the key is absent, and otherwise replaces it only with a
compare-and-swap on the revision it read, and only when F is greater than the
stored floor; a conflict is read again and decided again. A step whose floor
is at or below the stored one writes nothing and goes straight to its query,
so a stale step can never lower a floor.

An entry is deleted in exactly three cases, each time with an
expected-revision delete of the revision the deleting step read. A revision
mismatch means another step wrote the entry in between; the step reads it
again and decides again, and a mismatch never deletes.

- Board holds the attachment `AVAILABLE`.
- Board deleted the attachment, or the message, thread or board that holds
  it. The process manager reacts to that deletion with a step of its own,
  lists the index keys the deletion covers by key filter
  (`*.{board}.{message}.{attachment}`, `*.{board}.{message}.*`, or
  `*.{board}.>`), and deletes each one.
- A settle came back ignored because the attachment, its message or its board
  no longer exists (below). This catches an entry that a stale step wrote
  again after the deletion step had already run.

An entry for an `UNAVAILABLE` attachment is otherwise kept on purpose, for as
long as the attachment exists, because it is what lets a later `STORED`
outcome from another attachment's retry of the same import link this one. It
costs one small key per unavailable provider attachment, bounded by the
attachments themselves.

Settling an entry from a decisive answer sends Board's `LinkAttachmentFile`
for `STORED` or `MarkAttachmentUnavailable` with the reason for `FAILED`, both
carrying the answer's latest attempt. Board's reply tells three cases apart:
applied, already held (the attachment is already settled that way from that
attempt), and ignored, a refusal in Board's module domain. An ignored reply
names its cause: stale, for a settle its guard below rejects, or gone, when
the attachment, its message or its board no longer exists. Then:

- a `STORED` settle that Board applied or already held deletes the entry;
- a `FAILED` settle that Board applied or already held raises the entry's
  floor to that attempt and keeps the entry, so a later `STORED` from another
  attachment's retry of the same import still links this attachment;
- a settle ignored as gone deletes the entry;
- a settle ignored as stale changes nothing in the index.

1. For each provider attachment Board records, the step writes the
   attachment's index entry with floor 0, then sends `ImportFile` to Files
   over the decider binding of [ADR#0057](./0057-decider-command-nats-binding.md): core request/reply on
   `files.{kind}.{id}.DeciderService.Decide`, where `files` is the Files host's
   prefix and `{kind}.{id}` is Board's `service` principal ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
   section 2). The command carries the attachment's `(board_id,
   attachment_id)` as its `requester_ref` and the `connection` Board resolves
   for the ref's provider account. The `command_id` is deterministic over the
   Board attachment and the ref, so a redelivered step never imports twice.
   The step then calls `GetFileImport` and settles the entry from a decisive
   answer. It is marked done only after that query and settle.
2. A user's `RetryAttachment` is accepted only for an attachment that settled
   `UNAVAILABLE`; from attempt N it returns the attachment to `PENDING` with
   floor N. Attempt N may be stale by then: another attachment's retry of the
   same import may have opened and failed a later attempt that this
   attachment has not settled from yet. A `RetryFileImport` with floor N would
   then append nothing, and the step's query would settle the attachment
   straight back to `UNAVAILABLE` from that later failure, spending the
   user's retry without a new attempt. So before it records its command, the
   step calls `GetFileImport` and chooses the floor it retries from:
   - `FAILED` with a latest attempt M above N: the floor becomes M;
   - `FAILED` at N: the floor stays N;
   - `STORED`: no retry is needed, and the step settles from that answer;
   - `PENDING`, an attempt above N already open: no retry is needed, and the
     entry is written with floor N to wait for that attempt's outcome.

   The step records the chosen floor with its command, so a resumed step sends
   the same one. It writes the attachment's index entry with that floor, and
   only then sends Files' `RetryFileImport` with the attachment's
   `requester_ref`, that floor and the `connection` Board resolves for the
   ref's provider account now, so a retry after `CONNECTION_UNAVAILABLE` can
   move to a replacement connection (section 5). Board's own guard keeps floor
   N, and every outcome the retry can produce is above the chosen floor, so
   above N. The step then calls `GetFileImport` again, settles from a
   decisive answer, and is marked done only after that query and settle.

   A second attachment B that retries after attachment A's retry already
   stored the file finds `STORED` in its first query, sends no
   `RetryFileImport`, and links. If A's retry failed again instead, at
   attempt M above B's floor N, B's first query finds that failure and B
   retries from floor M, so its retry opens attempt M+1 instead of settling
   straight back from M. If another retry opens M+1 between B's query and its
   command, B's `RetryFileImport` appends nothing and B settles from M+1,
   which is still a new attempt made after B asked.
3. A wake-up runs on every Files outcome event. The process manager consumes
   the Files stream on its own durable consumer and acts on `FileStored` and
   `FileFetchFailed` only. As for the worker (section 6), JetStream cannot
   filter on the event type, which lives in the `Trogon-Event-Type` header, so
   the process manager filters in process and acknowledges every other type
   at once. Its `max_ack_pending` counts those ignored events too, so it is
   sized for the Files stream's whole event rate, not for outcomes alone. For
   an outcome event of import X it
   lists the index entries under X's prefix and, for each entry, calls
   `GetFileImport(X)` with that entry's own `requester_ref`, then settles the
   entry from a decisive answer. It never settles from the event payload. An
   entry whose `requester_ref` Files has not admitted yet, because its step
   wrote the entry but has not sent its command, is skipped and stays
   pending; that step's own query covers it. The message is acknowledged only
   after every decisive entry under the prefix is settled and its index
   write has succeeded or was refused on revision. Any other failure, of a
   query, a settle or an index write, negatively acknowledges it for
   redelivery.
4. A periodic reconcile walks the whole index and runs the same per-entry
   query and settle for every entry, outside any event.

No outcome is missed. Steps 1 and 2 write the entry, then send their command,
then query, and `GetFileImport` reads the import's stream at its current
position (section 5). An outcome appended before that query reads the stream
is in the answer. An outcome appended after it was appended after the entry
was written, and its event reaches the durable wake-up consumer, which lists
the entry and is redelivered until every decisive entry is settled. An entry
whose wake-up missed it because the index listing lagged a write is settled by
the next reconcile, which needs no event at all: an entry waits only while the
import has no decisive outcome for it, and each pass asks again.

The reconcile cannot settle a step that crashed between writing its entry and
sending its command, because no query answer for that entry is decisive. In
step 1, Files never admitted the `requester_ref`, so `GetFileImport` refuses
it (section 5). In step 2, the import stays `FAILED` at the entry's floor,
which decides nothing. Only resuming the reactor step recovers it. The step
was recorded on the attachment's lane before its command, so it runs again in
one of two ways, as the existing Board reactors do
(`rsworkspace/crates/board/board-runtime/src/reactors.rs`). Its trigger, the
Board event that recorded the attachment or accepted `RetryAttachment`, is
acknowledged only after the step is marked done, so a redelivery of that
trigger runs the step, which finds the recorded command pending and resumes
it under its recorded attempt. A runner whose trigger is not redelivered
takes the step over once the recorded attempt's lease lapses, by naming that
attempt in `replaces` (`IssueCommand` in
`rsworkspace/crates/board/board-domain/src/reactor/command.rs`). The
reconcile starts such a takeover: for an entry whose query is refused as
unadmitted, or answers `FAILED` at the entry's floor, while the attachment's
lane still holds a pending step, it runs that step, which resumes the
recorded command and, once the lease has lapsed, takes it over. An
`UNAVAILABLE` attachment whose lane holds nothing pending is the normal
`FAILED` at the floor case and is left alone. Every step command is
idempotent, so a resumed or taken-over step lands its command once.

No stale outcome settles an attachment. Board guards that on its own: an
attachment records the attempt it last settled from, and in every state Board
ignores a `LinkAttachmentFile` or `MarkAttachmentUnavailable` for an attempt
below that one; while pending after a retry it also ignores one at or below
its floor. A stored outcome is terminal and wins over a failure: a
`MarkAttachmentUnavailable` for an `AVAILABLE` attachment is ignored, while a
`LinkAttachmentFile` settles a `PENDING` or `UNAVAILABLE` one. No guard can
hide a stored outcome: a floor or a recorded attempt is an attempt that
failed, a retry opens only after a failure, and `FileStored` ends the import's
attempts, so no attempt at or below either can be stored. The index cannot
undo the guard either: a stale step cannot lower a floor, and an entry
disappears only once its attachment is `AVAILABLE` or no longer exists.

The index is a cache of the reactor streams. It can be rebuilt from them, and
every rebuilt entry is resolved with one `GetFileImport` call, exactly as the
reconcile resolves it.

Each domain writes only its own streams. Board never appends to the Files stream
and Files never appends to a Board stream ([ADR#0024](./0024-agent-platform-stream-topology.md)): a fact is recorded once,
in the stream whose invariants need its order, and the other side reacts to it.

### 10. Board authorizes the reader, Files issues a tenant-bound single-use ticket, and bytes come from a separate origin

1. Board authorizes the end user against the attachment with the rules
   `readable_attachment` applies today: the uploader, a board-wide reader, or a
   reader of a referencing thread. Today the uploader lives in the stored
   object's description, so the check reads Board's blob bucket first. The
   uploader moves into Board's attachment record, and the authorization rules
   become a check of their own over Board state, so a provider attachment,
   which has no blob in Board's bucket and no uploader, is authorized without
   touching that bucket. The blob lookup stays for direct uploads only.
2. Board calls `FileDownloads.IssueFileDownload` with the `FileImportId`, the
   attachment's `requester_ref` and an opaque viewer reference for audit.
   Files checks only that the caller is Board's service principal and that the
   reference is in the import's requester set; whether this person may read
   the attachment was Board's decision in step 1. It returns a ticket valid
   for at most five minutes. The ticket binds the tenant account, the
   requesting service principal, the viewer reference, the import, the
   exact claim check, the download audience, the expiry and a single-use nonce.
   It is a compact JWS (RFC 7515) with `alg` `EdDSA` over an Ed25519 key, the
   algorithm the relay already uses for request proofs, carrying those
   bindings as claims and the key id in its header. Files signs it with a
   per-tenant ticket key, so a ticket signed for one tenant never verifies as
   another's; the download service holds only the public keys. Board passes the
   ticket to the client.
3. A download service on a separate origin, never Board's web origin, verifies
   the ticket against the tenant's key, consumes its nonce atomically (a
   create-if-absent in a per-tenant key-value bucket whose entries expire with
   the ticket, the same consumption the relay applies to proof nonces under
   [ADR#0096](./0096-connection-use-by-agents.md), Decision 10), opens the sealed object, verifies its digest and
   streams it with `X-Content-Type-Options: nosniff`, a
   `Content-Security-Policy` of `sandbox` with no sources, and
   `Content-Disposition: attachment`. The provider's file name is attacker
   controlled, so the header carries it per RFC 6266: a `filename*` parameter
   with the name in UTF-8, percent-encoded as RFC 8187 (the successor of RFC
   5987) specifies, after removing path separators and control characters,
   plus an ASCII `filename` fallback with every other byte replaced. The name
   is never written raw into a quoted string. Only an allowlist of raster image types
   (PNG, JPEG, GIF, WebP) may be served `inline`, and only when the sniffed type
   agrees. SVG and HTML are never inline. A client that needs the bytes again
   asks Board for a new ticket.

Opening a sealed object needs a data-key lease for the object's series. The
secrets service issues leases, and its grants are per workload, tenant, store,
and seal or open ([ADR#0083](./0083-sealed-content-envelope.md), Decision 4). The download service serves every
tenant, so it needs an open grant on each tenant's `OBJ_files` series, and
that cross-tenant reach is the download service's privilege alone. Tenant
provisioning installs the grant in the secrets service when it creates the
tenant's Files bucket, for the download service's workload identity and the
Files store only, and the download service asks for a lease only for the
tenant of a ticket it has verified. The Files worker holds seal grants only.

Files never decides which person may see a file. It decides only which service
principal may ask for a ticket, and for which attachment reference.

### 11. Files supersedes the downloader placement of [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) for connected providers

For connected providers this ADR supersedes [ADR#0044](./0044-inbound-media-fetch-out-of-band.md)'s downloader placement:
the fetch moves to Files and the credential stays in custody, behind the relay.
It keeps three things from [ADR#0044](./0044-inbound-media-fetch-out-of-band.md):

- the rule that a terminal failure is recorded before the acknowledgement;
- the readiness model: a reader treats "not yet known" as pending, never as
  failure. Files bounds how long an attempt stays pending through the
  abandonment sweep (section 6), and a user action applies only once the
  attempt has failed;
- the Slack quirks: Slack's sign-in page answers a token without `files:read`
  with HTML, which is `ACCESS_DENIED`, and credentials are dropped at a
  cross-host redirect.

It drops [ADR#0044](./0044-inbound-media-fetch-out-of-band.md)'s consequence that the downloader holds the provider token.
[ADR#0044](./0044-inbound-media-fetch-out-of-band.md) still governs bot channels such as Telegram, whose token is not a
connection.

### 12. Delivery plan

Each step is one pull request and leaves the repository working. Version 1
fetches over the existing finite relay profile, with its 8 MiB ceiling, and
seals whole objects.

1. These ADRs and the notes on the ADRs they amend; no code.
2. Contracts: `trogonai.files.imports.v1alpha1`, the Files types and
   `FileDownloads` service, Board attachment source and availability, and, from
   [ADR#0109](./0109-workload-held-connection-grants.md):
   - the grant holder oneof, the workload `PolicySubject` and the Files
     `WorkloadRole`;
   - the connection permit's set of workload purposes, with `FILE_IMPORT`;
   - the connector release's FILE_IMPORT rules per binding;
   - the `ProxyRequestContext` additions: the `file_import_id` and the
     provider account of the file being fetched. The grant the relay loads is
     the `grant_ref` the context's `ProxyBindingRef` already carries, so the
     context gains no separate grant field.
3. Sealing: [ADR#0083](./0083-sealed-content-envelope.md)'s whole-object layout, implemented.
4. Files domain: the `FileImport` decider, the `CommandAuthorizer` rules by
   principal and command type, the `storage_ref` prefix check, the
   `GetFileImport` query and tests. The query endpoint is new work on the
   decider host, whose `DeciderService` serves only `Decide` today.
5. Connector control: FILE_IMPORT workload grant issuance and renewal, the
   provider-account check and the release FILE_IMPORT rules ([ADR#0109](./0109-workload-held-connection-grants.md)).
6. Relay: per-request grant lookup and workload-holder audit ([ADR#0109](./0109-workload-held-connection-grants.md)), on the
   finite profile.
7. Files worker for Slack files: state read, attempt start, the grant's
   provider-account check, grant use, relay fetch, sealed write, per-delivery object names, the decider-answer settling
   rule, the in-process event type filter, the concurrency cap, read-only
   stream access for the worker and sweeper principals, the orphan sweeper,
   and the abandonment sweeper with the advisory stream it reads and the
   unstarted-attempt backstop with the worker's last-delivery bucket, which
   the worker principal may write and the sweeper may read and delete from,
   and the sweeper's purge of orphaned chunks in the object bucket.
8. Board: translators record provider refs, attachment source and availability,
   the uploader moved into the attachment record, the `AttachmentImports`
   process manager with its index, index garbage collection, wake-up
   consumer and reconcile, `LinkAttachmentFile` and
   `MarkAttachmentUnavailable` with their applied, already-held and ignored
   (stale or gone) replies, and `RetryAttachment` with its floor query.
9. Reads: `IssueFileDownload`, tenant ticket keys, the download origin with
   nonce consumption, Board read path and UI states.
10. GitHub release assets, with the anonymous connection for their storage
    redirects ([ADR#0109](./0109-workload-held-connection-grants.md), section 4).
11. [ADR#0110](./0110-bounded-download-relay-transport-profile.md): the bounded download profile in the relay, the chunked sealed
    object layout, and the larger caps.
12. `FileExpunged` and garbage collection of stored files, then `FileUpload`.

### 13. Future work

- **Content deduplication.** A per-tenant content index keyed by a keyed digest
  could let imports of identical bytes share one object. It would need a keyed
  derivation that is no confirmation oracle, a verify-before-reuse rule, and
  reference counting before any object can be deleted. Version 1 stores every
  import's bytes separately, so each object has exactly one owner.
- **GitHub user attachments, in public and private repositories.** These have
  no stable API: a user attachment is a URL inside an issue, pull request or
  comment body, and in a private repository a fresh signed URL comes only from
  the container's rendered `body_html`. Supporting them needs the translator to
  extract a structured ref (the installation, repository, attachment id and
  container) from the body, so the import id stays stable, plus a fetch path
  for private repositories. Until then the translator records no provider
  source for them.
- **Per-tenant storage quota.** Charged on `FileStored` and checked before a
  fetch starts.

## Risks

- **Workload grants weaken the session binding.** Grants were designed around a
  Session attempt. A FILE_IMPORT grant has no attempt end and covers a whole
  connection's file and metadata paths, not one file. [ADR#0109](./0109-workload-held-connection-grants.md) contains it with
  fixed ceilings, the provider account recorded in each grant and checked by
  the worker and the relay on every use, the Board-only command authorization,
  a short renewable lifetime and the per-replica confirmation key. The residual risk is a
  compromised Files worker that can read, within those ceilings, any file its
  tenant's permitted connections can reach while its attestation holds.
- **Relay topology and grant issuance load.** Grant issuance scales with the
  number of connections Files uses and their renewals, not with attachment
  volume, and the relay must look up grants per request instead of holding one.
  A burst of attachments is bounded by the per-tenant concurrency cap of 4.
- **Grant lifetime versus large files.** A grant lives at most five minutes and
  is renewed between fetches, never extended during one. The request proof is
  checked once, at relay admission, so its 60 second validity bounds only how
  long a request may wait before it is admitted, never the transfer. In
  version 1 the finite profile's whole operation fits inside 30 seconds and 8
  MiB, so the 60 second proof window covers it with room to spare. Under
  [ADR#0110](./0110-bounded-download-relay-transport-profile.md) the transfer runs until the earlier of 120 seconds from admission
  and grant expiry, so a fetch renews its grant first when less than 120
  seconds remain; a 100 MiB file then needs about 0.9 MB/s, and a slower
  provider fails as `PROVIDER_UNAVAILABLE`. Raising the ceiling needs resumable
  fetches, which this design does not have.
- **GitHub user attachments.** No stable API exists for them, so they are
  deferred to future work (section 13) and appear in Board without bytes.
- **Deletion and garbage collection.** Without dedup each object has one owner,
  so `FileExpunged` can delete it directly. Adding dedup later reintroduces
  reference counting, and must land before dedup does.
- **Serving untrusted content.** Provider files are attacker-controlled. The
  separate origin, `nosniff`, the sandbox CSP and attachment disposition are the
  defense; there is no malware scanning.
- **Whether channel-downloader-slack moves onto Files later.** The bot channel
  downloader still fetches Slack files with a bot token under [ADR#0044](./0044-inbound-media-fetch-out-of-band.md). Moving
  it onto Files would remove a token holder but couple channels to the
  connection model. This ADR leaves it where it is and revisits it once Files
  has run.

## Consequences

- Provider credentials stay in custody and the relay. Neither Board nor Files
  holds a token.
- Board stops needing to fetch, size or store provider files. Its existing
  direct upload store remains until `FileUpload` replaces it.
- A provider attachment is visible in Board before its bytes exist, with an
  explicit availability, and a failure is legible and retryable by a user.
- Files is reusable by another domain later, by adding that domain's service
  principal to the `CommandAuthorizer` rules; version 1 accepts Board only.
- Files adds a stream, an object store series, a worker, orphan and
  abandonment sweepers, a decider host, a ticket key per tenant and a download
  origin.

## References

- [ADR#0014: Command and Query Naming](./0014-command-and-query-naming.md)
- [ADR#0024: Agent Platform Stream Topology](./0024-agent-platform-stream-topology.md)
- [ADR#0027: Declared Subject Scope for Decider Stream Resolution](./0027-decider-multi-tenancy-primitive.md)
- [ADR#0034: Rust Crate Domain Grouping](./0034-rust-crate-domain-grouping.md)
- [ADR#0040: Contract Field Vocabulary](./0040-contract-field-vocabulary.md)
- [ADR#0044: Inbound Media Is Fetched Out of Band by a Dedicated Consumer](./0044-inbound-media-fetch-out-of-band.md)
- [ADR#0045: Aggregate-Oriented Module Layout for Event-Sourced Services](./0045-event-sourced-service-module-layout.md)
- [ADR#0057: Decider Command NATS Binding](./0057-decider-command-nats-binding.md)
- [ADR#0068: A Reference Field Says It Is a Reference](./0068-reference-fields-say-they-are-references.md)
- [ADR#0082: Bus Principal from Subject](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
- [ADR#0083: Sealed Content Envelope](./0083-sealed-content-envelope.md)
- [ADR#0092: Third-Party Connection Model](./0092-third-party-connection-model.md)
- [ADR#0096: Connection Use by Agents](./0096-connection-use-by-agents.md)
- [ADR#0107: Board Consumes Gateway Ingress](./0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md)
- [ADR#0109: Workload-Held Connection Grants](./0109-workload-held-connection-grants.md)
- [ADR#0110: Bounded Download Relay Transport Profile](./0110-bounded-download-relay-transport-profile.md)
