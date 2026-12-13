# Durable run cancellation

Cancellation is an additive control operation. The engine records one
cancellation intent for a run, settles the run when the cancellation wins,
and lets the worker that held the lease report what happened to work it had
already started.

## Cancel a run

Use the cancellation namespace on a connected client. The reason `code` is
required. `detail`, `requester`, and `cancelId` are optional.

```ts
const result = await client.cancellations.cancel("order-42", {
  code: "customer_request",
  detail: "customer asked to stop the order",
  requester: "support-console",
  cancelId: "cancel-order-42-1",
});

if (result.created) {
  // This call wrote the record.
} else {
  // The run already had a cancellation record; this is the retained one.
}
```

`client.cancel(id, options)` and `client.workflows.cancel(id, options)` are
equivalent shortcuts. `client.cancellations.get(id)` and
`client.getCancellation(id)` read the record and root promise.
`client.cancellations.reconcile(id, options)` and
`client.reconcileCancellation(id, options)` record external-effect
reconciliation.

The SDK always writes reason version 1. When `cancelId` is omitted, the SDK
generates one identity per call and reuses it for every transport retry of
that call. Retries never create a second intent. The local in-memory backend
does not implement cancellation: `Client.local()` raises
`LocalUnsupportedOperationError` for these operations.

Cancellation and reconciliation are also available in a protected origin.
The reason code, requester, detail, evidence, worker acknowledgement, and
reconciliation evidence are clear operator metadata in every origin, so they
are not sealed as application payloads. Applications must not put application
data in evidence.

## Read the outcome

The result contains `cancellation` (also available as `record`) and the root
`promise`. Use them together; a status code alone is not an effect guarantee.

| Field | Meaning |
| --- | --- |
| `winner` | `canceled` means cancellation committed first. `completed_before_cancel` means completion won and the run state is unchanged. |
| `stage` | `accepted` means the record and settlement are durable. `worker_observed` means the lease holder's heartbeat named the run. `acknowledged` means the worker reported cleanup and effect evidence. `reconciled` means the caller recorded the external-effect outcome. |
| `effect` | Best known effect outcome: `none`, `completed`, or `unknown`, with optional evidence. |
| `lease` | The pid and lease version recorded when the run was acquired at the cancel commit, or absent for a run that was never acquired. |
| `worker` | The cleanup outcome and effect evidence from the lease holder's acknowledgement. |
| `children`, `detached` | Bounded summaries of normal and detached journal children. |

A never-acquired run stays at `accepted` with effect certainty `none` and
cannot be acknowledged by a worker. Reconciliation is still allowed.

A cancellation that wins settles the root promise as `rejected_canceled`.
A completion that commits first keeps its retained state. An acknowledgement
or reconciliation never moves a stage backward.

## Reconcile external effects

Reconciliation records what the caller knows about effects outside the
engine:

```ts
await client.cancellations.reconcile("order-42", {
  outcome: "no_effect",
  evidence: "payment provider has no charge for order-42",
});
```

`no_effect` maps to effect certainty `none`. `effect_kept` and
`effect_reverted` map to `completed`, because the effect happened in both
cases. A different reconcile body after the first one raises
`ReconcileConflictError` carrying the retained record.

A canceled promise does not prove an external effect did not happen. When
the effect is `unknown`, inspect the provider or another external authority
and record the result with reconciliation.

## Observe cancellation in a handler

The worker observes a winning cancellation from its heartbeat. A
`parent_canceled` refusal on a child or marker create made by a running
handler counts as the same observation. The context then exposes:

- `ctx.cancelled`, a read-only boolean;
- `ctx.signal`, an `AbortSignal` aborted at the same point;
- `ctx.cancellationRecord`, the observed notice or record when available.

The next durable context operation (`step`, `beginStep`, `rpc`, `sleep`,
`external`, `detached`, `waitFor`, `race`, signal calls, `version`, `now`,
`random`, `uuid`, or `with`) throws `RunCanceledError` before writing to the
engine. A handler may catch that error, but it cannot start new durable work
for the canceled run.

```ts
worker.register("order", function* (ctx: Context) {
  ctx.onCancellation(() => ({
    certainty: "completed",
    evidence: "compensation recorded by the handler",
  }));

  while (!ctx.cancelled) {
    yield* ctx.step(chargeCard, orderId);
  }
  yield* ctx.step(refundCard, orderId); // throws RunCanceledError
});
```

## Cleanup hook and acknowledgement

A handler may register one cleanup hook with `ctx.onCancellation(hook)` (or
the alias `ctx.registerCleanup(hook)`). Registering a second hook in the same
execution throws `CleanupHookAlreadyRegisteredError`.

The hook starts when the worker observes the cancellation. It runs at most
once per run id and lease version. The worker bounds it with the
`cleanupTimeoutMs` worker option, default 10 seconds. The hook may return
`{ certainty, evidence }` with certainty `none`, `completed`, or `unknown`.

After the hook returns, throws, or exceeds the bound, the worker sends one
`cancel.ack` for that run id and lease version. The cleanup outcome is
`completed` when the hook returned, `failed` when it threw, `timed_out` when
it exceeded the bound, and `skipped` when no hook was registered. A missing
effect becomes `{ certainty: "unknown", evidence: "worker could not
determine the effect" }`. A hook failure or timeout never changes the run's
terminal state.

A transport failure retries the identical acknowledgement body. An
`ack_conflict` is logged and not retried. The worker does not expose a public
acknowledgement method on the client; acknowledgement belongs to the worker.

## Child tagging and fencing

Every normal child created by a context carries `workflow:parent` naming the
parent run. Detached children use `workflow:scope: global` and the `.d<seq>`
journal form, so they stay independent of the parent's cancellation. External
waits carry no parent tag and are independent. In-flight and version markers
keep their id-pattern ownership and need no parent tag for fencing.

A late normal child create under a canceled parent raises
`ParentCanceledError` naming the parent, and no child promise or task is
created. Retrying an identical create that already exists still returns the
retained record.
