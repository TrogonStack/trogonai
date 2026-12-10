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

Version 1 covers Slack files, GitHub release assets and GitHub user
attachments in public repositories. GitHub user attachments in private
repositories are future work (section 13).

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
| GitHub user attachment | `installation_id`, `repository_id`, `asset_uuid`, and the container: `issue_number` or `comment_id` | `owner`, `repo`, `repository_visibility` |

Each variant may carry an optional `provider_revision` identity field for a
provider that replaces content under a stable id. A different revision is a
different import.

The ref includes the receiving installation: the Slack team, or the GitHub App
installation. A provider handle is only meaningful to the credential that
received it, for the reason [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) gives for keying readiness by account, so
the same file seen through two installations is two imports. A GitHub user
attachment carries its container so that private-repository support can later
find the attachment's fresh URL in that container without changing ids.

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
| `FileImportRequested` | `provider_ref`, location hint, `declared { file_name, media_type, declared_size }`, `connection_ref`, `requested_by`, `max_bytes` | The import exists and attempt 1 is open |
| `FileImportShared` | `requested_by`, current `status` (`PENDING`, `STORED` or `FAILED` with its reason), `claim_check` when stored | Another principal asked for the same file |
| `FileImportConnectionChanged` | `requested_by`, `connection_ref` | A later request replaced the connection after a `CONNECTION_UNAVAILABLE` failure |
| `FileImportAttemptStarted` | `attempt`, `attempt_deadline` | A worker holds a fetch slot for the open attempt, and its deadline starts |
| `FileStored` | `attempt`, `claim_check`, `size`, sniffed `media_type`, `stored_at` | Terminal success for the open attempt |
| `FileFetchFailed` | `attempt`, `reason`, `retryable`, `detail` | Terminal failure for the open attempt |
| `FileImportRetried` | `requested_by`, `attempt` | A new attempt opens after a failure |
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

`requested_by` is the `CommandPrincipal` the decider host derived from the
subject ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md), section 2), never a payload field the caller chose.

The Files stream is a sensitive stream in [ADR#0083](./0083-sealed-content-envelope.md)'s sense: `declared.file_name`
and the location hint describe customer content, so the stream is sealed for
customer managed key tenants like the session streams.

`FileFetchFailed.reason` is one of:

| Reason | Typical cause | Retryable by default |
| --- | --- | --- |
| `NOT_FOUND` | Provider 404, deleted file | No |
| `ACCESS_DENIED` | 401 or 403, Slack HTML sign-in page | No |
| `TOO_LARGE` | Declared or received size over `max_bytes` | No |
| `UNSUPPORTED_SOURCE` | A ref variant, visibility or host this deployment cannot fetch | No |
| `INTEGRITY_MISMATCH` | Relay digest, local digest, or provider digest disagree | Yes |
| `CONNECTION_UNAVAILABLE` | No permitted connection, reconnect required, grant refused | Yes |
| `CREDENTIAL_ECHO` | The relay found the credential in the response | No |
| `ATTEMPT_ABANDONED` | A started attempt passed its deadline, or an unstarted one ran out of deliveries, with no recorded result (section 6) | Yes |
| `PROVIDER_UNAVAILABLE` | 5xx, timeouts, or retry budget exhausted | Yes |

`retryable` says whether a user retry can plausibly succeed. It does not cause
an automatic retry; transient retries happen before a failure is recorded
(section 6).

### 5. Commands are authorized by principal and answer the same way when they arrive again

All commands run through `CommandExecution` with the stream-version
precondition of [ADR#0057](./0057-decider-command-nats-binding.md), section 6, and a caller-supplied `command_id`.
The command id only makes event ids deterministic
(`CommandExecution::with_command_id`), so a redelivered command that decides
the same events again is dropped as a duplicate append. It is not a reply
cache: a retried command is decided again against current state, which by then
may include its own effect. Every command below is therefore written so that,
arriving after its own effect, it still answers success.

Each command is accepted only from its owning principal, the `CommandPrincipal`
the decider host derives from the subject ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md), section 2). Any other
principal is refused before state is read:

| Command | Accepted only from |
| --- | --- |
| `ImportFile` | A service on the Files host's allowlist of requesting services, which holds Board's service principal and nothing else for now |
| `StartFileImportAttempt`, `RecordFileStored`, `RecordFileFetchFailure` | The Files worker's service principal |
| `AbandonFileImportAttempt` | The Files sweeper's service principal |
| `RetryFileImport` | A principal in the import's requester set |

