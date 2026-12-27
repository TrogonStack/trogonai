# Local backend and recovery parity

`DurableNats.Local` is the in-process backend for tests that need durable
promises, tasks, timers, external waits, nested workflows, and replay without
a broker or engine process. The local client has no network endpoint. Local
execution calls the same worker function used by a live delivery, with a
fresh worker identity for each `run_once/3` call.

## Local test loop

```elixir
{:ok, local} = DurableNats.Local.start_link(now_ms: 0)
client = DurableNats.Local.client(local)

functions = %{
  "double" => fn _ctx, [value] -> value * 2 end,
  "workflow" => fn ctx, [value] ->
    {:ok, doubled} = DurableNats.Context.run(ctx, "double", [value])
    doubled
  end
}

{:ok, root} =
  DurableNats.Client.start_workflow(client, "local-order-1", "workflow",
    param: DurableNats.Codec.encode([21])
  )

{:ok, :idle} = DurableNats.Local.run_until_idle(local, functions)
{:ok, settled} = DurableNats.Client.get_workflow(client, root.id)
42 = DurableNats.Codec.decode(settled.value)
```

`run_until_idle/3` drives pending tasks until none can advance. It yields to
the event loop between task executions and stops at the `:max_runs` bound.
`run_once/3` executes at most one pending task with a fresh worker identity.
Neither function advances the clock.

Actor messages are scoped to the client's group. In
`DurableNats.Local.snapshot(local).actor_messages`, use
`Jason.encode!([group, message_id])` as the lookup key. The recipient
invocation ID remains `message_id`.

## Capability flags

`DurableNats.Local.capabilities/0` returns feature flags keyed by atoms and
operation flags keyed by request name. `DurableNats.Local.capability?/1`
accepts either form.

