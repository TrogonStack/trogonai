# Coordination, persistence and distributed execution

[System architecture](../explanation/system-architecture.md) · [System Event Model](event-model/system.md) · [Verification streams](event-model/streams.md) · [Validation](event-model/validation.md)

This is the proposed implementation contract for the shared verification and release authority. Use it for decisions that depend on current rights in several histories. The read-only catalog works offline. The [local command service](../how-to/run-platform.md) uses a retained JetStream journal for authority. The shared query edge, delegated access and short-lived object capabilities remain design contracts. Existing product streams and external providers retain their own contracts.

## Addresses and messages

A project partition owns one tenant and project pair. Derive the authorized pair from the [authenticated principal](../../../../docs/adr/0026-command-authorization-principal.md) and checked membership. Compare the requested scope to it before any lookup. Resolve keys as typed segments under `tenant/{tenant}/project/{project}`. Reject ambiguous encodings, wildcard segments and IDs from a different scope. The suffixes are logical, independent of where the journal is placed.

| Suffix | Creation fact | Why concurrent commands must meet here |
| --- | --- | --- |
| `scope` | `ProjectRegistered` | Policy replacement and evidence trust |
| `change/{change_id}` | `ChangeOpened` | The one design, implementation request and code review admitted for this change |
| `claim/{claim}` | `ClaimProposed` | Revision, allowance, argument, review and guarantee |
| `task/{task}` | `TaskOffered` | Contributor attempt, submission and check grants |
| `check/{check}` | `CheckRequested` | One terminal verdict or interruption per verifier round |
| `release/{release_id}` | `BuildRequested` or `RollbackRequested` | One candidate for one target and one decision to ship |
| `route/{target}` | `RouteAuthorized` | [Signed permission and overlapping renewals](event-model/delivery.md#signed-scheduler-route) for one qualified Scheduler release and destination |
| `deployment/{target_id}` | `DeploymentStarted` | Successive attempts to change the same host, routing and writer boundary |
| `finding/{finding_id}` | `FindingRecorded` | Evidence, disposition, remediation scope and closure of one investigation |
| `delivery/{operation}` | `DeliveryStarted` | One outstanding external attempt and its reconciliation |
| `object/{object_id}` | `ObjectRetired` | Final retirement of one stored generation against all competing references |

Use [versioned protobuf contracts](../../../../docs/adr/0009-protocol-buffers-wire-contracts.md) for first-party commands, events, results and durable messages. Version the package and preserve field numbers. Keep product adapters at the edge. Internal calls use authenticated NATS request/reply, with durable notifications for committed work. A browser or external client needing a generated service API uses a ConnectRPC edge translating to the same handlers under the [transport policy](../../../../docs/adr/0003-ai-protocol-transport-taxonomy.md). The names below define logical operations, not deployed endpoints.

| Operation | Required input | Success and failure contract |
| --- | --- | --- |
| Submit a command | Command type/version, scope, logical target, expected local version or absence, command ID, correlation, cause, typed input, relevant attestations | Return committed event ID, local version, project position and receipt. Refusals give a stable category and authorized detail. Transport loss gives unknown outcome. |
| Read a command result | Scope, command ID, authenticated initiator or authorized delegate and intent digest | Return the original committed receipt, conflict or unavailable. Do not infer non-execution from a network timeout. |
| Read a view | View type, scoped key or bounded filter, cursor, optional minimum project position | Return data, schema version, checkpoint, completeness and any pending dependencies. Behind the requested position, wait within the caller's limit or return pending. |
| Stage or retrieve evidence | Purpose, parent grant, kind, byte length, digest and authorized byte range | Issue a short-lived capability bound to one operation and object. Return a verified object reference only after full readback. No arbitrary URL fetches. |
| Observe an external result | Pinned issuer, external operation and object identities, version or source position, kind, raw digest, observation instant and status | Authenticate, check against the request, preserve the original and translate to a named domain command. Quarantine unknown formats, changed duplicate bodies or mismatched targets. |

Use separate error categories for malformed input, forbidden action, version conflict, conflicting intent, stale premise, expired authority, failed business precondition, overloaded service and unknown result. Retry overload with bounded backoff and jitter under the original deadline. On conflict reload and decide again. Never silently change a guard that belongs to the business request. Malformed input, unauthenticated or unauthorized calls and overload are rejected before admission. They create no journal record. A final business refusal after admission stores a result only. No domain event or work follows. Security audit and attempt diagnostics remain access-controlled.

A receipt binds the schema, normalized business request, effective subject, initiating principal and target. Exclude trace headers and transport retries. Reuse the original bytes and command ID on ambiguous delivery. Fresh intent, a changed caller precondition or a changed input needs a new ID. The writer's observed project head is internal to an append attempt. Store the request precondition separately from its resulting version. Authenticate again before returning prior results. A historical receipt grants no fresh right to execute.

### Content identity

A typed reference includes scope, kind, schema, digest algorithm, digest and length. Hash exact retained bytes with SHA-256. For derived deterministic keys use a versioned domain tag followed by length-prefixed, typed fields, ordered lists and sets sorted by their encoded keys. Use fixed-width big-endian integers, UTF-8 strings with a defined normalization per field, explicit presence and UTC instants at declared precision. Reject unknown required variants, invalid encodings, ambiguous units and duplicate keys before hashing. Freeze cross-language golden vectors. Never assume that reserializing a protobuf message or JSON object yields the same bytes.

For signed input preserve the exact bytes covered by the signature, signer, verification policy and key identity. Verify historical integrity and current authorization separately. Project policy defines trusted issuers per method, allowed principals, retention class, runner profile, release target and separation of duties. Bind author, contributor, verifier, reviewer and release owner to actual principals and delegation chains. A different model session, agent name or certificate issued to the same actor does not satisfy independence. An identity or policy outage blocks fresh privileged actions.

## Transaction contract

**One conditional publish commits one decision for one project.** Project, Change, Claim, Task, Check, Release, Deployment, Finding, Delivery and Object retain their own logical histories. They share one ordered feed because a fact in any of them can change a decision in another. Every writer must check the same project head. The broker accepts the record only while that head still matches. No component performs a second write to make the decision valid.

The platform follows the [Board relationship feed](../../../../rsworkspace/crates/board/board-runtime/src/relationship_graph/feed.rs) and [Harness journal](../../../../rsworkspace/crates/harness/trogonai-harness-journal-nats/src/jetstream_journal_store.rs) pattern. The [generic Decider publisher](../../../../rsworkspace/crates/decider/trogon-decider-nats/src/stream_store.rs) checks the target subject. A verification adapter must additionally select the entire project as the comparison scope. Keep every command's own fold and business precondition.

### Channel and storage contract

Isolate tenants and environments by NATS account. Within an account, the platform operator provisions a file-backed `VERIFICATION_JOURNAL` stream covering `trogonai.verification.v1.journal.*.*.*`. The last tokens are project, record kind and key. Use a stable lowercase token per opaque ID, with a canonical reversible encoding for arbitrary inputs. Check lengths before admitting a command. No caller-supplied wildcard, subject override, extra token or alternate spelling. Validate that the envelope, account and subject agree.

| Channel | Producer and reader | Persistence |
| --- | --- | --- |
| `trogonai.verification.v1.command.<project>.<grant>` | Authorized client to command service queue group. Respond only to the request's generated inbox. | Core NATS request/reply. A response can be lost. |
| `trogonai.verification.v1.query.<project>.<verb>` | Authorized client to the query service. Reauthorize protected reads even on a cache hit. | Core NATS request/reply. Return checkpoint and completeness. |
| `trogonai.verification.v1.journal.<project>.<kind>.<key>` | Only the command writer publishes. Authorized readers pull the project feed through JetStream. | Retained decision records. Kind selects the logical owner, with `project.scope` for project policy. A terminal refusal uses `result.<command>`. |
| Evidence and snapshots | Staging service writes to private JetStream Object Store buckets. Separate readers get access by purpose and scope. | Immutable evidence by verified identity. Replaceable caches and snapshots have separate storage. |

The server binds each command grant to one actor, project and role. Enforce an exact publish ACL per caller. The action is in the typed payload. The service checks it against the role. Never allow a client to subscribe to the writer queue or publish directly to a journal. The concrete example below includes disjoint projects in the same account. A project reader and a project writer use **exactly** the same filter for their journal prefix.

```yaml nats-subjects
- kind: stream
  subjects:
    - trogonai.verification.v1.journal.*.*.*
- kind: consumer
  subjects:
    - trogonai.verification.v1.journal.demo.*.*
- kind: publish
  subjects:
    - trogonai.verification.v1.command.demo.manage
    - trogonai.verification.v1.query.demo.read-result
    - trogonai.verification.v1.journal.demo.project.scope
    - trogonai.verification.v1.journal.demo.release.r1
    - trogonai.verification.v1.journal.demo.finding.f1
    - trogonai.verification.v1.journal.demo.result.c1
    - trogonai.verification.v1.journal.demo.delivery.op1
    - trogonai.verification.v1.journal.other.project.scope
- kind: subscribe
  subjects:
    - trogonai.verification.v1.command.demo.*
    - trogonai.verification.v1.query.demo.*
```

- **Provisioning.** One operator owns streams, buckets, consumer configuration, subject mappings and permissions. Use NACK under Kubernetes. Pin the server and client versions, verify actual stream identity and configuration, and test the wildcard sequence check before enabling writers. An unsupported or ignored header disables writes. Keep commands, replies, product events, evidence chunks, mirrors and work queues outside the journal filter.
- **Authority.** Restrict journal publishing to the trusted adapter with the exact project grant. All replicas, imports, timers, refusals, repair operations and maintenance records use this path. A subject ACL controls where a writer can publish. It cannot enforce the conditional headers. Deny direct publishing by clients, workers and administrators in normal operation. Disable unguarded ingestion, sources, transforms and republishing into the feed. A bypass invalidates the guarantee.
- **Reads.** Use the standard JetStream message API for the journal and evidence metadata. [Disable direct reads](../how-to/run-platform.md#disable-direct-reads-on-existing-streams) on both streams. The adapter checks both streams on connection and rechecks the journal during use. A replica can lag behind the stream leader.
- **Retention.** Use Limits retention, file storage and three replicas on distinct failure domains for the proposed shared profile. Disable age expiry, per-message TTLs, rollups, per-subject eviction, deletion and purge. Use `DiscardNew` with explicit byte and message ceilings and alert before capacity is exhausted. Reject oversized records before publishing and put large outputs in object storage. A full journal stops new authority writes. Reserve operational headroom and keep an independent emergency stop for the serving target.
- **Consumption.** Restrict each service to its own pull, acknowledgement, lookup and reply subjects. Give each processor its own durable pull consumer over its assigned project, explicit acknowledgements, bounded pending count and policy-defined backoff. Acknowledge only after recoverable processing. On repeated failure surface the blocked position and reconcile from retained history. A delivery limit, lost consumer or acknowledged wakeup cannot remove the underlying work. Distinct readers may overlap under Limits retention.

### Three different positions

| Value | Meaning and owner |
| --- | --- |
| `stream_version` | Consecutive domain events for one logical identity. The first fact is version 1. A refusal does not advance this value. |
| `project_position` | Consecutive decision records within this project, including final refusal receipts and operational records. The writer proposes the previous value plus one. Only the winner persists it. |
| `sequence` | The broker-assigned physical stream sequence returned after storage. The **head** is the last such sequence matching the project filter. Other projects can occupy intervening positions. Never compute this value by adding one. |

Bind any cursor to its account, stream incarnation and project. Each record carries the previous matching sequence and previous record digest. A verified empty project starts at head 0 with no predecessor. A timeout, missing snapshot, recreated stream or lost history cannot establish emptiness. Use the authoritative retained feed, verify predecessor links and logical positions through the selected head and stop on a gap. A filtered read can skip other projects. It cannot skip a matching record.

### Read a complete project prefix

For the demo project, ask `$JS.API.STREAM.MSG.GET.VERIFICATION_JOURNAL` for `last_by_subj` equal to `trogonai.verification.v1.journal.demo.*.*`. Take H from the returned message's stream sequence. Verify its subject, scope and stored bytes. Use head 0 only for an explicit no-match response on the verified, intact stream with no evidence of a previous project history. An inaccessible stream or an unanswered request leaves the head unknown.

Read forward in stream order with the same project filter, starting at the first record or immediately after the last verified checkpoint. Stop at H. Check that the final record matches the lookup, including its digest. If the reader sees newer records before it can account for H, discard that incomplete read. Never substitute a consumer's delivery sequence, an acknowledgement floor, the stream's global last sequence or a local entity version for H.

A snapshot used for decisions has to cover all affected indexes at the same checkpoint, including command results, authorizations, restrictions and outstanding operations. A partial index can accelerate a lookup. Prove absence only after checking the rest of the prefix. If the writer used an older intact head, the conditional publish below rejects it whenever a later project record already won.

### Write algorithm

1. Authenticate and authorize the caller. Bind the typed request, original preconditions and principal to its command ID. Pre-stage immutable bytes and obtain source attestations. Reject a mismatched scope before revealing whether a prior result exists.
1. Read the last matching record from the designated JetStream stream and capture its sequence `H`. Reconstruct the complete project prefix through H from retained records or a verified checkpoint plus suffix. A lagging read can cause a failed conditional append. It cannot grant permission to act. Never use an unverified read model as the prefix.
1. Find the command ID within that prefix. Return a matching stored result, including a refusal, after checking current read access. Reject changed intent under the same ID. Otherwise fold the minimal target state, verify the caller's original version or absence, and derive current policies, grants, holds, graph membership, object eligibility and decision pins from the **same** prefix. Check for new dependencies and previously absent holds. If any required input is unavailable, leave the decision blocked.
1. Sample a trusted decision time with a bounded uncertainty interval. Check the entire interval against the applicable grant and deadline. Evaluate the pure command. Encode one [journal record](event-model/journal.md#record-forms) with its predecessor, receipt, accepted fact and permitted work, or just its final refusal. Do not run an external effect while deciding.
1. Publish to the concrete subject using the headers below. Check the error field first. Require a nonduplicate publish acknowledgement from the expected stream with a sequence greater than H. A stream name with sequence zero is insufficient. Attach that sequence to the returned receipt. The stored record and its broker metadata together reproduce the response. The assigned sequence cannot be written into the original payload in advance.
1. On a definite sequence conflict, discard the prepared record. Read the new prefix, look up the command again, reauthorize and **decide again**. Keep the original intent, caller guard, signed packet and identity unchanged. If a caller input must change, finish or reconcile the old request and start a new command. Bound contention retries and return a retryable result when exhausted.
1. On timeout, connection loss or an ambiguous acknowledgement, report unknown and recover by command ID. A negative lookup alone cannot disprove an in-flight append. A competing retry must use the same protected algorithm. An unchanged proposal may be resent with its original head while still eligible. A later head requires redecision. Never update only the header on a stale approval.

For a release decision that read the last demo project record at sequence 84, publish to `trogonai.verification.v1.journal.demo.release.r1` with these NATS headers.

```text
Nats-Expected-Stream: VERIFICATION_JOURNAL
Nats-Expected-Last-Subject-Sequence: 84
Nats-Expected-Last-Subject-Sequence-Subject: trogonai.verification.v1.journal.demo.*.*
```

The last header overrides the comparison subject. Changing the project policy, opening a Finding or consuming a grant advances this same head. Activity in a different project does not. Omit `Nats-Msg-Id` on these authority writes. The command result in retained history supplies durable deduplication. If a client adds transport deduplication, treat a duplicate acknowledgement as a prompt to read back the matching committed record, never as proof of a newly accepted decision.

### Why this is a transaction

Suppose two writers decide from the same complete prefix ending at H. Every permitted append matches the same project filter and changes its last sequence to a value greater than H. JetStream's conditional publish admits at most one of the two proposals at H. The losing writer must incorporate the winner before trying again. Inductively each committed decision used the exact preceding project prefix. A command ID found in that prefix cannot produce a second business result. Receipt, fact and pending work share the fate of one stored message.

This argument relies on the broker enforcing the guard for all concurrent writers, a retained history that cannot move backwards, complete reads, trusted decision code and no bypass. It provides a serial order **within one project**. It does not atomically change another project, a bucket, an identity provider, a Scheduler stream, a Kubernetes resource or an external API. Disable live cross-project reuse when a premise requires a synchronous revocation check that the provider cannot enforce. A project can import an explicitly authorized immutable packet and establish its own binding under policy.

**Time is a separate constraint.** The order of competing renewal, expiry and submission decisions is protected by the head check. JetStream cannot evaluate a business deadline at the moment it stores the message. A decision-time policy uses the recorded trusted instant and rejects uncertain clocks. Recheck rights and deadlines at dispatch and at the target. Where a hard cutoff at commit or execution is mandatory, require an enforceable independent cutoff or disable that profile. A delayed acknowledgement never extends an expired right.

See the [worked conflict and recovery histories](event-model/journal.md#withdrawal-against-approval) and the [bounded model](../../../../tlaworkspace/verification-journal/VerificationJournal.tla).

## From a committed fact to work

| Source and pending work | Stable operation identity | Completion evidence and retry rule |
| --- | --- | --- |
| `ImplementationRequested` awaiting Board | Change, request key, destination | Link the returned issue and work identifiers. If create timed out, query by request key or require manual reconciliation before another create. |
| `WorkAuthorized` awaiting an offer | Work key from Claim | `TaskOffered` at that key. Duplicate notification after a crash rereads Task. |
| `TaskLeased` awaiting submission | Task, attempt, generation and holder | Submission, release, retirement or exact expiry. A lost timer is recovered from the due set. A renewal invalidates the earlier deadline. |
| `CheckAuthorized` awaiting an independent run | Submission, slot and authorized round | Create the matching Check once. The Check identity binds one execution request. Retry a failed run only with a new authorized round. |
| `BuildRequested` awaiting bytes | Release, pinned build recipe and source | Read the builder's retained result, compare provenance, then record the outcome. A different build is a new release. |
| Authorized target action | Target, generation, action, desired digest and prior observed baseline | Require provider operation ID and independent target readback. Suppress concurrent conflicting effects until the earlier operation is accounted for. |
| `RegressionApproved` awaiting feedback | Finding, approved revision and destination | Separate acknowledgements for Atlas and Board. Retry only the missing destination with identical content. |

The pending set is a fold of work descriptors, authorizations, withdrawals, [delivery attempts](event-model/journal.md#delivery) and the owning workflow's completion facts. The journal serves as the outbox. In-project processors submit the next guarded command with a stable ID. For a provider call, commit `DeliveryStarted` before the first send and require `RedeliveryAuthorized` before a replacement attempt. Losing an acknowledgement requires readback. Consumer ownership gives no right to take a Task, claim a Board epoch or change a deployment.

For each inbound notification retain the immutable source identity and body digest in the translated command. Detect changed duplicates before accepting them. Acknowledge a message only after the decision is recoverable or the input is durably quarantined. For a projection, persist its data before advancing its cursor and make the fold idempotent by record identity. A crash after the write can repeat that input. A cursor ahead of recoverable data invalidates the view. Recover from the previous verified checkpoint or the full feed. Rebuilding an index issues no commands.

| Last known observation | Live reconciler action | Forbidden inference |
| --- | --- | --- |
| Pending, no dispatch attempt | Recheck current authorization and charge against an existing reservation. Dispatch only if still permitted. | A notification created new rights |
| Dispatch attempt recorded, no answer | Query durable provider history using the original identity. If the provider can prove absence and fence the old attempt, reissue the same operation within its grant. Otherwise expose unknown and escalate. | Timeout means it never ran |
| Provider accepted, process running | Resume observation. Ask for cancellation on expiry or withdrawal. Require settlement before competing irreversible actions. | A cancelled wait killed the process |
| Output recorded, application acknowledgement lost | Read back object and issuer, then retry the original completion command with the same ID. On stale authority retain the artifact only for diagnostics and impact review. | A fresh lease can claim the old upload |
| Terminal domain fact already present | Derive settlement from the owning fact and reconcile any missing transport receipt. A conflicting late result opens investigation. | Another execution is needed |

Define retries, maximum backoff, absolute cutoff, allowed destinations and a named escalation owner in the operation policy. Stop when any applicable cap is exhausted. Persist a stable blocker reason and the last readback reference for the operator. A person can attach authenticated reconciliation evidence through the owning command, retire the task, halt deployment or open an investigation. They cannot mark an unknown effect successful by clearing a queue.

### Private execution

1. An admitted requirement names the method, source closure, controls, allowed environments, independence slots and worst-case spend. The resolver joins the [evidence records](contracts.md) and reserves compute per package on Claim. An ambiguous requirement becomes an expert question. A method prohibited in the available environment stays blocked.
1. The dispatcher filters by trust domain, producer version, platform, isolation, memory, CPU, disk, build locks and remaining time. Preserve local-only producer restrictions, normal gates and project limits. Schedule independent eligible slots fairly across projects with bounded queues. Enforce [admission limits](../../../../docs/adr/0028-decider-admission-control-and-backpressure.md) on command execution as well as runner capacity. Return overload before creating an unbounded wait.
1. A contributor takes a Task. For a verifier, the coordinator instead obtains an authorized Check. Bind the job to the authenticated principal, grant, immutable input digest, allowed executable and arguments, output kinds, quota, deadline and operation key. Durable NATS can wake the coordinator or deliver a job. A redelivery cannot increment the attempt or grant.
1. Provision an isolated workspace with read-only inputs, scratch output, bounded resources, restricted network and narrowly scoped object access. Treat source, test output and contributions as untrusted. No production credentials, shared writable build tree or unconstrained command from a submitted record. Keep verifier workspaces and write credentials separate from contributors. A remote worker unable to enforce the profile is ineligible.
1. Record start, tool identities, arguments, selected inventory, exit reason, output digests, consumption, cancellation and cleanup. Seal output before returning it. Enforce the deadline locally and recheck it at acceptance. On failure isolate leftover resources and prevent reuse until cleanup is confirmed. A worker that can only report its own success cannot supply independent attestation.
1. Join by the manifest's exact set of required slots and authorized rounds. One lost branch leaves the whole requirement open. Retry an interrupted verifier against the same immutable submission. A defective submission requires a new contributor attempt. A direct in-scope counterexample goes to review. Disagreement is never resolved by majority.

Local Hydro results must be obtained under the owning local policy. A private pool, a CI job or an environment variable override cannot change that restriction. A local report without eligible independent evidence remains advisory. If a release needs that evidence, leave it blocked.

## Storage lifecycle and recovery

- **Evidence.** Upload bytes under an expiring grant to a unique project-scoped object generation. Restrict mutation to the storage service. Verify digest, kind, length and immutable generation by readback before citing it. Never reuse a name for replacement bytes. Object Store alone does not enforce this application rule. The referencing journal record pins the generation. An interrupted upload is unreferenced. Reclaim only through [guarded retirement](event-model/journal.md#object-retirement). A missing or corrupted object denies use and triggers review.
- **Privacy.** Keep raw traces, personal data, credentials and large logs out of journal records. Separate retention policies for evidence, operational diagnostics and caches. Retain release inputs through their required audit, review and rollback windows. After an authorized deletion preserve only permitted identity and disposition. A historical reference cannot satisfy a new check if its required input is gone.
- **Replay.** Verify the predecessor sequence and digest, project position and target version where applicable. Rebuild command receipts, grants, holds, dependencies, pending work and pins from the same prefix. Keep separate cursors for external owners. A checkpoint records the stream incarnation, schema, processor or handler, project position, last matching sequence and verified prefix digest. A command-specific snapshot cannot establish project-wide absence. A missing or inconsistent snapshot requires replay. Disable live effects throughout the rebuild.
- **Capacity.** Count approvals, refusals, delivery attempts and maintenance records as writes. Measure bytes per record, peak writes per project, conflict rate, catch-up time, cold replay and working set of retained command IDs. Project writers contend by design. Use bounded admission, jitter and per-project scheduling. Keep independent projects parallel. Do not split a contested invariant across guards to relieve contention. Add snapshots only against measured recovery needs. Preserve original receipts even after the broker duplicate window expires.
- **Upgrade.** Deploy compatible readers before enabling new record types. Stop authoritative decisions for the affected project on any required fact the writer cannot interpret. Rebuild views in shadow and compare at a common verified head. Maintain one active journal namespace. A subject migration requires fencing all old publishers, draining outstanding writes, proving the complete history and all deduplication keys survived, then authorizing only the new writers. Never dual-write competing histories.
- **Failover.** Require the configured replication quorum and acknowledgement policy. On leader change, reconnect to the same stream, read back ambiguous commands and repeat the head comparison. Never turn a timeout into an empty project. A client without a verifiable prefix or write quorum may expose dated historical reads where authorized. It must withhold promotion and new dispatch.
- **Restore.** Distinguish routine leader election from disaster recovery. Fence prior writers, stale publish requests and provider generations before selecting a restored journal. Use a fresh, isolated account or subject namespace to exclude old requests after recreation. Restore the retained journal with original sequences and verify its incarnation mapping, continuity, trusted commit watermarks and object inventory. If sequence preservation or any acknowledged decision is uncertain, remain read-only and reconcile the gap. Rebuild projections, timers and outstanding requests with dispatch paused. Read back actual target generations before enabling new effects. Never reuse an older target generation.

Production qualification must test replication, failure domains, storage synchronization and restoration under the chosen durability policy. A positive acknowledgement on a single local server does not establish survival of simultaneous node or disk loss.

## Signals an operator needs

Use [OpenTelemetry](../../../../docs/adr/0008-opentelemetry-observability.md) with links across asynchronous deliveries. Preserve cause, command, event, check, operation, release, generation and finding identities in authorized traces. Keep subject data and high-cardinality identifiers out of metric labels. Use bounded outcome, phase, environment class and producer labels.

| Symptom | Inspect first | Safe response |
| --- | --- | --- |
| Pending age or projection lag approaches a deadline | Oldest unsatisfied operation, cursor gap, broker lag, available runner profile | Restore the reader, scan from the checkpoint, suppress duplicates. Never extend a grant implicitly. |
| Reuse rate jumps while work falls | Selected requirement set, input closure, missing controls, paired fresh runs | Disable reuse for the affected policy and run the full eligible inventory. |
| Independent runs disagree or a trusted object cannot be read | Signed inputs, issuer, byte inventory, method bounds and first divergence | Hold affected decisions, preserve both results and require review. |
| Unknown effect, target mismatch or multiple serving generations | Provider operation record, observed route, process identity, writer lease and traffic fence | Stop promotion, contain, reconcile and require an authorized repair. |
| Denials or time uncertainty spike | Identity provider, current entitlement revision, clock health, JetStream leadership and quorum | Preserve restrictions. Restore the failed dependency before admitting fresh work. |

Every active rollout needs an assigned operator, an observation deadline and a tested stop path. A dashboard, metric or sampled trace may initiate investigation. Only the owning command records a durable disposition.
