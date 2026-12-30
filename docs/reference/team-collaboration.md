# Team collaboration ownership

Use this reference when replacing a Team host or investigating an
uncertain write. See [Serve Team rosters](../how-to/serve-team-rosters.md)
for the commands and [ADR 0116](../adr/0116-team-membership-and-agent-identity.md)
for membership policy.

JetStream holds the authoritative event histories. A command loads the
history for its scope, applies the owning Decider and appends events at
the expected position. A broker reply can be lost after a successful
append. A snapshot alone cannot establish access. Do not truncate
history to free capacity.

`<hex-tenant>` below means lowercase hex over the UTF-8 bytes of the
tenant ID. Peer and vault bucket names use the tenant string as a NATS
token instead.

## Authoritative Decider streams

| Concern | Stream | Snapshot bucket | Replay ceiling | Owns |
| --- | --- | --- | --- | --- |
| Membership | `TEAM_<hex-tenant>` | `TEAM_SNAPSHOTS_<hex-tenant>` | Additions through revision 16,385. Removals through revision 32,769 | Empty Team creation and ordered Agent member add or remove. Logical Team revision is distinct from store position. |
| Managed peer | `PEER_<tenant>` | `PEER_SNAPSHOTS_<tenant>` | 4,096 events per Peer | Enrollment, attachment lease, heartbeats, durable inbox, batch preparation, acknowledgments and receipts. Heartbeats consume history. |
| Shared channel | `TEAM_CHANNEL_<hex-tenant>` | `TEAM_CHANNEL_SNAPSHOTS_<hex-tenant>` | 4,096 original events and up to 8,192 recovery events per channel | Create, archive, rotate, join, leave, posts and per-reader cursors. Payload bytes stay in the channel vault. |
| Work claim | `TEAM_WORK_<hex-tenant>` | `TEAM_WORK_SNAPSHOTS_<hex-tenant>` | 16,384 events per task | Offer, claim, renew, complete and cancel. Fencing token and claim deadline live here. |
| Job | `TEAM_WORKFLOW_<hex-tenant>` | `TEAM_WORKFLOW_SNAPSHOTS_<hex-tenant>` | 16,384 events per job | Open plan, step activation, step results, reviews, panel satisfaction and cancel before completion. |
| Direct routes | `TEAM_ROUTE_<hex-tenant>` | `TEAM_ROUTE_SNAPSHOTS_<hex-tenant>` | 4,096 changes per Team | Mesh versus supervisor routing for private discovery and delivery. Independent of membership revision. |
| Human handoff control | `HANDOFF_CONTROL_<hex-tenant>` | `HANDOFF_CONTROL_SNAPSHOTS_<hex-tenant>` | 4,096 decisions per handoff | Pause, resume, request review, approve delivery or cancel. Each decision records the administrator, reason and handoff revision. Newest-first pages return 20 decisions. |
| Session review input | `TEAM_INPUT_<hex-tenant>` with `--session-input` | `TEAM_INPUT_SNAPSHOTS_<hex-tenant>` | 2 events per request | One `RequestSessionInput` followed by a Person decision or withdrawal on verified detach. Snapshots never authorize. Expiry is derived on read. |

Each Team, channel, task, job, Peer, handoff and Session-input request
keeps its own subject within the tenant stream. Equal IDs in different
Project or Team scopes resolve to independent histories.

## Encrypted content

| Store | Bucket | Role |
| --- | --- | --- |
| Peer vault | `PEER_VAULT_<tenant>` | Sealed private message bodies. The Peer stream stores claim-check references and delivery evidence. |
| Channel vault | `CHANNEL_VAULT_<tenant>` | Sealed channel post bodies, at most 2,048 UTF-8 bytes of plaintext per post. |

Both vaults derive keys from the same 32-byte
`TROGONAI_PEER_VAULT_KEY_HEX` master. Losing the key leaves retained
ciphertext unreadable. Migrate sealed values before changing the key.

### Sender recovery

A preissued Session owner can retain one encrypted record per Session
and Ready attempt in `PROVIDER_SENDER_RECOVERIES`. The owner reads
the original request key, reviewer Peer ID, byte count and turn
coordinates from this stream after connector loss. The Team host and
Peer clients have no journal grants. The owner still checks the
independent `PROVIDER_PRIMARY_COMPLETIONS` journal and completed Session
history before acknowledgment. Each journal uses its own sealing keys.

## Identity and policy sources

