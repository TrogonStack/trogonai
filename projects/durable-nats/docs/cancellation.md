# Durable run cancellation

Status: engine capability `run.cancellation.v1`.

## Scope

Cancellation is a durable request with an observable outcome, not a second
meaning for `rejected_canceled`. One origin revision records the request,
settles the run through the normal settlement path, and fences new normal
child work. The worker observes the record at heartbeat and later reports
what happened to work it had already started.

The operations are NATS envelope kinds and run through the same origin CAS
pipeline as promise and task mutations. They are additive: callers that do
not send these kinds see no behavior change. The same operations are exposed
over Connect-RPC as `durable_nats.v1.CancelService/Request`, `/Get`, `/Ack`,
and `/Reconcile`, with messages in
`proto/durable_nats/v1/cancel.proto`.

The engine advertises `run.cancellation.v1` in `engine.info` capabilities. A
capability describes the responding instance only.

## Operations

All requests and responses use the normal envelope. `id` is the run id.

| Kind | Data | Result |
| --- | --- | --- |
| `cancel.request` | `id`, `cancelId`, `reason`, optional `requester` | `data.cancellation`, `data.promise`, `data.created` on NATS |
| `cancel.get` | `id` | `data.cancellation`, `data.promise` |
| `cancel.ack` | `id`, `pid`, `version`, `effect`, `cleanup` | `data.cancellation`, `data.promise` |
| `cancel.reconcile` | `id`, `outcome`, `evidence` | `data.cancellation`, `data.promise` |

`created` is present only on `cancel.request` responses. It is true when the
request wrote the record and false on a retry. The get, ack, and reconcile
response shapes do not have it.

`reason` is `{version, code, detail}`. This engine writes version 1. The
cancellation-owned limits are measured in UTF-8 bytes: `code` is 1 to 64,
`detail` is at most 1024, `requester` is at most 256, `cancelId` is 1 to 256,
and `effect.evidence` and reconcile `evidence` are at most 2048. These strings
reject null bytes. The run id and ack pid use the validation of
`promise.create` and `task.acquire`, which have no tighter length cap.

`effect.certainty` is one of `none`, `completed`, or `unknown`. `cleanup.outcome`
is one of `completed`, `failed`, `skipped`, or `timed_out`.
`outcome` on reconcile is one of `no_effect`, `effect_kept`, or
`effect_reverted`.

## Record schema

One record exists per run id. Child records use the same shape and reference
the root cancel through `rootId` and `rootCancelId`.

| Field | Meaning |
| --- | --- |
| `id` | Run id this record cancels or reports. |
| `cancelId` | Caller-supplied cancel operation id. Child records reuse the root cancel id. |
| `rootId` | Root run of the propagation tree. Equal to `id` for a root cancel. |
| `rootCancelId` | The root's caller-supplied cancel id. |
| `stage` | `accepted`, `worker_observed`, `acknowledged`, or `reconciled`. |
| `winner` | `canceled` or `completed_before_cancel`. |
| `reason` | Versioned envelope: `version`, `code`, `detail`, optional `requester`, `requesterAuthenticated`, `requestedAt`. |
| `lease` | `{pid, version}` recorded when the task was acquired at the cancel commit, otherwise null. |
| `worker` | `{pid, version, effect, cleanup, acknowledgedAt}` after acknowledgement, otherwise null. |
| `effect` | `{certainty, evidence}` for the best known effect outcome. |
| `children` | Bounded summary of normal journal children: `id`, `state`, `canceled`, `cancelId`, `stage`. |
| `detached` | Bounded summary of detached journal children: `id`, `state`. |
| `childrenTruncated` | True when the child summary reached its 256-entry bound. Propagation is not truncated. |
| `detachedTruncated` | True when the detached summary reached its 256-entry bound. |
| `acceptedAt` | Engine time of the committing cancel. |
| `workerObservedAt` | Engine time the recorded lease holder's heartbeat first observed the record. |
| `acknowledgedAt` | Engine time of the first acknowledgement. |
| `reconciledAt` | Engine time of the first reconciliation. |
| `reconciliation` | `{outcome, evidence, reconciledAt}` after reconciliation. |
| `rootState` | The run's promise state after cancellation, or the retained state when completion won. |
| `settledAt` | The run's settlement instant, when settled. |
| `intentDigest` | SHA-256 of the canonical cancel intent: run id, cancel id, reason version, code, detail, and requester. |
| `ackDigest` | Idempotency digest for the acknowledgement body. Present after the first acknowledgement. |
| `reconcileDigest` | Idempotency digest for the reconciliation body. Present after the first reconciliation. |

