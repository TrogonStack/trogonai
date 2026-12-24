# Debugging with replay

`replay` re-runs a stored execution with the code you have registered now,
without writing anything. Use it to check a patched workflow against a
production run before deploying, or to see where a stuck run is waiting.

```python
from durable_nats_sdk.replay import replay

report = await replay(network, {"checkout": checkout, "charge": charge}, "order-42")
print(report.outcome)
for call in report.calls:
    print(call.seq, call.child_id, call.kind, call.fn, call.outcome.state)
```

`network` is any `Network` that reaches the stored execution, such as the
`LocalNetwork` used in tests or a `NatsNetwork`. `registry` maps function
names, or `name@version` references, to callables and may hold patched code.

## What replay does

1. Loads the root promise and its journal.
2. Picks the function for the root from the `workflow:fn` tag, then the
   `func` field of the param, then the `workflow:target` tag, and runs it with
   the stored param.
3. Checks every `ctx` call against the journal. A settled child returns its
   stored outcome, as in a live run, and inline children are not re-run.
4. Reads `ctx.version` markers but never writes them; a missing marker is
   decided by the versioning rules.
5. Treats `ctx.now()` and `ctx.random()` like any other call: a stored one
   returns its recorded value and a missing one is a `NewEffect`.
6. Stops at the first call that would write: creating a promise, settling a
   child, or suspending.

Replay never contacts a worker and never mutates server state.

## Read-only boundary and ambient authority

`replay` wraps the network it is given in `ReadOnlyNetwork`. The wrapper
forwards only `promise.get`, `promise.search`, `task.get`, `task.search`,
`schedule.get`, `schedule.search`, `run.inspect`, and `engine.info`; every
other request, `subscribe`, and `close` raises `ReplayWriteError`
(`replay attempted a write: <operation>`). The wrapper counts calls by
operation kind in `calls`, and an optional `spy` callback receives every
operation.

The wrapper constrains the SDK's network object only. Replay still executes
the registered Python function in the calling process, so the function keeps
the process's ambient authority: environment variables, filesystem, imported
clients, and any network handle it captures. A workflow that writes to a
database through its own client is not stopped by the replay wrapper. The
wrapper is a network-level guard, not a sandbox.

| Rule | Test |
| --- | --- |
| Every non-read request is refused | `test_replay_wrapper_rejects_every_write_kind` |
| Subscriptions are refused | `test_replay_wrapper_rejects_subscribe` |
| Closing the wrapper leaves the caller's transport open | `test_replay_wrapper_close_leaves_the_inner_transport_open` |
| Every provider call is counted and forwarded to a spy | `test_replay_spy_counts_provider_calls` |
| Unknown operation names cannot grow the call counter | `test_replay_call_counter_is_bounded_for_unknown_operations` |
| Replay executes workflow code with the caller's authority | `test_replay_does_not_sandbox_workflow_code` |

## Reading the report

`ReplayReport.calls` lists the calls the code made, each with its sequence
number, child ID, kind, function name, and the stored outcome. `outcome` is
exactly one of:

Timer sleeps report kind `sleep`; external waits report kind `external`.

| Outcome | Meaning |
|---|---|
| `Completed` | The function returned. `matches_stored` compares the value with the stored root value, or is `None` when the root is not resolved. |
| `Failed` | The function raised. `matches_stored` compares the message with a stored rejection, or is `None` when the root is not rejected. |
| `Diverged` | A call did not match the stored child, or the function returned with stored children unconsumed. Carries `child_id`, `expected`, `found`, and `kind` (`identity`, `args`, or `unconsumed`). For `args` the two values are argument digests; for `unconsumed` `child_id` is the first stored child never reached and `found` is `"returned"`. Not checked when an effect failed with a server, network, or timeout error. |
| `NewEffect` | The code made a call past the end of the journal, or into a gap. Patched code may not perform new effects. |
| `Frontier` | The code reached a child that is still pending; this is where a live run is waiting. |

## Testing a patch

```python
async def test_patch_keeps_history_valid(network) -> None:
    report = await replay(network, {"checkout": patched_checkout, "charge": charge}, "order-42")

    assert isinstance(report.outcome, Completed)
    assert report.outcome.matches_stored
```

A `Diverged` outcome means the patch changed a call that already ran. Move the
change behind `ctx.version`, see [workflows.md](workflows.md#versioning-code-changes),
and replay again.

## Check pending runs before deploying

`replay_pending` replays every pending root run of one function against the
code you are about to deploy. Point it at the live server with a connected
network and the registry holding the new code:

```python
from durable_nats_sdk.replay import replay_pending

summary = await replay_pending(network, {"checkout": new_checkout, "charge": charge}, "checkout")

print(summary.counts)            # {"Completed": 40, "Frontier": 12}
if not summary.safe_to_deploy:
    for report in summary.reports:
        print(report.root_id, report.outcome)
```

Runs are listed with `promise.search` (state `pending`, tag `workflow:fn`
equal to the function name), following cursors with `page_size` results per
request; `limit` caps how many runs are replayed. Roots are told from children
by ID: every child is named `<parent>/<seq>`, so a result whose ID ends in
`/<digits>` is skipped, and version, in-flight and recorded `now`/`random`
promises never match the `workflow:fn` filter. A root whose own ID ends in
`/<digits>` is therefore not found.

`summary.counts` maps each outcome type to the number of runs, and
`summary.safe_to_deploy` describes a complete inventory. It is true only when
`summary.truncated` is false, no inspected run is `Diverged`, and none made a
`NewEffect`. A `Frontier` covers only the recorded history. For a release
check, leave `limit` unset and verify a stable, complete root inventory
independently. The SDK sends
`promise.search` and `promise.get`, and replay still executes workflow code.