| Store | Writer | Host use |
| --- | --- | --- |
| `PROVIDER_ATTEMPT_APPROVALS` | Session access owner, scheduler, execution owner, model owner and exit observer under [separate broker grants](../how-to/serve-team-rosters.md#publish-independent-session-approvals) | The Session host checks each approval against authenticated inventory. A withdrawal permanently ends that approval. The Team host has no access. |
| `TEAM_DIRECTORY` | Directory service through `TeamDirectory` | Resolves one Team for a logical tenant, Project and collaboration reference when runtime inventory is required. |
| `TEAM_ACP_SESSIONS` | ACP provisioner through `AcpSessionInventory` | Binds one caller to a native Session and a provider Session until expiry or revocation. |
| `TEAM_SESSIONS` | Trusted Session owner via `TeamSessionPublisher` | Binds caller to Team, Agent revision pin, installation and native Session. Rechecked on delivery. |
| `TEAM_SESSION_ASSIGNMENTS` | Trusted runtime via `TeamSessionAssignmentPublisher` | Pins a Ready launch, configuration and expiry to a Session. The host rechecks the exact inventory revision and contents before and after reading membership. |
| `TEAM_PRIVATE_OFFER_POLICIES` | Trusted policy publisher via `PrivateOfferPolicies` | Optional private offer authority for an exact sender, recipient, role, capability set, budget ceiling and time window |
| `TEAM_ROLE_ASSIGNMENTS` | Trusted policy owner via `TeamRolePublisher` and [opt-in administrator reductions](../how-to/serve-team-rosters.md#reduce-or-revoke-a-role-grant) | Roles, capabilities, claim capacity and grant deadline. Capabilities must match offered skill keys on the pinned Agent revision. Rechecked on claim and renew. |
| `TEAM_ROLE_POLICY_<hex tenant>` | Trusted issuer via `RolePolicyApi` and a separate operator via the API or [signed Console](../how-to/serve-team-rosters.md#manage-an-operator-delegation-in-the-console) | With [`--require-role-policy`](../how-to/serve-team-rosters.md#require-independent-approval-for-role-claims), each Work resolution requires a live operator grant for the same Project, Team, Agent and revision. Only shared roles and capabilities apply, with the smaller capacity and earlier deadline. |
| `TEAM_WORK_LIMITS` | Trusted policy owner via `WorkLimits::publish` | Optional limits on active units, concurrent claims, cumulative units and private role delegation for one Project and Team. |
| `TEAM_INPUT_GRANTS` | Trusted publisher outside the Team host | Exact Person grant for `review_focus` on one Project, Team and Agent. Exclusive `expires_at` in Unix milliseconds. Rechecked on every signed read or answer. Never substitutes for Project membership or a managed Session. |
| `RESOURCE_HIERARCHY` | Hierarchy owner via `project-lifecycle-feed` for Projects and `agent-placement` (`AgentPlacementProjection`) for Agents | Live Project and Agent placement. The Team host only reads it. |
| `PROJECT_MEMBERSHIPS` | Project membership service | Person principal roles for Console and NATS admission. |
| Agent revision registry | Agent platform | Lifecycle and revision identity for admission. A newer activation does not rewrite Session pins. |

With `--managed-peers --require-session-assignments`, only version 2 and
version 3 Session bindings qualify. Version 3 marks a single owner's claim
on independently issued inventory. The older publisher cannot confirm
that claim or acquire its revocation receipt. The default also accepts
legacy version 1 bindings.

Both modes reject assigned bindings when the assignment is missing,
expired or changed. Neither mode grants access from a native Session ID alone.
The running host pins the assignment bucket on first use. If the bucket is
replaced, the host rejects assigned access even when the new bucket has
identical records and revisions. Verify current grants and deletion markers
before restarting the host against a restored inventory.

Retain delete markers on Session, assignment, private offer policy, Work limit, role and Session-input
grant keys while corresponding Peer, Work or Session-input history can still
exist. A delayed write must not recreate a revoked binding.

The host advertises `can_manage_delegations` when role administration
and independent policy enforcement are both enabled. `TeamDelegationService`
uses the signed administrator identity, tenant and host clock. Each
change requires the exact policy revision. An expired grant remains
visible for revocation. The last two of 16,384 policy events per Agent
revision remain available for grant revocation and ceiling closure.
The tenant stream has a separate byte limit. Monitor free space because
a full stream rejects new decisions, including revocations.

### Project lifecycle and Agent placement

The hierarchy owner opens the tenant's protected Project stream and
snapshot bucket with `ProjectHistoryConfig`. The dedicated
`project-lifecycle-feed` process reads up to 128 events per page and calls
`ProjectLifecyclePublisher::apply` on creation, archival and unarchival.
It records each applied position with the creation times of the Project
stream and hierarchy bucket. Competing owners advance the same checkpoint
by revision. The driver exits on a malformed checkpoint, a gap in the
history or a change of authority. It does not provision resources.
The publisher reads the current hierarchy revision before replaying the
Project history and checks both revisions around the update. An archived
Project gets a delete marker even if the owner first sees it after archival.
Keep this marker so a delayed create cannot restore access.

Project history and the hierarchy bucket commit independently. A conflict
requires the owner to replay the Project again. Team readers see the
previous placement until the hierarchy update commits. A replaced stream
requires the owner to verify the restored history and reopen it.

The hierarchy owner records each Agent’s placement in a protected
tenant and Agent event stream. Place and move require a live destination.
The first placement requires an empty stream. Later mutations require the
exact placement revision. The owner reserves the final slot in the 4,096
event limit for removal. Repeated moves to the current Project and repeated
removals at the current revision confirm without appending.

The `agent-placement` command updates the projection after a successful
append. Its `feed` subcommand recovers missed updates from a durable
checkpoint independent of Project lifecycle. It verifies the history and
hierarchy stream identities and replays pages of up to 128 records.
A committed removal leaves a tombstone. Missing history alone cannot
delete a placement. Use `reconcile` to apply committed history for one Agent.
Project creation records only the original parent and cannot authorize moves.

## Rebuildable views and transport

The host derives views from retained histories and live authority. A
connection carries requests and replies without owning business state.

| View | Source | Limits and recovery |
| --- | --- | --- |
| Live presence and wake capability | Current Peer attachment plus heartbeat lease (10 seconds). A private role worker waits for an eligible assignment. A general worker can wake for any permitted inbox turn | Lease expiry, detach, host that cannot read Peer history |
| Advertised private role and budget | `GetActivity` returns `private_role_id` and `private_max_budget` together for a ready Session that advertised them. These are the worker’s preferences. Grants and reservations remain separate. | Lease expiry, detach, reattachment or a heartbeat that omits the pair |
| Console activity list | Peer delivery state, presence, control decisions and verified automatic Work IDs. Up to 100 handoffs per page | Host restart rebuilds from histories. Each page checks current access. |
| Signed review choice | Opt-in `TeamInputService` for one prepared direct message. Worker opens with attachment proof. A signed-in administrator chooses from a fixed list | Exclusive 30-second host deadline. Lease loss, route denial, control hold, mixed batch or missing `review_focus` grant |
| Eligible work list | Live role grant folded with Work histories. Pages contain up to 128 eligible offers in ascending task ID order. A private readiness flag matches the calling Session’s next request without returning its ID or content | Use `page_size` and resume after `next_after_task_id` with `after_task_id`. A fresh scan picks up changes behind the cursor |
| Channel directory | Channel summaries for one Project and Team, ordered by channel ID. Resume after `next_after_channel_id` with `after_channel_id` | Current members can see `unread_posts` at each channel revision, including after archive. An omitted count is unknown. Known channel IDs remain readable by direct request |
| Channel succession | `ReadChannel.successor_channel_id` identifies the next channel in the same Team after rotation. An ordinary archive has no link. | Authorized readers can discover the ID before joining. Each channel retains its own membership, read positions, posts and request IDs. |
| Channel recovery | `ReadChannel.recovery_available` is true after the host replays a full original history and its recovery events. The logical revision is 4,096 plus the recovery event count. | Each reader can mark the final unread post once and leave once. Only an administrator can archive or rotate an open channel. No recovery event can join a reader, add a post or change a successor. |
| Claim capacity reservations | Active claims across Work histories after host start | An incomplete scan blocks claims and renewals. Direct reads, completion and cancellation still work |
| Connect and NATS RPC | Transport only | Connection loss. Retry with the original request ID after reading current revision. |

Presence never authorizes a send, claim or membership change. A Peer
receipt records inbox delivery. An ACP turn records Session work.
Neither completes a Work task or Job step. A signed review choice never
grants tools, changes tool approval or authorizes delivery.

## Read older handoffs

Call `GetActivity` without `before_handoff_id` for the newest page. The
host sorts by `timestamp_ms` descending and breaks ties by `handoff_id`
descending. If more rows exist, pass the returned `next_before_handoff_id`
as `before_handoff_id` on the next request. The cursor identifies the last
row on the previous page and excludes that row from the next page.

Each request reads current delivery states and live Agent presence. A
cursor grants no access. If the cursor is unknown or either participant
is no longer visible, the host returns `not_found`. Restart from the newest
page. A verified review or revision link appears only when the related
handoffs are on the same page.

## Inspect a completed review cycle

`GetReviewCycle` accepts a Project ID, Team ID and `review_handoff_id`.
Use the role request ID from `team-peer review-cycle`. The signed Project
administrator receives six acknowledged handoffs in causal order, even
when the messages span activity pages.

The host checks each request against its reply and both Session bindings.
The reviewer must be a different Agent from the lead and implementer.
The standing Work offer must pin the reviewer, and the completed Work
result must identify the feedback that led to the revision. The revision
must return to the original implementer Session.

An incomplete cycle, an unrelated ID or a participant who is no longer
visible produces `not_found` without partial results. The response omits
message bodies, Session IDs, vault references and idempotency keys.

## Review a pending delivery

A Project administrator can use `ControlHandoff` to manage pending
delivery or retire an exhausted direct message. Each command needs the latest revision, a
request ID and a reason. The host obtains the actor from the signed
identity. For a retry, reuse all fields and the same identity.

| Action | Current delivery | Result |
| --- | --- | --- |
| `pause` | Accepted or queued | Paused |
| `resume` | Paused | Return to accepted or queued |
| `request_review` | Accepted, queued or paused | Awaiting review |
| `approve_delivery` | Awaiting review | A different Project administrator releases the hold |
| `cancel` | Accepted, queued, paused or awaiting review | Cancelled permanently |
| `approve_turn_2` | `turn_retry_ready` with one reservation | Authorize only the second reservation |
| `approve_turn_3` | `turn_retry_ready` with two reservations | Authorize only the third reservation |
| `retire` | `retirement_ready` after explicit detach and exhaustion | `retired`, with no application acknowledgment |

Retirement commits the administrator, reason, request ID and next control
revision in one `PeerBatchRetired` event on the recipient stream.
`GetHandoffHistory` includes this terminal decision on the same 20-item
pages as earlier controls. A retry must match the original actor, reason,
request ID and expected revision. The original sender receives
`MESSAGE_STATUS_CANCELLED`. The operator can distinguish retirement
from cancellation in Team activity. No further prompt, acknowledgment
or reply is admitted for the retired message.

While the status is `awaiting_review`, ordinary resume cannot release
the message. The host skips delivery, blocks new private offers, withholds
preparation and refuses a private claim. Requesting review on a paused
message replaces that pause. Approval restores the underlying delivery
stage. Authorization, route checks, expiry and any connector wait still
apply. Neither administrator receives the message body through review.
Approval grants no tool permissions and leaves existing Work unchanged.

## Answer a Session review choice

Opt-in `TeamInputService` is independent from `ControlHandoff` and from
Peer heartbeat wait conditions. Enable it with `--session-input` on the
Team host. The Console displays **Review choice** only when the host
reports `session_input_enabled` and the page has a candidate. See
[Answer a signed review choice](../how-to/serve-team-rosters.md#answer-a-signed-review-choice).

| Actor | Methods | Proof |
| --- | --- | --- |
| Authenticated worker | `RequestSessionInput`, `GetSessionInput` | Live Peer attachment for a batch containing only the direct message. Never answers. |
| Signed Project administrator with a live `TEAM_INPUT_GRANTS` `review_focus` record | `GetSessionInput`, `AnswerSessionInput` | Person principal plus exact Project, Team and Agent grant. No attachment fields. |

Requests carry no free text, Session IDs, grant payloads, actor IDs,
message content or tool authority. The host question is fixed. Decisions
are `correctness`, `security`, `performance` or `decline`. Exact retries
reuse the request ID, expected revision and decision. Before returning
a focus to the worker, the host rechecks the answering person's Project
membership and grant. A focus expires even if the person already answered.
The original decision remains in the event stream. Answering never grants
tools or delivery.

An authenticated detach withdraws a pending request. A signed administrator
with current access can read `withdrawn` while the same reservation and
single-message batch remain prepared. The host rechecks membership, grants,
route and control state on each read. After detach it returns no prior
choice and accepts no answer. Lease expiry alone cannot establish withdrawal.

With `--review-on-demand`, the worker includes a fresh
`_meta["trogonai/reviewNonce"]` on each ACP prompt. The Agent can call
`elicitation/create` once for that Session with the message
`Choose a review focus`. Supply only that nonce in the request metadata.
Use a form with one required string field named `focus` and the ordered
enum `correctness`, `security`, `performance`. Omit titles, descriptions,
defaults and tool call IDs. Allow more than 30 seconds for the ACP reply.

The worker compares the decoded form to its fixed template before
opening a Team request. A wrong Session, stale nonce, different form or
second request returns method not found. An accepted response contains
only `focus`. Ending the prompt closes the window. The worker never
forwards Agent-provided form text to the Console.

For ACP tool permissions, the worker selects only a `RejectOnce` option
whose ID is nonblank and unique. It cancels the request if that ID is
ambiguous, if no such rejection is offered or if the Session differs.

## Outage and restore

Replace one Team host against the same JetStream account and vault key.
Stop the previous host first. This deployment serializes batch
preparation with operator decisions inside that process. Concurrent
active hosts for one account are unsupported without a shared ordering
boundary.

Restore both subjects in the protected channel stream together. Under
`<hex-tenant>.teams.v1.channel.`, ordinary events use
`<hex-project>.<hex-team>.<hex-channel>.events`. Recovery events use
`r<hex-project>.<hex-team>.<hex-channel>.events`. The host needs read
and append permissions for both. Recovery starts only after exactly
4,096 original events and uses strictly later JetStream sequences.
The original history stays unchanged. Upgrade all replacement hosts
before enabling recovery. An older host can miss a departure and
disclose posts to a former reader.

| After restore | Expected |
| --- | --- |
| Membership, routes, channels, reader cursors, work offers, claims, fencing tokens, jobs, control decisions | Same revisions from JetStream |
| Pending private deliveries not yet prepared | Pauses and review requests survive replacement. Active requests can resume delivery |
| Prepared private batch | Replacement connector can receive the same content. The old attachment cannot acknowledge it |
| Sealed sender turn with a pending reply | A [replacement connector](../how-to/serve-team-rosters.md#recover-a-reply-after-losing-the-sender-connector) can acknowledge the matching reply while the original claim and independent approvals remain live. For [exclusive assignments](../how-to/serve-team-rosters.md#approve-both-sides-of-a-managed-handoff), the owner must also retain both write revisions and keep the supervisor running. |
| Session review input | Terminal answers and request IDs survive when the input histories remain. Live grants in `TEAM_INPUT_GRANTS` are rechecked. A pending request still needs the same single-message batch and attachment proof |
| Encrypted bodies | Readable only with the original vault key |
| Online presence | Only unexpired attachment leases count. After expiry the connector must attach again |
| Role and Session bindings | Restore `TEAM_ROLE_ASSIGNMENTS` and `TEAM_SESSIONS`. Version 2 and 3 bindings also require the referenced revisions in `TEAM_SESSION_ASSIGNMENTS`. The host rechecks expiry, membership, placement and lifecycle |
| Independent role approval | Restore the protected `TEAM_ROLE_POLICY_<hex tenant>` event stream and retain `--require-role-policy` on the host. A snapshot alone cannot authorize Work. Each Agent revision permits up to 16,384 policy events per Team. |

If a write times out, read the owned resource before retrying. An
accepted Team creation returns `ALREADY_EXISTS` on exact retry. An edit with a
stale revision returns `ABORTED` when admission still succeeds. Never
advance the caller's revision automatically. After a crash between an
external effect and reply acceptance, the worker may repeat the effect;
protect tools with their own idempotency.

## Current limits

| Limit | Value |
| --- | --- |
| Membership history | Creation consumes revision 1. Up to 16,384 edits can add or remove members. After that, only removals are valid. Readers replay up to 32,769 events and reject a later addition or excess history. |
| Work and job history | 16,384 events. Further writes fail, including cancellation |
| Peer, original channel, route and handoff-control history | 4,096 events |
| Channel recovery history | 8,192 events on a separate subject in the same protected stream |
| Session review input history | 2 events per request. Further writes fail |
| Session review choice window | Exclusive 30-second host deadline from acceptance. The domain allows up to 300 seconds |
| Session review choices | Choose `correctness`, `security`, `performance`, or `decline`. No free text. Fixed question "Which review should run next?" |
| Session review eligibility | One prepared direct message with a reserved turn, live attachment, active control status and direct route. Role, reply and mixed batches are refused |
| Retained Peer histories per host | 128 |
| Private sends per Peer | 10 accepted messages per rolling minute. Up to 16 unsettled messages or 32,768 bytes |
| Pending private inbox per Peer | 64 messages or 131,072 bytes. Prepared batches still count until acknowledged |
| Peer reconciliation | Every two seconds, up to 16 unsettled messages per sender per pass. A slow pass skips missed ticks |
| Automatic Work recovery | Up to 16 retained private role requests per sender per pass, including settled deliveries. Three claims per policy-issued task |
| Unread channel posts | `ReadChannel` defaults to 32 posts, with a maximum of 128 and a 512 KiB post budget. `after_revision` excludes posts through that revision. The latest join and saved cursor still apply. Only `AdvanceReaderCursor` marks posts read. |
| Channel discovery per Team | 4,096 channel IDs. Set `page_size` from 1 to 128. Unpaged requests fail above 128 channels |
| Work discovery scan | 4,096 retained tasks including completed work. A worker scans up to 32 pages of 128 matching offers |
| Claim-next candidates per scan | 8 |
| Private or channel post size | 2,048 UTF-8 bytes |
| Work or job opaque IDs and evidence refs | 128 bytes, no control characters or surrounding whitespace |
| Job plan | 64 steps and panels combined. 128 reviewer slots across panels |
| Claim lease | At most one hour, bounded by the role grant and any shared Work policy deadline |
| Activity page | 100 handoffs. Operator decision pages of 20 |
| Storage budget | Per resource `--max-bytes`. Full streams reject new writes and keep retained history |

When an inbox fills, the sender can see `accepted` while the recipient
has no copy yet. The host keeps trying other recipients, including those
with messages from the same sender. After an acknowledgment frees space,
the next pass can record the deferred message in the inbox. A replacement
host recovers the same message ID from the sender’s history. Use the
original key to check status. Sending with a new key creates another request.

## Deployment requirements

Run one active Team host per tenant account. Configure an external
hierarchy publisher, separate worker and host broker grants, and a
durable vault key in the tenant secret manager. The Project membership
service and Agent registry remain separate authorities.

Opt-in Session review input requires `--managed-peers --session-input`.
Provision `TEAM_INPUT_GRANTS` separately from role and Session buckets.
Worker credentials may publish `RequestSessionInput` and
`GetSessionInput` on the input service. The worker cannot publish
`AnswerSessionInput`. Signed-in Console administrators use `GetSessionInput` and `AnswerSessionInput` only. The packaged
`team-peer run` worker waits when both `--review-project` and
`--review-team` are set. Answering a choice never grants tools or changes
approval requirements. Concurrent active hosts for one account remain
unsupported without a shared ordering boundary.

A Work response to an Agent carries the acting Agent ID resolved from
the Session. Workers compare that ID with the claim holder. Operator
responses omit the acting Agent ID. A broker caller ID can change
between Sessions without changing the Agent’s claim capacity.

For a signed administrator, `GetRoleGrant` reports `reserved_claim_budget`
and `reservations_observed_at_ms` together. The host sums unexpired claims
for this Agent across all roles and Sessions in this Team. The timestamp
is the expiry cutoff at the start of the scan. Claims can change during
the read. A reduction can leave the total above the current capacity.

Zero means the scan found no active reservations. The host allows
one observation scan at a time, with a five-second deadline. If the host
is already scanning, Work history is unavailable, or the scan exceeds
4,096 tasks or its deadline, the host omits both fields.
The total measures claim reservations only. It cannot authorize a claim
or measure provider charges.

For recorded provider charges, the Session reader can call
`SessionRuntime::inspect_spend` with its authenticated principal, the
Session key and the independently approved plan digest. The reader needs
live source and plan access. A Team role grant alone cannot read charges.
If the Session is absent, the digest differs or the head changes during
the read, the caller receives no observation.

At the returned stream position, `totals_micros` groups the recorded
amounts by currency. The first matching completion or failure for each
assistant message contributes at most once. A reported zero keeps its
currency in the map. Missing prices, partial readings and starts without
a matching outcome have separate counts. Anomalies count distinct
message IDs with conflicting or unbound outcomes. Check these counts
before treating a subtotal as the full cost. A later observation for
the same Session replaces the earlier one.

For a handoff, `SessionRuntime::inspect_spend_pair` returns separate
observations in sender and recipient order. The caller must first verify
that the two Sessions belong to the handoff and account. Supply each
Session's runtime, key and approved plan digest. The same principal needs
source and plan access to both Sessions. Revoking either side during
the read prevents release of both results. The two positions can advance
independently. Reconcile each Session once, even when it participates in
several handoffs. These amounts cover the entire Session and can include
other work. The signed Team Console does not yet expose these readings.

With shared limits enabled, the same read can include `work_usage`.
The host checks handoff access before and after inspecting private
delegations. It returns counts only, without Session IDs, routing details
or message contents. The selected Agent and Team reservation totals come
from one Work scan. Delegation counts can change while the host reads
the queue and outboxes. All reads share the five-second observation
deadline.

| Fields in `work_usage` | What to compare |
| --- | --- |
| `reserved_units`, `unit_limit` | Active units across the Team |
| `active_claims`, `claim_limit` | Active claims across the Team |
| `completed_units`, `cumulative_limit` | Add completed and reserved units before comparing with the limit |
| `outstanding_delegations`, `delegation_limit` | Private role requests from this Agent across its authorized Sessions |
| `outstanding_direct_messages`, `direct_message_limit` | Unsettled direct sends from this Agent across authorized Sessions. Both fields are absent unless the host can observe and enforce [direct message limits](#direct-message-limits). |
| `active_handoffs`, `active_handoff_limit` | Pending messages with a reserved automatic turn for this Agent. Both fields are absent unless the host can observe and enforce [active handoff limits](#active-handoff-limits). |
| `policy_revision`, `expires_at_ms` | The observed Team policy revision and exclusive deadline, independent of the Agent grant |

A zero ceiling blocks new admissions for that resource. Usage can exceed
a reduced ceiling. If the policy or delegation count cannot be verified,
the host omits `work_usage` and keeps any verified Agent reservation
total. An absent observation never indicates spare capacity. Each new
request still goes through admission.

### Shared Work accounting

With [shared limits](../how-to/serve-team-rosters.md#set-shared-work-limits-for-a-team)
enabled, the host reads a version 1, 2 or 3 policy at
`<hex project>.<hex team>` in `TEAM_WORK_LIMITS`. Each segment is
lowercase hexadecimal of the UTF-8 ID. The record must match the tenant,
Project and Team. The exclusive `expires_at` deadline bounds new and
renewed leases alongside the Agent grant and the one-hour lease limit.

| Ceiling | Usage across all Agents in this Team |
| --- | --- |
| `team_claims` | Number of unexpired claims |
| `team_units` | Sum of the budgets of those claims |
| `cumulative_units` | Active units plus the final claimed budget of each completed task |

A claim needs a positive budget and a free slot. It must fit the remaining Agent capacity and
both Team unit ceilings. Discovery checks the full offer before paging.
Private role selection checks the requested budget. Neither selection
nor an offer reserves units. Ordinary and private claims both recheck
capacity under the host's admission lock.

Renewal keeps the reservation and can extend the lease at the ceiling.
A reduction below usage blocks renewals and new claims. Completion
moves the final claim's units from active to completed exactly once.
Cancelled claims and expired attempts contribute zero. Reassignment
charges only the final holder's claim. The host rebuilds these totals
from retained Work events, including work completed before the policy
was enabled. Policy replacement, expiry and host restart never reset
the total. These units do not track provider charges, Session turns or
message counts.

### Private role delegation limits

With shared limits enabled, `delegations_per_agent` bounds outstanding
private role requests from each sender Agent in the Team. The host counts
unsettled role messages across currently authorized Sessions, including
offline Sessions, and pending requests awaiting assignment. A request
present in both histories counts once. A settled outbox entry takes
precedence over a pending record left by an interrupted dispatch.

At the ceiling a new immediate or queued request returns
`RESOURCE_EXHAUSTED`. Exact retries can still recover their receipts.
The slot reopens when sender settlement is recorded or the queue records
expiry. A queued request that becomes an accepted message keeps its slot
until settlement. Direct messages, replies and Work completion use
separate rules. A failed scan of the retained directory or Project queue
blocks new delegations.

### Direct message limits

Version 2 of the protected Work policy adds a required
`direct_messages_per_agent` ceiling. Version 1 has no such field.
The host applies this ceiling only with `--team-direct-limits`. In that
mode, a missing, unreadable, expired or version 1 policy blocks new direct
messages. A disabled direct limit leaves the existing Peer checks in place.

The host counts unsettled named sends across the sender Agent's currently
authorized Sessions in this Team, including offline Sessions and Sessions
hidden by the current routing policy. A full allowance returns
`RESOURCE_EXHAUSTED`. Recording sender settlement releases a slot. A restart
rebuilds the count from retained outboxes.

Exact retries and canonical managed replies can proceed even when the
Work policy is unavailable. They still require live Peer authority and
retained history. The sender Decider handles existing keys and
checks the original request terms. The canonical `managed-reply-<message-id>`
response to a prepared message can return even when the sender has no
slots left. The reply must pass the original parent, recipient, attachment
and control checks. A custom reply key uses an ordinary direct slot.
Private role sends use their own delegation allowance.

On a single active host, direct sends share the admission lock with Work
claims and private role selection through the sender append. A slow claim
can delay a reply or retry.

### Active handoff limits

Version 3 adds `active_handoffs_per_agent` to the version 2 policy. On
a host with `--team-handoff-limits`, every automatic reservation requires
a live version 3 policy. The direct message flag is independent.
A missing, expired, malformed or older policy blocks new reservations
and retries. If the policy store is unavailable, the host fails the
reservation without spending an attempt. Run a single active host.
It holds the same admission lock used for claims and sends through
the reservation append. Separate hosts do not share this lock.

A recipient Agent uses one slot per pending message with at least one
`PeerTurnReserved` receipt. This includes replies and private assignments.
Preparing a batch alone consumes no slot. Each attempt still spends one
of the message's three attempts. A retry for that exact message in the
same Session can reuse its slot at a positive ceiling. At zero, even
a retry cannot reserve a turn.

The host counts all currently authorized Sessions in the Team, including
offline Sessions and those hidden by the routing policy. Restart, worker
loss, attachment replacement and a wait for human input preserve the
slot. Acknowledgment or administrative retirement releases it. A reduced
ceiling leaves existing work intact.

A full Agent returns `RESOURCE_EXHAUSTED` before the Peer Decider spends
an attempt. For that specific refusal, a running worker keeps its
heartbeat and polls for the pending singleton without spending its
local turn budget. A claimed worker checks the lease and fencing token
again before retrying. Exhausted message attempts and unconfirmed
reservations stop the worker.

This limit measures distinct pending handoffs. It cannot count simultaneous provider calls
from duplicate workers on one handoff or measure their cost.

### Retry approval for automatic turns

With `--managed-peers --require-turn-retry-approval`, the first reservation
needs no retry approval. The host pins each reservation to the exact
attempt authorized by the protected handoff control history. The Peer
Decider checks the next attempt against that number on the recipient
stream. Two workers racing for one authorization cannot both reserve it.
A lost receipt consumes the attempt if the append committed. Reconnecting,
replacing the attachment or waiting for its lease to expire grants no retry.

The signed activity view reports `turn_reserved` while a prepared turn
has an uncertain outcome. The host offers `turn_retry_ready` only after
explicit detachment, with a pending singleton, no committed reply and
attempts remaining. A signed Project administrator's decision records
the actor, reason, request ID and revision. It yields
`turn_retry_approved` until the next reservation. A repeated decision
with identical fields returns current activity without advancing the
authorization. The host only authorizes the next attempt after the recorded count.
On upgrade, a message with two existing reservations needs approval for
turn three even if turn two predates this control.

The flag covers requests, replies and private assignments. All other
admission checks still apply. Keep the flag enabled across host restarts.
A host without it uses the original three-attempt policy. No approval
cancels a running provider call, proves its outcome or grants tool access.
See [Recover an uncertain turn](../how-to/serve-team-rosters.md#recover-an-uncertain-turn).

### Private role selection

For a role-addressed private send, `SendRequest.private_role` replaces
`recipient_peer_id`. Replies always use a named recipient. A ready worker
advertises one role and a positive budget in its heartbeat. A missing
pair clears the advertisement. Only the Team host uses these fields for
selection. They stay out of the public roster.

The host considers other Agents in the same collaboration in ascending
Peer ID order. It checks the live route, attachment, role revision, up to
16 required capabilities, free claim capacity and pending deliveries.
The host checks for at least six remaining Peer events at selection
and again before acceptance. A worker needs room for intake, a busy
heartbeat, preparation, turn reservation, reply and acknowledgment.
After intake, a private claim needs five events. A prepared request needs
four, or two when the worker has already committed its managed reply.
The check reserves no space.
A heartbeat can change eligibility between discovery and a private claim.
Ordinary Work offers use a separate history.

The sender’s outbox records the selector and chosen Peer together.
An exact retry rechecks access to that Peer. A changed selector conflicts
with the original request ID. By default a new Work offer requires a
signed administrator command. The optional [standing policy](../how-to/serve-team-rosters.md#authorize-private-offers-in-advance)
can authorize the host to make that offer before delivery.

The host compares the original acceptance timestamp with both the policy
window and the current JetStream write timestamp. Keep the Team host and
broker clocks synchronized. A request that predates the current policy
write needs manual approval even if its terms still match. Rotating a
policy does not modify previously issued tasks or change the revision
recorded on their first event.

For an opt-in role send, `SendRequest.queue_for_seconds` sets a maximum
wait of 1 to 300 seconds when the first selection finds no worker.
`SendResponse.queued_until_ms` is a pending receipt. Only
`SendResponse.message` proves acceptance. The fields are mutually
exclusive. A queued request retains the sender Peer, Agent revision
and collaboration. The host checks the live attachment again before
sending. The accepted Peer outbox is authoritative if the host stops
between accepting a message and closing its queue entry.

`PeerService.Status` looks up the sender's original idempotency key.
The host verifies the live attachment and checks the sender's outbox
first. Only a confirmed miss permits a queue lookup scoped to the same
Project, Team, Peer, Agent revision and collaboration. A storage error
or a denied recipient read cannot fall back to queue history.

| Queue decision | `StatusResponse.status` | Other returned fields |
| --- | --- | --- |
| Awaiting a decision, even past the deadline | `MESSAGE_STATUS_UNRESOLVED` | `queued_until_ms`, `observed_at` |
| Expired before acceptance | `MESSAGE_STATUS_EXPIRED` | `queued_until_ms`, `observed_at` |
| Accepted in the Peer outbox | Current message delivery status | `message`, `observed_at`, optional `work_status` |

An expired message with a message ID reached acceptance before expiry.
An expired queue receipt has no message ID. The MCP `peer_status` tool
returns only the status, deadline and observation time for queue receipts.
See [Check an assignment after disconnecting](../how-to/serve-team-rosters.md#check-an-assignment-after-disconnecting).

For the original sender of a private role request, the host verifies the
offer's service identity, policy revision, original correlation and recipient
Agent, revision and Peer against the authorized route. It reads the Work
phase from the same validated history. Queue receipts, replies and manual
offers omit `work_status`, even if a manual task uses the derived task ID.

The protobuf and MCP values use the prefix `PRIVATE_WORK_STATUS_` with
`OFFERED`, `CLAIMED`, `LEASE_EXPIRED`, `COMPLETED`, `CANCELLED`,
`RETRIES_EXHAUSTED` or `DELIVERY_FAILED`.
The CLI prints the lowercase suffix. Lease expiry is an observation
that can change on reclaim. Completion requires the result correlation
to match the original message. The field carries no task ID, holder,
fencing token, evidence or reply content. Work completion and message
acknowledgment are independent.

A policy-issued private task allows the first claim and two reclaims.
Renewing a lease keeps its fencing token and consumes no extra attempt.
When the third lease expires, the host refuses another claim even before
the scheduler records `RETRIES_EXHAUSTED`. An expired request deadline or
an expired or unavailable delivery receipt can close unfinished Work with
`DELIVERY_FAILED`. A failed storage read leaves the decision pending.

The scheduler verifies the original service offer and Session binding,
then uses the current Work revision and any claim fence to record a
service cancellation. `GetWork` reports the terminal phase as `cancelled`.
Sender status and signed activity distinguish these two failure reasons
from an operator cancellation. Neither failure acknowledges a prepared
batch or undoes external operations. Manual offers keep their own lifecycle.

The tenant stream `PENDING_ROLE_<hex-tenant>` retains sealed references,
request terms and decisions. The host provisions the matching
`PENDING_ROLE_SNAPSHOTS_<hex-tenant>` bucket and replays the event stream
for authority. Each Project can retain 4,096 request keys, including
accepted and expired keys. An expired key cannot be reused.

Every two seconds the scheduler lists the retained keys and selects up
to 16 histories for replay. It resumes after the last selected key and
wraps around the sorted list. Once replay confirms acceptance or expiry,
the host skips that key before counting the 16 histories. Restarting the
host clears this in-memory record. The host rebuilds it from JetStream.
Skipping a key never deletes its history or frees a retained key.

If one history cannot be read, the scheduler reports the failure, keeps
the key eligible for retry and continues with the other selected keys.
If the Project listing fails or exceeds the limit, the scheduler skips
the entire queue for that tick. A request gets at most 150 attempts,
at least two seconds apart. Under load the deadline can pass before a
worker is selected. A pending receipt uses a delegation slot when shared limits apply.
It never reserves Work units or a worker.

Signed Project administrators can read the requested role, budget and
capabilities in `HandoffActivity.requested_work`. The host reads those terms
from the sender’s outbox. Named sends and replies omit them. The projection
excludes the private message, vault reference, Session identity and grant.
Only a separate Work offer sets the terms a worker can claim.

For an offer issued under a standing policy, `GetActivity` returns
`HandoffActivity.automatic_task_id` and `automatic_work_status` on the
original request. The status uses the CLI labels above. The host
checks the first private Work event for the service actor, policy revision
and handoff correlation. The recipient Agent, revision and Peer must match.
A manually assigned task with the same ID does not qualify. The link
remains after completion. Replies omit it.

Use the ID with `GetWork` to check the current claim and task status.
Delivery acknowledgment and Work completion are separate decisions.
If the host cannot verify Work history, refresh activity after recovery.
The handoff history and control operations do not require this lookup.

A signed `OfferPrivateWork` names a pending handoff through its correlation
ID and asserts the expected recipient Agent. The host resolves the exact
Peer and Agent revision from authorized Team history. A distinct event
records that binding. Hosts that cannot decode the event reject the history.
The binding survives claim expiry, restart, completion and cancellation.
An exact offer retry uses the recorded binding even after the message
leaves the pending list.

Discovery filters private tasks before pagination. The CLI and MCP list
responses include `private_only: true` for bound tasks. Use `team-peer run-role`
on the recipient Session for those tasks. MCP omits inbox readiness and
recipient identifiers from its list. Agent reads, claims,
renewals and completions require the same Peer and revision. Generic
`ClaimWork` cannot take a bound task. Existing `OfferWork` tasks remain
open to eligible workers even when their correlation matches a message ID.

`ListEligibleWorkRequest.worker_match` narrows the offers returned to a
worker. Omit it to list every eligible offer. Supply all three fields
when using it.

| Field | Effect |
| --- | --- |
| `role_id` | Match this exact role within the caller’s current grant |
| `maximum_budget` | Include offers whose full budget fits this positive limit |
| `private_ready` | Set to `true` to match the next active private request in this Session. Set to `false` to exclude offers reserved for private claims |

The host counts active reservations across the entire Team, checks
recipient pins and filters the results before selecting a page. The
cursor names the last matching offer returned when more matches exist.
Each page checks access again. A match never reserves capacity or
authorizes a claim.

A Peer heartbeat with condition `approval` or `input` suspends fresh
and cached presentation. An authorized live attachment receives
`CONTENT_AVAILABILITY_RETRY_UNAVAILABLE` without a batch or messages.
Intake can continue. A worker filtering for `private_ready` gets no
match, and a previously discovered offer cannot be claimed through
`ClaimPrivateWork`. An unfiltered list can still show the offer.
A heartbeat alone cannot open or answer a signed review choice.

The next heartbeat without either condition clears the wait. A new
attachment starts without a condition. The wait does not interrupt
an active turn, acknowledge a batch, extend a deadline or change a
claim. A busy worker without a wait condition can still prepare its
assignment. Operator pauses, signed review choices and tool authorization
remain independent.

A dedicated role worker calls `ClaimPrivateWork` with the offer revision,
Peer ID, connector ID and attachment generation. The host resolves the
Agent from the authenticated Session and compares the stored offer
correlation with the active request at the front of that Session’s inbox.
The worker cannot supply a different correlation or recipient. A generic
`ClaimWork` checks role eligibility without checking the inbox. Neither
operation transfers private content.
The [claimed worker](../how-to/serve-team-rosters.md#complete-a-role-claim-with-a-private-reply)
writes the reply, completes the task and acknowledges the assignment
separately. Retry the same claim after a lost reply. The worker checks
the committed reply ID before recovering a missing acknowledgment.

The local Checkout dashboard preview uses sample data. Use the hosted
Console to inspect the tenant's live histories.