- `ImportFile` on a new id emits `FileImportRequested`. On an existing id from
  a new principal it emits `FileImportShared`, carrying the import's current
  status and, when stored, its claim check, so every requester is on record,
  can later read the file (section 10), and learns an outcome that may have
  happened before it asked. On an existing id from a principal already in the
  requester set it emits nothing. In every case the reply carries the import's
  id, current status and, when stored, its claim check, so a known requester
  asking again (Board attaching the same file to a second message) also learns
  an outcome it will never see as a new event.

  The decider cannot see a connection's live standing, so it replaces a
  connection only from recorded state: when the import's latest attempt failed
  with `CONNECTION_UNAVAILABLE` and the command names a different connection,
  `ImportFile` also emits `FileImportConnectionChanged`, so a later retry can
  succeed. While an attempt is open, after `FileStored`, or after a failure
  with any other reason, the recorded connection stays. The replacement cannot
  redirect a fetch to another provider account, because connector control
  refuses a grant whose connection's provider account differs from the
  `ProviderFileRef`'s ([ADR#0109](./0109-workload-held-connection-grants.md), section 3).
- `StartFileImportAttempt` names the open attempt and emits
  `FileImportAttemptStarted` with the attempt's deadline (section 6). For an
  attempt already started it answers success with no events and keeps the
  recorded deadline. For a closed attempt it is refused.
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
  `attempt_deadline` has passed by the command's recorded time, and
  `DELIVERIES_EXHAUSTED`, accepted only for an attempt that was never started.
  For an attempt already abandoned it answers success with no events; for any
  other closed attempt, or a started one inside its deadline, it is refused.
- `RetryFileImport` opens the next attempt with `FileImportRetried` only after
  `FileFetchFailed`. While an attempt is open, or after `FileStored`, it is a
  no-op.

### 6. Transient retries stay in the worker; the decider's answer, not the transport, settles a delivery

A Files worker consumes `FileImportRequested` and `FileImportRetried` from the
Files stream on its own durable consumer, at most 4 in flight per tenant
(section 7). For each delivery it:

1. Reads the import's current state and stops, acknowledging the message, if
   the attempt the message opened is no longer open. A closed attempt never
   spends a fetch under a grant.
2. Sends `StartFileImportAttempt`, which starts the attempt's deadline on its
   first delivery and leaves it unchanged on later ones.
3. Fetches under the connection's FILE_IMPORT grants ([ADR#0109](./0109-workload-held-connection-grants.md)) and writes the
   bytes to an object named for this delivery (section 7).
4. Records the outcome with `RecordFileStored` or `RecordFileFetchFailure`.

A transient provider failure (a 429 or 5xx, a relay capacity refusal, a dropped
connection) is negatively acknowledged with backoff, honoring a provider
`Retry-After` within the consumer's bounds. Those retries never reach the
stream. An integrity mismatch (section 8) is also retried in place by the next
delivery, up to the consumer's limit, before it is recorded.

