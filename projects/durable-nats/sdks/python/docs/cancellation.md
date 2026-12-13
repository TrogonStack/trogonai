# Durable run cancellation

Cancellation records a durable request to stop a run. It is separate from a
promise's terminal state: the record says who asked, what won, what the worker
observed, and what is known about external effects.

## Caller operations

The cancellation namespace is available as `client.cancellations` on both
NATS-backed and Connect-backed clients:

| Signature | Result |
|-----------|--------|
| `await client.cancellations.cancel(id, code, detail="", requester=None, cancel_id=None)` | `CancellationResult` with `cancellation`, `promise`, and `created` |
| `await client.cancellations.get(id)` | The retained `CancellationResult`; `created` is `None` |
| `await client.cancellations.reconcile(id, outcome, evidence="")` | The reconciled `CancellationResult`; `created` is `None` |

`code` is a required reason code. The reason envelope version is always `1`.
When `cancel_id` is omitted, the SDK generates one per call and reuses it for
every transport retry of that call. Retrying the same cancel id and intent
returns `created=False`; reusing it with a different reason raises
`CancelIdConflictError` carrying the retained record. The local in-memory
network raises `UnsupportedLocalOperationError` instead of implementing
cancellation.

```python
async def cancel_run(client, run_id: str) -> None:
    first = await client.cancellations.cancel(
        run_id,
        "user_request",
        detail="operator stopped the run",
        requester="operator",
        cancel_id="stop-123",
    )
    if first.created:
        print(first.promise.state)

    record = await client.cancellations.get(run_id)
    if record.cancellation.effect.certainty == "unknown":
        await client.cancellations.reconcile(
            run_id,
            "effect_kept",
            "provider shows the external charge",
        )
```

### Reading the result

`winner` is `canceled` when cancellation settled the run and
`completed_before_cancel` when completion committed first. `stage` is
`accepted`, `worker_observed`, `acknowledged`, or `reconciled`.
`effect.certainty` is `none`, `completed`, or `unknown`.

A `rejected_canceled` promise does not prove that an external effect did not
happen. An effect may have started before the worker observed cancellation.
Use `reconcile` with `no_effect`, `effect_kept`, or `effect_reverted` after
checking the external system. `no_effect` records certainty `none`; the two
effect outcomes record certainty `completed`. A different reconcile body
raises `ReconcileConflictError` carrying the first reconciliation.

## Handler observation

A worker learns of cancellation from a heartbeat notice for a lease it holds.
The context exposes the observation synchronously:

```python
from durable_nats_sdk import CleanupEffect, Context


def handler(ctx: Context):
    ctx.on_cancel(
        lambda: CleanupEffect(certainty="completed", evidence="refund issued")
    )
    while True:
        if ctx.canceled:
            break
        yield ctx.step(charge_one_unit)
```

`ctx.canceled` is a synchronous read. The next durable context operation after
observation raises `RunCanceledError` without writing to the engine. The
handler can catch that error, but the next durable operation raises it again.
A `parent_canceled` refusal from child or marker creation counts as the same
observation for the running handler.

One cleanup hook may be registered through `ctx.on_cancel(hook)` or
`ctx.register_cleanup_hook(hook)`. A second registration raises
`CleanupHookAlreadyRegisteredError`. The worker runs the hook as its own task
and bounds it with `cleanup_timeout`, default 10 seconds. A hook may return
`CleanupEffect(certainty, evidence)` or a mapping with those fields.

The acknowledgement reports one of these cleanup outcomes:

| Outcome | Meaning |
|---------|---------|
| `completed` | The hook returned. Its effect evidence is sent when supplied. |
| `failed` | The hook raised or returned an error. |
| `timed_out` | The hook exceeded `cleanup_timeout`. |
| `skipped` | No hook was registered before observation. |

Without hook evidence, the acknowledgement sends `certainty="unknown"` and an
explanation. The worker sends one acknowledgement per run id and lease
version, retrying transport failures with the identical body. Cleanup never
changes the run's terminal state.

## Child ownership

Every normal child created by workflow code carries
`workflow:parent=<parent run>`. Detached children carry
`workflow:scope=global` and no parent tag, so they are outside the cancellation
tree and continue after a parent is canceled. Version and in-flight markers
keep their id-pattern ownership. A late normal child create after the parent
cancellation wins raises `ParentCanceledError` naming the parent and writes no
child promise.

## Verification

The offline tests in `tests/test_cancellation.py` pin request encoding,
retries, typed errors, context observation, cleanup outcomes, acknowledgement
identity, late discovery, and child tags. The live tests in
`tests/test_cancellation_live.py` exercise both request transports, worker
acknowledgement, propagation, fencing, late discovery, reconciliation, and
the unchanged `rejected_canceled` terminal state.
