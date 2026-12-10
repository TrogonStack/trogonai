---
number: "0108"
slug: files-domain-owns-provider-file-import-and-storage
status: draft
date: 2026-12-10
---

# ADR#0108: A Files Domain Imports and Stores Provider Files Through the Connector Relay, and Board Keeps Only a Provider Reference and Its Availability

## Context

Board ingests Slack and GitHub through `trogon-gateway`
([ADR#0107](./0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md)).
Provider messages carry attachments: a Slack message lists files, a GitHub
release lists assets, and an issue or comment body links uploaded user
attachments. None of these arrive as bytes. Each is a provider handle that only
a holder of the provider credential can redeem.

Three constraints shape where redemption happens:

1. **Board must not hold provider credentials.** Connections, custody and the
   authorized relay ([ADR#0092](./0092-third-party-connection-model.md) to
   [ADR#0096](./0096-connection-use-by-agents.md)) exist so that no business
   service holds a provider token. A Board that fetched provider files would need
   one.
2. **Board should not hold provider file bytes.** Board today stores direct
   uploads in its own object store bucket, `board-attachment-blobs`, keyed
   `{board}/{attachment_id}`, with a 4 MiB limit for inline attachments
   (`attachments/constants.rs`) and 100 MiB for direct uploads
   (`attachments/direct/constants.rs`), and reads
   them back through `readable_attachment`, which checks the caller and then
   checks the stored object against the attachment record. That store was sized
   for user uploads into a message, not for provider files that can be tens of
   megabytes, need integrity checks against the provider, sealing, quota and
   garbage collection.
3. **The gateway stays a verbatim transport.**
   [ADR#0044](./0044-inbound-media-fetch-out-of-band.md) already rejected
   fetching in the gateway, and ADR#0107 keeps the gateway ignorant of boards.

ADR#0044 placed redemption in a per-platform downloader that holds the platform
token. That fits a bot channel whose token the downloader already shares with
the bridge. It does not fit a connected provider: the token lives in custody,
and only the relay may inject it. A component that fetches provider files must
therefore use the relay, under a grant, and never see the credential.

The project has no deployments and no stored data, so the contracts can be
chosen cleanly without migration.

## Decision

### 1. A bounded context named Files owns provider file import and storage

The new bounded context is **Files**. Its Rust crates live under
`rsworkspace/crates/files/` and its protobuf packages under `trogonai/files/*`,
following [ADR#0034](./0034-rust-crate-domain-grouping.md) and
[ADR#0045](./0045-event-sourced-service-module-layout.md). The name "Media" is
not used, because channel media
([ADR#0044](./0044-inbound-media-fetch-out-of-band.md)) already owns it.

The first aggregate is `FileImport`: one provider file that a tenant asked to
have imported. A later sibling aggregate, `FileUpload`, will cover bytes a
person uploads directly. Both will share the storage, integrity and read rules
below.

Files owns:

- the import lifecycle of a provider file, from request to stored or failed;
- fetching the bytes through the connector relay under a workload grant
  ([ADR#0109](./0109-workload-held-connection-grants.md)), using the bounded
  download profile ([ADR#0110](./0110-bounded-download-relay-transport-profile.md));
- storing, sealing, deduplicating within a tenant, and serving those bytes.

Files does not:

- hold, resolve or refresh provider tokens, or see a `SecretRef`;
- decide which end user may see a file; Board does;
- parse provider messages or webhooks; the Board translator does;
- know about threads, issues, boards or any other caller concept;
- scan content for malware;
- deduplicate across tenants.

### 2. A FileImport is identified by its provider reference

`FileImportId` is a UUIDv5 under a fixed Files namespace over the canonical
encoding of a `ProviderFileRef`. The canonical encoding is a domain-separated,
length-prefixed sequence of the variant tag and its fields, the same technique
ADR#0107 uses for command ids, so two refs that differ in any field never share
an id.

`ProviderFileRef` is a oneof:

| Variant | Fields |
| --- | --- |
| Slack file | `team_id`, `file_id` |
| GitHub release asset | `installation_id`, `repository_id`, `asset_id` |
| GitHub user attachment | `installation_id`, `repository_id`, `asset_uuid`, and the container: `issue_number` or `comment_id` |

Each variant may carry an optional `provider_revision` for a provider that
replaces content under a stable id. A different revision is a different import.

The ref includes the receiving installation: the Slack team, or the GitHub App
installation. A provider handle is only meaningful to the credential that
received it, for the reason ADR#0044 gives for keying readiness by account, so
the same file seen through two installations is two imports. A GitHub user
attachment carries its container because the fresh download URL is obtained
from that container's rendered body
([ADR#0110](./0110-bounded-download-relay-transport-profile.md), section 6).

The `FileImport` stream lives in the tenant's own NATS account. Tenant isolation
comes from the account
([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md))
and the resolver declares the subject scope it writes into
([ADR#0027](./0027-decider-multi-tenancy-primitive.md)). The stream name, for
example `FILES_EVENTS`, is fixed by the wire contracts, not by this ADR.

### 3. Stored content is a claim check, and a per-tenant index lets imports reuse it

`FileStored` records a `ClaimCheck { StorageLocator storage_ref; Digest digest; }`
in the shape [ADR#0068](./0068-reference-fields-say-they-are-references.md)
requires, matching `trogonai.library.skills.v1alpha1.ClaimCheck` and
`trogonai.connections.types.v1alpha1.Digest` (algorithm `sha256`, 32-byte
value). Files declares its own copies in a Files types package, as each domain
already does.

A per-tenant JetStream KV bucket, the content index, maps a keyed digest to a
claim check that already holds those bytes. The key is
`HMAC-SHA256(tenant index key, sha256)`, with the index key derived from the
tenant's sealing series
([ADR#0083](./0083-sealed-content-envelope.md), section 3), so the key is no
confirmation oracle for a reader of the bucket. After a fetch completes and its
digest is known, the worker may look up the index and, on a hit whose object
still exists and whose recorded digest matches, record `FileStored` with the
existing claim check and delete the bytes it just wrote.

The index is a hint only. An entry can be stale, missing or wrong, and the
worker must verify before reuse. No decision depends on the index being
complete, and losing the bucket costs storage, not correctness.

Content is never shared across tenants. Each tenant's bytes live in its own
account and are sealed under its own series, so a cross-tenant index would also
be a cross-tenant confirmation channel.

### 4. Events

Package `trogonai.files.imports.v1alpha1`. Names follow
[ADR#0014](./0014-command-and-query-naming.md) and field vocabulary follows
[ADR#0040](./0040-contract-field-vocabulary.md); exact field numbers belong to
the protobuf PR.

| Event | Fields | Meaning |
| --- | --- | --- |
| `FileImportRequested` | `provider_ref`, location hint, `declared { file_name, media_type, declared_size }`, `connection_ref`, `requested_by`, `max_bytes` | The import exists and attempt 1 is open |
| `FileImportShared` | `requested_by` | Another principal asked for the same file |
| `FileStored` | `attempt`, `claim_check`, `size`, sniffed `media_type`, `stored_at` | Terminal success for the open attempt |
| `FileFetchFailed` | `attempt`, `reason`, `retryable`, `detail` | Terminal failure for the open attempt |
| `FileImportRetried` | `requested_by`, `retry_number` | A new attempt opens after a failure |
| `FileExpunged` | `reason` | Bytes are removed (later phase) |

The location hint is provider metadata the fetcher may use to reach the file,
for example a Slack `url_private_download` or a GitHub release asset API URL.
It is never authority: the relay grant decides what may be fetched, and the
hint is checked against the grant's path prefix.

`requested_by` is the `CommandPrincipal` the decider host derived from the
subject ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
section 2), never a payload field the caller chose.

`FileFetchFailed.reason` is one of:

| Reason | Typical cause | Retryable by default |
| --- | --- | --- |
| `NOT_FOUND` | Provider 404, deleted file | No |
| `ACCESS_DENIED` | 401 or 403, Slack HTML sign-in page | No |
| `TOO_LARGE` | Declared or streamed size over `max_bytes` | No |
| `UNSUPPORTED_SOURCE` | A ref variant or host this deployment cannot fetch | No |
| `INTEGRITY_MISMATCH` | Relay digest, local digest, or provider digest disagree | Yes |
| `CONNECTION_UNAVAILABLE` | No permitted connection, reconnect required, grant refused | Yes |
| `CREDENTIAL_ECHO` | The relay's verdict reports a credential in the body | No |
| `PROVIDER_UNAVAILABLE` | 5xx, timeouts, or retry budget exhausted | Yes |

`retryable` says whether a user retry can plausibly succeed. It does not cause
an automatic retry; transient retries happen before a failure is recorded
(section 6).

### 5. Commands go through CommandExecution with optimistic concurrency and command id dedup

All commands run through `CommandExecution`, with the stream-version
precondition and caller-supplied `command_id` deduplication of
[ADR#0057](./0057-decider-command-nats-binding.md), section 6.

- `ImportFile` is idempotent. On a new id it emits `FileImportRequested`. On an
  existing id from a principal already in the requester set it emits nothing.
  From a new principal it emits `FileImportShared`, so every requester is on
  record and can later read the file (section 9).
- `RecordFileStored` requires the attempt named in the command to be the open
  attempt. Recording the same digest again is a no-op. A different digest for an
  attempt that already stored is a conflict and is refused.
- `RecordFileFetchFailure` requires the open attempt and closes it.
- `RetryFileImport` is accepted only after `FileFetchFailed` and opens the next
  attempt with `FileImportRetried`. A retry after `FileStored` is a no-op.

### 6. Transient retries stay in the worker; terminal failures are recorded before the ack

A Files worker consumes `FileImportRequested` and `FileImportRetried` from the
Files stream on its own durable consumer. A transient failure (a 429 or 5xx, a
relay capacity refusal, a dropped connection) is negatively acknowledged with
backoff, honoring a provider `Retry-After` within the consumer's bounds. Those
retries never reach the stream.

A terminal failure, or the last delivery the consumer allows, is recorded with
`RecordFileFetchFailure` before the message is acknowledged, as ADR#0044
requires of its downloader. If the record cannot be written, the message is not
acknowledged and is redelivered. Readers never wait on absence alone: Board
shows a pending attachment as pending, and a user retry or the next delivery
moves it forward.

### 7. Bytes live in a sealed tenant object store

Bytes are written to a NATS object store in the tenant account, in the
`OBJ_files` bucket series, and sealed under the tenant's series by
[ADR#0083](./0083-sealed-content-envelope.md).

ADR#0083 today defines one object layout that seals a whole object in a single
seal. A provider file of up to 100 MiB is streamed, not buffered, so Files needs
a chunked object layout: each chunk is sealed on its own, and the AAD adds the
chunk index and a final-chunk flag to the object layout's fields, so chunks
cannot be reordered, dropped or truncated undetected. A 1 MiB chunk costs one
unit of the generation's seal budget. Adding that layout to ADR#0083's table is
part of this work (section 12) and lands before Files stores any bytes. Only
ADR#0083's stream-event layout is implemented in code today; the whole-object
layout is specified but unimplemented, so the chunked layout is new code either
way.

Objects are named per attempt, `imports/{file_import_id}/{attempt_id}`, where
`attempt_id` derives deterministically from the import and attempt number, so a
redelivered attempt overwrites its own partial object instead of leaking a new
one. ADR#0083 section 6 names referenced bytes by a keyed digest; a streamed
object cannot be named by a digest it does not have yet, and the attempt name
derives from no content, so it is no confirmation oracle either. The keyed
digest still names the bytes, in the content index.

Size limits:

- 25 MiB per file by default, configurable per tenant up to a 100 MiB ceiling.
  `max_bytes` on the import fixes the limit in force when it was requested.
- A declared size over the limit fails as `TOO_LARGE` without a fetch. A
  missing or false declared size is still caught by the relay's response cap.
- A per-tenant storage quota is checked before a fetch starts, and the stored
  size is charged when `FileStored` is recorded.
- At most 4 concurrent fetches per tenant.

`StorageLocator` is opaque, so an S3 backend remains possible later without a
contract change.

### 8. Integrity is checked twice, and against the provider where it can be

The relay computes a running SHA-256 over the body it streams and reports it in
its verdict ([ADR#0110](./0110-bounded-download-relay-transport-profile.md)).
Files computes its own SHA-256 over the bytes it receives. Both must match, and
the stored `Digest` is that value. Where the provider publishes a digest, as
GitHub does for release assets, it must match as well. Any disagreement is
`INTEGRITY_MISMATCH` and nothing is stored. Every read verifies the claim
check's digest on the opened bytes.

### 9. Board records provider attachments, and a process manager links them to Files

The Board translator records only the provider reference for an attachment.
That is new work: today the Slack and GitHub translators record no attachments
at all (both build the message with an empty attachment list, and Slack's
`file_share` subtype is ignored), so provider files are dropped rather than
fetched.

Board's attachment value (`threads.v1.Attachment` today: `id`, `name`,
`content_type`, `size`) gains:

- a source: the existing direct upload, or a provider source carrying the
  `ProviderFileRef` and, once known, the `FileImportId`;
- an availability: `PENDING`, `AVAILABLE` or `UNAVAILABLE`.

An `AttachmentImports` process manager runs on Board's reactor infrastructure
and records its steps on `BOARD_REACTORS`, in its own per-board stream keyed
`{board}.attachment_imports` beside the existing `{board}.schedules` and
`{board}.watchers`, recording the step before the command it issues and settling
it after, as those reactors do:

1. For each provider attachment Board records, it sends `ImportFile` to Files
   over the ADR#0057 decider binding: core request/reply on
   `files.{kind}.{id}.DeciderService.Decide`, where `files` is the Files host's
   prefix and `{kind}.{id}` is Board's service principal
   ([ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
   section 2). The `command_id` is deterministic over the Board attachment and
   the ref, so a redelivered step never imports twice.
2. It consumes Files events durably, on its own consumer of the Files stream.
3. On `FileStored` it sends Board's `LinkAttachmentFile`, which makes the
   attachment `AVAILABLE`; on `FileFetchFailed` it sends
   `MarkAttachmentUnavailable` with the reason.
4. A user's `RetryAttachment` on an unavailable attachment becomes Files'
   `RetryFileImport`, and the attachment returns to `PENDING`.

Each domain writes only its own streams. Board never appends to the Files stream
and Files never appends to a Board stream
([ADR#0024](./0024-agent-platform-stream-topology.md)): a fact is recorded once,
in the stream whose invariants need its order, and the other side reacts to it.

### 10. Board authorizes the reader, Files issues a short ticket, and bytes come from a separate origin

1. Board authorizes the end user against the attachment, using the same rules
   `readable_attachment` applies today (uploader, board-wide read, or a readable
   referencing thread). Today `readable_attachment` couples that check to a
   lookup of the stored object in Board's blob bucket, so it is split: the
   authorization rules become their own check, and the blob lookup applies only
   to direct uploads. For a provider attachment Board makes the check without
   touching its own blob bucket.
2. Board calls `FileDownloads.IssueFileDownload` with the `FileImportId`. Files
   checks that the calling principal, derived from the subject, is in the
   import's requester set, and returns a signed ticket valid for at most five
   minutes, bound to the import, the claim check and the download audience.
   Board passes the ticket to the client.
3. A download service on a separate origin, never Board's web origin, verifies
   the ticket, opens the sealed object, verifies its digest and streams it with
   `X-Content-Type-Options: nosniff`, a `Content-Security-Policy` of `sandbox`
   with no sources, and `Content-Disposition: attachment`. Only an allowlist of
   raster image types (PNG, JPEG, GIF, WebP) may be served `inline`, and only
   when the sniffed type agrees. SVG and HTML are never inline.

Files never decides which person may see a file. It decides only which service
principal may ask for a ticket.

### 11. Relation to ADR#0044

For connected providers this ADR supersedes ADR#0044's downloader placement:
the fetch moves to Files and the credential stays in custody, behind the relay.
It keeps three things from ADR#0044:

- the rule that a terminal failure is recorded before the acknowledgement;
- the readiness model: a reader treats "not yet known" as pending, bounded by
  its own deadline or a user action, never as failure;
- the Slack quirks: Slack's sign-in page answers a token without `files:read`
  with HTML, which is `ACCESS_DENIED`, and credentials are dropped at a
  cross-host redirect.

It drops ADR#0044's consequence that the downloader holds the provider token.
ADR#0044 still governs bot channels such as Telegram, whose token is not a
connection.

### 12. Delivery plan

Each step is one pull request and leaves the repository working.

1. These ADRs, the ADR#0044 and ADR#0096 notes, and no code.
2. Contracts: `trogonai.files.imports.v1alpha1`, the Files types and
   `FileDownloads` service, Board attachment source and availability, the grant
   holder oneof of ADR#0109, and the `BOUNDED_DOWNLOAD_HTTPS_V1` profile value of
   ADR#0110.
3. Sealing: the chunked object layout added to ADR#0083 and its implementation.
4. Files domain: the `FileImport` decider, its decider host binding and tests.
5. Connector control: workload grant issuance and the `FILE_IMPORT` permission
   purpose (ADR#0109).
6. Relay: grant loading from grant state and the bounded download profile
   (ADR#0110).
7. Files worker for Slack files: grant request, relay fetch, chunked sealed
   write, content index, quota and concurrency limits.
8. Board: translator records provider refs, attachment source and availability,
   the `AttachmentImports` process manager, `LinkAttachmentFile`,
   `MarkAttachmentUnavailable` and `RetryAttachment`.
9. Reads: `IssueFileDownload`, the download origin, Board read path and UI
   states.
10. GitHub release assets, then GitHub private user attachments.
11. `FileExpunged` and garbage collection, then `FileUpload`.

## Risks

- **Workload grants weaken the session binding.** Grants were designed around a
  Session attempt. A workload-held grant is narrower in purpose but has no
  attempt end to revoke it. ADR#0109 bounds it by purpose, method, path prefix,
  lifetime and confirmation key; the residual risk is a compromised Files worker
  that can fetch any file its tenant's permitted connections can reach, for the
  lifetime of its grants.
- **Relay topology and grant issuance load.** One grant per fetch means grant
  issuance scales with attachment volume, and the relay must load many grants
  instead of one. A burst of attachments (a Slack channel import) can queue
  behind connector control; the per-tenant concurrency cap of 4 bounds it.
- **Grant lifetime versus large files.** A grant lives at most five minutes and
  the relay deadline is 120 seconds. A 100 MiB file needs about 0.9 MB/s to fit;
  a slower provider fails as `PROVIDER_UNAVAILABLE`, and a retry gets a fresh
  grant. Raising the ceiling needs resumable fetches, which this design does not
  have.
- **Fragile private GitHub attachment fetching.** Private user attachments have
  no stable API; the fresh signed URL comes from the rendered `body_html`.
  GitHub can change that markup at any time. This variant ships last and fails
  as `UNSUPPORTED_SOURCE` when the URL cannot be found.
- **Deletion and garbage collection with dedup.** Once two imports share one
  object through the index, deleting one import cannot delete the object. GC
  must count live references across the tenant's `FileStored` events, and
  `FileExpunged` needs that rule before it ships.
- **Concurrent deliveries of one attempt.** Two deliveries of the same attempt
  write the same object name. If the provider content changed between them, the
  object can end up holding bytes whose digest is not the recorded one. Readers
  verify the digest and treat a mismatch as unavailable; the stream never
  records two digests for one attempt.
- **Serving untrusted content.** Provider files are attacker-controlled. The
  separate origin, `nosniff`, the sandbox CSP and attachment disposition are the
  defense; there is no malware scanning.
- **Whether channel-downloader-slack moves onto Files later.** The bot channel
  downloader still fetches Slack files with a bot token under ADR#0044. Moving it
  onto Files would remove a token holder but couple channels to the connection
  model. This ADR leaves it where it is and revisits it once Files has run.

## Consequences

- Provider credentials stay in custody and the relay. Neither Board nor Files
  holds a token.
- Board stops needing to fetch, size or store provider files. Its existing
  direct upload store remains until `FileUpload` replaces it.
- A provider attachment is visible in Board before its bytes exist, with an
  explicit availability, and a failure is legible and retryable by a user.
- Files is reusable by any caller that has a provider reference, not only Board.
- Files adds a stream, a KV bucket, an object store series, a worker, a decider
  host and a download origin to each tenant.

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
- [ADR#0096: Connection Use by Agents](./0096-connection-use-by-agents.md)
- [ADR#0107: Board Consumes Gateway Ingress](./0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md)
- [ADR#0109: Workload-Held Connection Grants](./0109-workload-held-connection-grants.md)
- [ADR#0110: Bounded Download Relay Transport Profile](./0110-bounded-download-relay-transport-profile.md)