Both digests are public record fields on NATS and Connect-RPC. They are
optional and absent until their operation commits.

## Stages and winner

A cancel that commits while the run is pending records `winner: canceled`,
settles the promise as `rejected_canceled`, fulfills the same-ID task, removes
its lease, purges its timers, and wakes awaiters. The settlement uses the
existing settlement path, so all existing settlement side effects apply.

A completion that commits first wins. Cancel then records
`winner: completed_before_cancel` with the retained `rootState` and
`settledAt` and changes no state.

Stages are observable separately from the promise state:

| Stage | Meaning |
| --- | --- |
| `accepted` | The record and settlement are durable. For a pending run, new normal child work is fenced. |
| `worker_observed` | A heartbeat item named the run and came from the recorded lease holder. |
| `acknowledged` | The recorded lease holder reported cleanup and effect evidence. |
| `reconciled` | A caller recorded the external-effect outcome. |

An acknowledgement or reconciliation never moves the stage backward. An
acknowledgement that arrives after reconciliation is retained without
changing the `reconciled` stage or the reconciled effect.

A heartbeat response carries a cancellation notice only for runs whose
cancellation won. A `completed_before_cancel` record produces no notice.

### Never acquired runs

A run that was never acquired has no lease holder. Its stage remains
`accepted`, its effect certainty is `none`, and no worker can acknowledge it:
`cancel.ack` returns 409 `not_acquired`. Reconciliation is still allowed and
can move the record to `reconciled`, for example with `no_effect`. This is the
honest boundary: no worker existed that could have started an effect.

## Retries and conflicts

Cancel identity is `(run id, cancelId)`, not the transport correlation id.
The first record for a run is authoritative.

| Retry | Result |
| --- | --- |
| Same `cancelId`, same reason and requester | 200 with the retained record and `created: false`. |
| Same `cancelId`, different reason or requester | 409 `cancel_id_conflict` with the first record. |
| Different `cancelId`, any reason | 200 with the first record unchanged and `created: false`. |
| Same ack body from the recorded lease holder | 200 with the retained record. |
| Different ack body | 409 `ack_conflict` with the first acknowledgement. |
| Same reconcile body | 200 with the retained record. |
| Different reconcile body | 409 `reconcile_conflict` with the first reconciliation. |

Two callers with different cancel ids therefore converge on one record and
one reason. The intent digest excludes `requestedAt`, so a retry after a lost
reply does not conflict with itself.

## Propagation

The engine finds children only by an explicit `workflow:parent` tag. A child
without that tag is outside the cancellation tree. Internal version and
in-flight markers and external waits are excluded. A child is detached when
its `workflow:scope` tag is `global`, or when its journal id uses a detached
form:

- normal child: `<parent>.<seq>` or `<parent>/<seq>`
- detached child: `<parent>.d<seq>` or `<parent>/d<seq>`

For every pending normal child, propagation writes a child cancellation
record that references the root cancel, settles the child through the same
settlement path, and recurses. A settled normal child is reported but not
rewritten, and traversal continues through it. Pending normal descendants are
still canceled, and detached descendants are still reported. Each run is
visited once, so parent tags that loop back to an earlier run end the walk
there instead of repeating it.

Detached children are independent. They are listed in `detached` with their
current state and are not settled or fenced. External waits carry no parent
tag, so they are independent and are not children. A scheduled occurrence is
its own root and is independent of its schedule and later occurrences.

The child and detached summaries are bounded to 256 entries each. The flags
`childrenTruncated` and `detachedTruncated` report a truncated view; the
propagation walk itself still visits every pending normal child.

## Late-write fence

`promise.create` and `task.create` refuse a new child when:

1. its `workflow:parent` tag names a run whose cancellation won
   (`winner: canceled`), and
2. it is not detached by `workflow:scope = "global"` or the detached journal
   form.

The same fence applies to in-flight and version markers whose owner run has a
winning cancellation, even when the marker has no parent tag.

An existing promise or task takes its idempotent return path before this
fence, so retrying an identical create after the parent was canceled returns
the retained record.

