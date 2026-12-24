# Debugging with replay

The replay debugger re-runs a stored execution against the code currently registered, without writing anything. Use it to check that a patched function still follows the run it is about to resume, and to see where a stuck run is waiting.

```rust
use durable_nats_sdk::replay::{replay, ReplayOutcome};

let report = replay(transport, &registry, "order-42").await?;

for call in &report.calls {
    println!("{} {:?} {:?} {:?}", call.child_id, call.kind, call.function, call.stored);
}

match report.outcome {
    ReplayOutcome::Completed { matches_stored, .. } => { /* the patched code agrees with the run */ }
    ReplayOutcome::Diverged { child_id, expected, found } => { /* the patch changed a call, its arguments, or returned early */ }
    ReplayOutcome::NewEffect { child_id } => { /* the patch added a call */ }
    ReplayOutcome::Frontier { child_id } => { /* the run is waiting here */ }
    ReplayOutcome::Failed { error, .. } => { /* the function returned an error */ }
}
```

From a `Client` that already has the functions registered, `client.replay("order-42").await?` does the same.

## How it runs

- It loads the root promise and its journal, then runs the registered function for the root's `workflow:fn` (falling back to `workflow:target`) with the stored param.
- Every `ctx` call is checked against the journal. A settled child returns its stored outcome, as in a live run. Inline children are not re-run.
- `ctx.now()`, `ctx.random()` and `ctx.uuid()` return their stored value; one that was never recorded is a `NewEffect`.
- `ctx.version` reads markers but never writes one; a missing marker is decided by the same rules as a live run.
- Any call that would write (create a promise, settle a child, suspend) stops the replay.

Replay never contacts a worker and never mutates server state. It is a read-only mode of `Context`, so the code under replay is the same code a worker runs.

## Outcomes

| Outcome | Meaning |
|---|---|
| `Completed` | The function returned; `matches_stored` says whether the value equals the stored root value, or is `None` while the root is pending |
| `Failed` | The function returned an error; `matches_stored` compares against a stored rejection |
| `Diverged` | A call did not match the stored child: `expected` and `found` are identities for a swapped or renamed call, `ChildIdentity::Arguments` digests for an argument mismatch, and `found` is `ChildIdentity::Returned` when the function returned with stored children unconsumed. The unconsumed check is skipped when a context call failed with a server, network, or timeout error, so that error is reported instead |
| `NewEffect` | The code made a call past the end of the journal, or into a gap; patched code may not perform new effects |
| `Frontier` | The code reached a child that is still pending; this is where a live run is waiting |

The report's `calls` lists every call made, in order, with its sequence number, child ID, kind, function name, and the stored outcome of the child at that point (`Resolved`, `Rejected`, `Pending`, or `Absent`). The call that stopped the replay is included.

One-time external waits report kind `External`; real timer sleeps report kind `Sleep`.

## Check pending runs before deploying

`replay_pending` replays every pending run of one function against the code you are about to deploy, so a divergence shows up before the deploy instead of on the first resumed run.

```rust
use durable_nats_sdk::replay::PendingOptions;

let report = client
    .replay_pending(
        "process-order",
        PendingOptions { page_size: Some(200), limit: None },
    )
    .await?;

for run in &report.runs {
    println!("{} {:?}", run.root_id, run.outcome);
}
println!("{:?}", report.counts);

if !report.safe_to_deploy() {
    std::process::exit(1);
}
```

Register the patched functions on a `Client` pointed at the intended NATS and HTTP endpoints. Replay executes workflow code and restricts its SDK requests to reads. Without a `Client`, call `durable_nats_sdk::replay::replay_pending(transport, &registry, "process-order", options)` with any `Transport`, including one over a `LocalNetwork`.

- Runs are found with `promise.search` (state `pending`, tag `workflow:fn` equal to the function name), following cursors, in ascending ID order. `page_size` sets the page size and `limit` stops after that many runs.
- A root is a promise that carries `workflow:fn` and none of `workflow:branch`, `workflow:version`, `workflow:marker` or `workflow:timer`. Every child, recorded `now`, `random` or `uuid`, version marker and in-flight marker the SDK writes carries at least one of them, and clients create roots without them.
- Each run is replayed exactly as [`replay`](#how-it-runs) does, and `report.runs` holds the full `ReplayReport` of each.
- `report.counts` has one counter per outcome. `report.truncated` reports that
  `limit` stopped inventory enumeration, and `report.inventory_uncertain`
  reports duplicate, out-of-order, or full-page responses without a cursor.
  `report.safe_to_deploy()` is true only when the scan was complete, internally
  consistent, and none diverged or produced a new effect. The server's
  revision-bound `promise.search` inventory token is carried across pages, and
  missing or inconsistent token metadata is rejected. The status aggregate has
  no equivalent token yet.
  For a release check, leave `limit` unset and verify a stable root inventory
  independently. A `Frontier` covers only the recorded history.
- Only `promise.get` and `promise.search` are sent.

## Testing a patch before deploying

Run the live version against a `LocalNetwork`, register the patched code in a fresh `Registry`, and replay the same root:

```rust
let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
// ... start "order-42" and drive it with process_task using the old registry ...

let report = replay(transport.clone(), &patched_registry, "order-42").await?;
assert!(matches!(report.outcome, ReplayOutcome::Completed { matches_stored: Some(true), .. }));
```

Against a real server, build the `Transport` the same way the client does and point the registry at the patched functions. See [testing.md](testing.md) for the local backend and [workflows.md](workflows.md) for what a divergence means.

## Provider-call boundary and ambient authority

Replay wraps the transport in a `ReadOnlyNetwork`. Only `promise.get` and
`promise.search` reach the wrapped network; a write or a subscription is
rejected with `ClientError::ReplayReadOnly` before it can leave the process.
`read_only_network_rejects_writes_at_the_replay_boundary` pins that boundary.

Every replay report counts each network call the replay attempted, including
a rejected one, in `provider_calls`. `replay_counts_every_provider_call` pins
the count against the calls the wrapped network observes.

The boundary is network-only. Workflow code running under replay keeps the
ambient authority of the diagnostic process: environment reads see the
current process value, and a direct provider call made by the code runs
again. `replay_leaves_ambient_process_authority_available_to_workflow_code`
and `replay_does_not_sandbox_ambient_provider_calls` pin those two behaviors.
