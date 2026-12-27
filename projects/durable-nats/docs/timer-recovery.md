# Upgrade timer storage

Use this when upgrading an installation that persisted state with older
versions of this runtime, including timer subjects that contained only the
object id. Establish applicability from the actual deployment history and
retained data; this guide establishes neither a deployment nor affected
historical data. If no older runtime persisted state, historical migration and
reconciliation are not prerequisites.

Stop older server processes before starting the new version. Older writers
cannot preserve the migration cursor and still publish timer subjects shared
by origins. For an applicable installation, complete the evidence capture
below before upgrade startup, recovery, or garbage collection.

Run NATS 2.14 or newer with JetStream enabled. Bootstrap enables
`allow_msg_schedules` and `allow_direct` on the workflow stream, preserving its
other configuration. Direct reads support broker-aware reconciliation after a
scoped timer registration is lost.
Message scheduling requires the [JetStream scheduler](https://github.com/nats-io/nats-architecture-and-design/blob/main/adr/ADR-51.md).
Delayed messages require scheduler support; cron expressions require NATS 2.14.

## Recovery behavior

Timer subjects now include separate SHA-256 digests of the full origin and
object identifiers, keeping them bounded independently of legal id lengths.
Promise settlement, task lease changes, and schedule deletion in one origin
cannot replace or purge another origin's registrations with the same object id.

The server discovers legacy origin records through the outbox recovery sweep,
including idle origins with empty outboxes. It reconstructs pending promise
deadlines, armed task deadlines, and schedule registrations in bounded batches.
Each batch commits its cursor and registrations together through the origin's
CAS revision. Failed saves and competing writers leave the cursor retryable;
restarting the server continues from persisted progress. Overdue one-shot
registrations fire immediately through the broker scheduler.

Far-future deadlines keep their original timestamp in stored state and timeout
messages. The publisher bounds each one-shot broker registration to a
checkpoint at most one year from its shared broker-clock estimate, within the
broker's signed nanosecond timestamp range. A matching delivery before the
application deadline re-arms the timer. This prevents a year-9999 deadline from
wrapping into an immediate broker delivery without expiring the application
promise or task early. Cron registrations retain their recurring schedule.

Legacy queued timer operations are discarded during reconstruction. Shared old
broker subjects are left in place because purging one could cancel another
origin's timer. Old deliveries still pass through the existing deadline,
version, and schedule-token guards. Retire legacy broker registrations only
after every origin has completed migration and older writers remain stopped.

After the outbox is clear, the periodic recovery sweep examines idle scoped
origins. Each pass restores up to 64 missing registrations per origin.
Later passes skip registrations already restored. It derives the expected promise, task, and cron timer
records and reads the last retained message for each exact subject. A missing
record is appended through the origin CAS and existing outbox publisher. A
retained record with a different subject, schedule target, schedule header, or
semantic body fails closed. Legacy migration, cron catch-up, and origins with
queued timer work remain on their existing recovery paths. This pass cannot
prove provider-side execution or deployment-wide retention, so those receipts
remain part of release acceptance.

## Payload limits and storage

Application state, including ordinary request outboxes, keeps its existing
payload budget. Migration bookkeeping and its bounded registration batch have
a separate host-owned budget. A new batch waits until the previous one drains,
so a broker outage cannot grow migration metadata without a bound.

When the complete record no longer fits in one KV value, the server writes
immutable bounded chunks and publishes a small manifest through the same
origin CAS revision. Readers check the chunk count, lengths, digest, origin,
and root revision before returning state. Existing JSON records remain readable.
This allows an origin already at the application-state limit to migrate
without increasing that limit or losing read access.

Each chunk generation has a durable receipt before writes begin. The receipt
is sealed after all chunk writes finish. Cleanup retains the current generation
and fences an obsolete writer's expected origin revision before deleting its
chunks. Open or ambiguous receipts remain in custody because a paused writer
could still create chunks later. Cleanup scans bounded batches with a persisted
cursor, so progress survives leadership changes and continuous new generations.

Origins longer than the routing threshold use bounded storage keys for new
records. An existing legacy key remains authoritative, including a tombstone;
the loader and cleanup refuse ambiguous legacy and bounded heads, and reject a
stored origin that does not match its physical key. Deployments that already
stored long legacy keys with a custom NATS control-line limit must retain that
setting for writes and cleanup fences. Stop older writers before upgrading.

Small broker payload caps may require a bounded-memory leader scan to determine
legacy-key authority. The scan checks the whole captured range and validates
both presence and absence against a stable authority boundary. Continuous
origin-root writes can exhaust its retries; buckets retaining older revisions
also require the stream-wide append boundary to stay stable. Temporarily
quiesce the relevant writes and retry recovery if this produces repeated CAS
conflicts. A failed scan leaves existing authority unchanged. The exact lookup
and scan rules are described in [`Origin storage compatibility`](routing.md#origin-storage-compatibility).

Migration reconstructs deadlines present in stored state. It cannot establish
whether an old cross-origin collision already suppressed a historical timer or
effect. Reconcile such outcomes from application evidence before resuming work
whose result is uncertain.

## Preserve evidence before historical reconciliation

Use the actual deployment's process and controller inventory to identify the
engine writers, application workers, entry points, and restart policies that
can affect the target. Record binary or image digests and the NATS account,
domain, bucket, partition, and origin configuration. Quiesce the relevant
writers and workers, and retain drain, exit, and no-respawn evidence. Runtime
lease or clock keys do not establish which build is running or that all writers
have stopped. Broker-scheduled messages can still append after engines stop.

Before starting the new runtime, preserve a raw broker backup or verified
read-only export of `KV_WORKFLOW_STATE` and `WORKFLOW`. Capture stream identity,
configuration and sequence boundaries, consumer state, retained messages and
headers, root records, chunks, storage receipts, and retained KV tombstones and
history. Record capture times, hashes, enumeration errors, and retention gaps.
Do not purge data to obtain a quiet capture.

Decode an immutable copy using the runtime's manifest, chunk, digest, length,
origin, physical-key authority, and revision checks. Preserve raw records and
decode or authority errors alongside decoded state; a failed JSON parse does
not establish absent state. The project CLI has no lossless export or offline
decoder command. Starting `serve` or `connect-serve` runs bootstrap and recovery,
and the [inspection commands](inspect-a-run.md) can mutate state and omit data.
They do not substitute for this capture.

## Reconcile previously fired cron runs

New cron occurrences keep their promise, task, and origin tag in the schedule's
owning origin. Confirmed publication also scopes broker deduplication by
destination, so origins can reuse schedule ids and fire at the same instant.

Older versions created cron output under an origin equal to the generated
promise id. Existing promises and tasks in those documents remain there after
the upgrade; timer reconstruction does not move workflow state. Workers
configured for the schedule's owning origin cannot read that misplaced task.
Older broker deduplication could also suppress one origin's occurrence when
another origin used the same schedule id and firing instant.

Before resuming affected schedules, inventory full decoded origin records for
promises carrying `workflow:schedule`, including roots that `promises runs`
omits. For each candidate, record its containing origin and physical revision,
schedule id, firing instant, historical schedule configuration, and any
surviving source outbox or retained message. Current configuration and
`lastRunAt` are not a historical firing or delivery ledger. An origin equal to
its promise id can identify a candidate for inspection, but does not establish
ownership. Schedule ids can be reused across origins, and the old output does
not reliably identify which owner created it.

Use application and effect-provider receipts to reconcile each affected run
before recreating, settling, or retiring it. Tie the proposed owner and effect
outcome to scoped business or idempotency keys and provider transaction or
resource receipts. A publish acknowledgment, missing promise, unresolved task,
or storage-generation receipt does not prove that an effect never occurred.
Record a reviewed disposition for each run, and leave ambiguous ownership or
effect outcomes for explicit reconciliation instead of assigning an origin or
replaying the effect from those fields alone.