| Flag | Meaning |
| --- | --- |
| `durable_timers` | Timer promises persist in local state and settle through the backend clock. |
| `controllable_clock` | `now/1` and `advance/2` read and move the backend clock without a process-local sleep. |
| `payload_limit` | Writes check a configurable payload bound before committing state. |
| `object.invoke.v1`, `object_invoke` | [Actor invocations](objects.md#submit-a-durable-actor-invocation) share the local object state and queue. Use `ActorWorker.run_once/1` to claim one call and `Local.advance/2` to expire a lease. Stopping the backend discards the inbox. |
| `object.coordination.v1`, `object_coordination` | [Child waits](objects.md#wait-for-a-child-without-holding-a-worker) release the lease until a child settles. Use `ActorWorker.read_steering/1` for ordered instructions and `ActorClient.inspect/2` for queue metadata. |
| `object.turn.fifo.v1`, `object_turn_fifo` | Exclusive callers queue by group, name and key in registration order. Use `Local.advance/2` to expire abandoned tickets after 5,000 ms. |
| `object.turn.v1`, `object_turn` | [Exclusive turns](objects.md#wait-for-an-exclusive-turn) use the local clock for lease expiry. Use `Local.advance/2` to simulate lost ownership. Polling and automatic renewal use elapsed time. |
| `object.state.v1`, `object_state` | [Object state and command receipts](objects.md) persist in the local backend until you stop it. The group, name and key select the object. |
| `external_waits` | External promises can be settled before or after a wait reaches them. |
| `nested_workflows` | Targeted child workflows run in the local task set and their outcomes replay through the journal. |
| `replay_read_only` | Replay uses the network-level read-only wrapper and reports every provider request to the optional spy. |
| `push_delivery` | False. Local result waits use polling and local execution does not use a broker subscription. |
| `schedules` | False. Schedule operations return the typed unsupported-operation error. |
| `engine_discovery` | False. Discovery operations do not return an invented engine identity. |
| `run_inspection` | False. The local backend does not synthesize the engine inspection view. |
| `task_create` | True. The standalone operation creates or reacquires a targeted task and follows the engine attempt rules. |
| `task_halt`, `task_continue`, `task_search` | False. These task operations return the typed unsupported-operation error. |
| `promise.settlement_sequence.v1`, `task.attempt.v1` | True. Local records expose the optional settlement sequence and task attempt fields. |
| `task.retry_accounting.v1`, `task_retry_accounting` | False. A release carrying a retry decision returns the typed unsupported-operation error and leaves local state unchanged. |
| `debug_control` | False. Engine debug operations are not emulated. |
| `task_fence_action`, `task_fulfill_action`, `task_suspend_action` | False. Unsupported nested action kinds are rejected instead of ignored. |
| `unknown_operation` | False. Unknown request names return the typed unsupported-operation error. |

An unsupported operation returns
`%DurableNats.Local.UnsupportedOperationError{operation: operation,
capability: capability}` and leaves the local state unchanged. The operation
flag has the same name as the request, while `capability` identifies the
feature flag that explains the gap.

## Bounds and payload accounting

The backend has explicit bounds for every growing collection.

| Option | Default | Bound |
| --- | ---: | --- |
| `:max_promises` | 10,000 | Retained promise records. |
| `:max_tasks` | 10,000 | Retained task records. |
| `:max_callbacks` | 1,000 | Distinct awaiters per awaited promise. |
| `:max_operation_log` | 1,000 | Provider log entries, oldest dropped first. |
| `:max_runs` on `run_until_idle/3` | 1,000 | Task executions before `RunLimitError`. |
| `:payload_limit` | 1,048,320 bytes | JSON bytes of retained promises and tasks, or `:infinity`. |

A rejected bound returns `DurableNats.Local.CapacityError` or
`DurableNats.Local.RunLimitError`. A rejected payload returns the engine's
status 400 shape and message form, and the state remains unchanged.

The local payload size is the JSON encoding of the local promise and task
maps. It does not reproduce the engine's complete origin-state encoding, so a
local threshold is a test bound rather than a byte-for-byte capacity proof.

## Replay read-only boundary

See [replay.md](replay.md) for the read-only wrapper, provider spy, and the
ambient authority that replay does not revoke.

## Recovery cases

The local and live modules read the same cases from
`../../../conformance/recovery/cases.json`. Local tests use
`DurableNats.RecoveryCasesTest`; live tests use
`DurableNats.RecoveryCasesE2ETest` and the real engine harness. The runner
builds each workflow from the fixture, checks the expected root state, result
or error, step executions, and provider calls, then uses replay to verify that
settled child outcomes are not executed again. A case whose shape the Elixir
runner cannot express is tagged as skipped with the reason.

Run the local cases:

```sh
mise exec -- mix test test/durable_nats/recovery_cases_test.exs
```

Run the live cases with an engine binary and a required live environment:

```sh
DURABLE_NATS_E2E_BINARY=../../target/debug/durable-nats \
DURABLE_NATS_LIVE_REQUIRED=1 \
mise exec -- mix test --include e2e test/e2e/recovery_cases_e2e_test.exs
```

## Rules and tests

| Rule | Test |
| --- | --- |
| Unsupported operations return a typed error, expose a capability flag, and leave state unchanged | `unsupported operations have a typed error and an explicit capability flag` |
| The local client has no network endpoint | `the local client has no network endpoint` |
| Operation flags match the implemented request surface | `operation flags match the implemented request surface` |
| Local result waits poll without a listener | `handle result polls without a listener` |
| The payload limit returns the engine status shape and leaves state unchanged | `the payload limit returns the engine status and leaves state unchanged` |
| An unbounded payload limit is explicit | `an unbounded payload limit is explicit` |
| Timers settle on the controllable clock without wall-clock sleeping | `timers settle on the controllable clock without a wall-clock sleep` |
| Promise and task maps stop at their configured bounds | `the promise map stops at its configured bound`, `the task map stops at its configured bound without a partial promise` |
| Callback registrations are deduplicated and bounded | `callback registrations are deduplicated and bounded` |
| The operation log is bounded | `the operation log is bounded` |
| A local run stops at its execution bound | `a local run stops at its execution bound` |
| Local API arguments and option types are checked | `local API arguments and option types are checked` |
| Invalid search limits use the default page size | `promise search treats invalid limits as its default` |
| Timer and target tags are classified independently | `timer and target tags are classified independently` |
| Required identifiers are non-empty strings | `required identifiers are non-empty strings` |
| Callback identifiers must be strings | `callback identifiers must be strings` |
| Fenced action envelopes are validated | `fenced action envelopes are validated` |
| Advancing the clock expires acquired leases | `advancing the clock expires acquired leases` |
| Settlement sequences follow settlement order and stay local to one origin | `settlement sequences follow settlement order within one local origin` |
| Previously settled records stay unnumbered and timeout order is `(timeoutAt, id)` | `a record settled before numbering keeps no settlement sequence`, `timeouts receive settlement sequences in timeoutAt then id order` |
| Acquisition attempts follow acquire, release, lease, suspend, and create rules | `the first task acquisition exposes attempt one`, `release ends an attempt and the next acquisition increments it`, `lease expiry ends an attempt and the next acquisition increments it`, `suspend and resume keep the same attempt`, `task.create reacquires a released task at the next attempt` |
| Advancing the clock leaves settled promises unchanged | `advancing the clock leaves settled promises unchanged` |
| Preload contains only other promises in the same branch | `preload contains only other promises in the same branch` |
| A local run ignores an acquired task | `a local run ignores an acquired task` |
| Each `run_once/3` call uses a fresh worker identity | `run_once uses a fresh worker identity for each call` |
| The wrapper admits reads and rejects writes before the provider | `the wrapper admits reads and rejects writes before the provider` |
| Replay spies every provider call and uses only reads | `replay spies every provider call and uses only reads` |
| A write through the replay client fails | `a write through the replay client fails` |
| A captured client keeps ambient authority | `a captured client keeps the caller's ambient authority` |
| The recovery cases hold against the local backend | `DurableNats.RecoveryCasesTest` runs every case in the shared recovery fixture |
| The same recovery cases hold against a live engine | `DurableNats.RecoveryCasesE2ETest` runs every case in the shared recovery fixture |

## What local runs do not prove

- Broker delivery, reconnect behavior, and worker subscription recovery are
  not exercised by the local client. The live suite covers them in
  `test/e2e/worker_outage_e2e_test.exs` and
  `test/e2e/worker_readiness_e2e_test.exs`.
- The local runner calls `Worker.run_function/5` in the test process. It does
  not prove OS-process crash recovery, lease timing under real delays, or
  replacement-worker behavior. The live workflow tests cover replacement and
  lease paths.
- Local payload accounting does not prove the engine's exact state-size
  threshold. A live payload test remains necessary when a workflow approaches
  the configured bound.