A terminal failure, or the last delivery the consumer allows, is recorded with
`RecordFileFetchFailure` before the message is acknowledged, as [ADR#0044](./0044-inbound-media-fetch-out-of-band.md)
requires of its downloader. Settling then depends on the decider's answer:

- **Transport error** (the decider cannot be reached or does not answer): the
  message is negatively acknowledged and redelivered. This is the only case
  that redelivers.
- **Accepted**, including already applied: the message is acknowledged.
- **Refused:** the decider has a settled answer that a redelivery cannot
  change, and the message is acknowledged. The worker never deletes the object
  it wrote after a refusal. A refusal is decided against a state the worker did
  not see, and deleting on it would race the sweeper's reading of the same
  stream; the orphan sweeper removes the object once the stream proves no
  `FileStored` can name it (section 7).

If even the last delivery cannot write its record, the consumer may never
deliver the message again (as [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) notes for an exhausted consumer), and
the attempt would stay open, with `RetryFileImport` a no-op. A Files sweeper
closes such an attempt with `AbandonFileImportAttempt`:

- **A started attempt past its deadline** (`DEADLINE_PASSED`). The deadline is
  set by `FileImportAttemptStarted`, so it counts from the first delivery that
  held a fetch slot, never from when the attempt opened: an attempt queued
  behind the per-tenant concurrency cap has no deadline yet and is never
  abandoned for waiting. The deadline is the consumer's whole delivery budget
  from that point (deliveries times the longest backoff, plus the longest
  fetch) with a margin. The sweeper finds such attempts by a periodic scan of
  started, open attempts.
- **An attempt that was never started** (`DELIVERIES_EXHAUSTED`), when the
  stream's max-deliveries advisory names the event that opened it: the worker
  could not reach the decider on any delivery. The advisory is core NATS and
  can be missed, so the periodic scan also reports unstarted open attempts
  older than an operational threshold as an alert; it does not fail them,
  because waiting in the queue is not failure.

The attempt then fails as `ATTEMPT_ABANDONED`, Board marks the attachment
unavailable, and a user can retry.

Abandonment is safe against a worker that is merely slow. The decider accepts
one result per attempt, so a `RecordFileStored` arriving after the abandonment
is refused, and its object is left to the orphan sweeper; a later retry opens a
new attempt with new object names. The margin keeps abandonment rare for a
worker still inside its budget.

Readers never wait on absence alone: Board shows a pending attachment as
pending, and a user retry, the next delivery or the abandonment sweep moves it
forward.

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
  maximum of acknowledgements pending; further attempts wait in the stream
  unstarted (section 6).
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
is new work: Slack `file_share` messages and GitHub release and body
attachments become Board attachments instead of being dropped.

Board's attachment value (`threads.v1.Attachment` today: `id`, `name`,
`content_type`, `size`) gains:

- a source: the existing direct upload, or a provider source carrying the
  `ProviderFileRef` and, once known, the `FileImportId`;
- an availability: `PENDING`, `AVAILABLE` or `UNAVAILABLE`.

Only Board's gateway ingress translator path may create a provider source. An
end-user command that posts a message or an issue accepts direct-upload
sources only and refuses a provider source, so no user can name a provider
file and have Board, which is on Files' allowlist, import it under a tenant
connection on that user's behalf. The translator takes the ref from the
verified webhook payload, never from message content.

`issues.v1.Attachment` (`number`, `name`, `size`) does not gain these fields in
version 1. The translators record provider messages as thread messages, so
provider attachments arrive only on `threads.v1.Attachment`; issue attachments
remain direct uploads. If a translator later records into issues, the issue
attachment gains the same source and availability then.

An `AttachmentImports` process manager runs on Board's reactor infrastructure
and records its steps on `BOARD_REACTORS`, in its own per-board stream keyed
`{board}.attachment_imports` beside the existing `{board}.schedules` and
`{board}.watchers`, recording the step before the command it issues and
settling it after, as those reactors do:

1. For each provider attachment Board records, it sends `ImportFile` to Files
   over the decider binding of [ADR#0057](./0057-decider-command-nats-binding.md): core request/reply on
   `files.{kind}.{id}.DeciderService.Decide`, where `files` is the Files host's
   prefix and `{kind}.{id}` is Board's `service` principal ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
   section 2). The `command_id` is deterministic over the Board attachment and
   the ref, so a redelivered step never imports twice. The reply's status
   settles the attachment at once when the import already stored or failed.
2. It consumes Files events durably, on its own consumer of the Files stream.
3. It resolves an attachment from whichever of these it sees first: the
   `ImportFile` reply, a `FileImportShared` naming Board, `FileStored` or
   `FileFetchFailed`. A stored outcome sends Board's `LinkAttachmentFile` for
   every attachment the index lists for that import, which makes each
   `AVAILABLE`; a failed outcome sends `MarkAttachmentUnavailable` with the
   reason to each. Both are idempotent, so seeing the same outcome twice is
   harmless.
4. A user's `RetryAttachment` on an unavailable attachment becomes Files'
   `RetryFileImport`, and the attachment returns to `PENDING`.