A `completed_before_cancel` record fences nothing. The parent settled on its
own, so its children follow the ordinary rules for a settled parent.

The refusal is 409 with `data.code: parent_canceled`. No promise, task, outbox
entry, or execute intent is written. This includes marker and version creates,
which are durable work even though they are not normal run children.

Detached creates are not fenced. Leased writes from a late worker, such as
`task.fulfill`, `task.suspend`, and `task.fence`, already fail because
settlement fulfilled the task and removed its lease. Ordinary settlement of
an already existing child remains first-write-wins.

## Effect evidence

At the cancel commit, the engine scans for pending in-flight markers
(`<owner>/inflight/<n>` or `<owner>.inflight.<n>` with
`workflow:marker: inflight`) under the run and its normal descendants in the
parent-tag tree. Markers under detached or parentless children do not affect
the run's effect certainty. When one exists, effect certainty starts as
`unknown`.

A worker acknowledgement replaces that value with its reported `effect`.
A reconciliation replaces it again and stays authoritative: an
acknowledgement that arrives later is retained but does not change `effect`.
The reconciled certainty follows the outcome:

| Reconcile outcome | Effect certainty |
| --- | --- |
| `no_effect` | `none` |
| `effect_kept` | `completed` |
| `effect_reverted` | `completed` |

`effect_reverted` means an effect happened and was undone, so certainty is
`completed`, not `none`. The reconciliation evidence is retained alongside
the worker acknowledgement.

`run.inspect` includes the cancellation record. For a run whose cancellation
won and is not yet reconciled, it rescans pending in-flight markers live
instead of relying only on the stored certainty. After a reconciliation, a
marker that stays pending no longer reopens the effect question. When effect certainty is `unknown`, inspection reports
`reason.kind: interrupted`, `reason.action: reconcile_effect`, and
`reason.authority: unknown` instead of calling the terminal state
authoritative. A `completed_before_cancel` record does not apply this
cancellation interpretation, so the retained completed outcome stays visible.
This is deliberate: a canceled promise does not prove that an external effect
did not happen.

## Protected origins

The cancel reason `code` and `detail`, `requester`, the acknowledgement
`effect.evidence`, and reconcile `evidence` are clear operator metadata in
every origin. The engine stores them in the cancellation record and returns
them from `cancel.get` and `run.inspect` without decryption, so an SDK does
not refuse `cancel.request`, `cancel.ack`, or `cancel.reconcile` in a
[protected origin](payload-protection.md). Applications must not put
application data in these fields.

## Retention

Cancellation records and their acknowledgement and reconciliation evidence
live in origin state for the root record lifetime. There is no cancellation
receipt expiry and no separate cleanup pass. Origin removal and deployment
KV retention remain the outer boundary, exactly as for promises and tasks.
Unresolved effect evidence is never silently discarded.

[Settled run retention](settled-run-retention.md) leaves a run alone when any
promise in its family has a cancellation or compensation record. Those runs
stay in origin state with their records, and the retention window never evicts
them.

## Authority

Every request goes to one broker subject, `workflow.requests.<origin>`, and
the engine has no authenticated principal yet. A per-kind cancel permission
therefore cannot be enforced in this slice. `requester` is caller-supplied
and the record marks it with `requesterAuthenticated: false`.

Cancel grants nothing beyond what `promise.settle` with `rejected_canceled`
already allows. Read-back has the same boundary. Principal binding, origin
binding, and cancel-specific permissions arrive with the authenticated
identity work.

## HTTP status mapping

NATS returns `head.status`. Connect maps the same engine status to an HTTP
status and Connect error code, with the message form
`<kind> failed: <code>: <detail>`.

| Engine status | Connect code | Cancel refusals |
| --- | --- | --- |
| 400 | `invalid_argument` | `unsupported_reason_version`, malformed input |
| 404 | `not_found` | `not_found` for a missing run or cancellation record |
| 409 | `already_exists` | `cancel_id_conflict`, `not_acquired`, `lease_holder_mismatch`, `ack_conflict`, `reconcile_conflict`, `parent_canceled` |

A successful `cancel.request`, `cancel.get`, `cancel.ack`, or
`cancel.reconcile` returns both the cancellation record and the current root
promise. The caller uses `winner`, `stage`, `effect`, and the root state
together; status alone is not an effect guarantee.