One import can back attachments in many messages and boards of the tenant,
because its id depends only on the tenant and the ref, while the process
manager's steps live in per-board streams. It therefore keeps a tenant-wide
index from `FileImportId` to every referencing `(board, message, attachment)`:
a key-value bucket in the tenant account keyed
`{file_import_id}.{board}.{message}.{attachment}`. Step 1 writes the entry
after recording its intent and before sending `ImportFile`, and the write is
idempotent, so the entry exists before any outcome can be observed for that
reference. Step 3 applies an outcome to every entry under the import's id
prefix, so each referencing attachment settles, not only the first, and deletes
an entry once its attachment has settled. A reference added after the outcome
also learns it from the `ImportFile` reply. The index is a cache of the
reactor streams and can be rebuilt from them.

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
2. Board calls `FileDownloads.IssueFileDownload` with the `FileImportId` and an
   opaque viewer reference for audit. Files checks that the calling principal,
   derived from the subject, is in the import's requester set, and returns a
   ticket valid for at most five minutes. The ticket binds the tenant account,
   the requesting service principal, the viewer reference, the import, the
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

Files never decides which person may see a file. It decides only which service
principal may ask for a ticket.

### 11. Files supersedes the downloader placement of [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) for connected providers

For connected providers this ADR supersedes [ADR#0044](./0044-inbound-media-fetch-out-of-band.md)'s downloader placement:
the fetch moves to Files and the credential stays in custody, behind the relay.
It keeps three things from [ADR#0044](./0044-inbound-media-fetch-out-of-band.md):

- the rule that a terminal failure is recorded before the acknowledgement;
- the readiness model: a reader treats "not yet known" as pending, bounded by
  its own deadline or a user action, never as failure;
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
   `FileDownloads` service, Board attachment source and availability, and the
   grant holder oneof, workload `PolicySubject` and Files `WorkloadRole` of
   [ADR#0109](./0109-workload-held-connection-grants.md).
3. Sealing: [ADR#0083](./0083-sealed-content-envelope.md)'s whole-object layout, implemented.
4. Files domain: the `FileImport` decider, per-command principal
   authorization, the `storage_ref` prefix check, its decider host binding and
   tests.
5. Connector control: FILE_IMPORT workload grant issuance and renewal, the
   provider-account check and the release FILE_IMPORT rules ([ADR#0109](./0109-workload-held-connection-grants.md)).
6. Relay: per-request grant lookup and workload-holder audit ([ADR#0109](./0109-workload-held-connection-grants.md)), on the
   finite profile.
7. Files worker for Slack files: state read, attempt start, grant use, relay
   fetch, sealed write, per-delivery object names, the decider-answer settling
   rule, the concurrency cap, the orphan sweeper and the abandonment sweeper.
8. Board: translators record provider refs, attachment source and availability,
   the uploader moved into the attachment record, the `AttachmentImports`
   process manager, `LinkAttachmentFile`, `MarkAttachmentUnavailable` and
   `RetryAttachment`.
9. Reads: `IssueFileDownload`, tenant ticket keys, the download origin with
   nonce consumption, Board read path and UI states.
10. GitHub release assets and public-repository user attachments.
11. [ADR#0110](./0110-bounded-download-relay-transport-profile.md): the bounded download profile in the relay, the chunked sealed
    object layout, and the larger caps.
12. `FileExpunged` and garbage collection of stored files, then `FileUpload`.

### 13. Future work

- **Content deduplication.** A per-tenant content index keyed by a keyed digest
  could let imports of identical bytes share one object. It would need a keyed
  derivation that is no confirmation oracle, a verify-before-reuse rule, and
  reference counting before any object can be deleted. Version 1 stores every
  import's bytes separately, so each object has exactly one owner.
- **GitHub private user attachments.** These have no stable API; a fresh signed
  URL comes only from the container's rendered `body_html`. Until a supported
  path exists, a user attachment in a private repository fails as
  `UNSUPPORTED_SOURCE`.
- **Per-tenant storage quota.** Charged on `FileStored` and checked before a
  fetch starts.

## Risks

- **Workload grants weaken the session binding.** Grants were designed around a
  Session attempt. A FILE_IMPORT grant has no attempt end and covers a whole
  connection's file and metadata paths, not one file. [ADR#0109](./0109-workload-held-connection-grants.md) contains it with
  fixed ceilings, the provider-account check, the requester allowlist, a short
  renewable lifetime and the confirmation key. The residual risk is a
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
- **Fragile private GitHub attachment fetching.** Deferred to future work
  (section 13) for this reason.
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
- Files is reusable by any caller on its allowlist that has a provider
  reference, not only Board.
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
