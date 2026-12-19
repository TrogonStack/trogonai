# durable_nats_sdk (Elixir)

The Elixir SDK provides durable promises, replayable workflows, durable
objects and schedules.

Ordinary requests use Connect-RPC over HTTP. NATS carries worker deliveries
and can also carry object requests, signals and engine discovery. Connect
with both URLs and run the server with `durable-nats connect-serve`.

See [durable objects](docs/objects.md) to keep application state across
workflow runs, query the latest balance and recover a lost command reply.
Use [exclusive turns](docs/objects.md#wait-for-an-exclusive-turn) to run one
handler at a time per key in the order the engine registers callers.
Use [durable actor invocations](docs/objects.md#submit-a-durable-actor-invocation)
to queue work before a worker starts and resume from a checkpoint after a crash.

See [error handling and decisions](docs/errors.md) for the safe action after
each engine error, the exception or return value on each transport, and the
known disagreements with the shared decision table.

See [payload limits](docs/payload-limits.md) for the typed
`payload_too_large` error, transport pre-send checks, state refusals, and the
worker's terminal rejection.

See [payload protection](docs/payload-protection.md) for protected-origin
configuration, key rotation, signals, replay, and typed protection errors.

See [undoing completed steps](docs/undoing-completed-steps.md) for a booking
workflow that releases a reserved seat when the charge fails, reconciles an
interrupted charge, and explains why cleanup belongs in a recorded step.

See [durable run compensation](docs/compensation.md) for engine-visible
compensation plans, operator resolution, local parity, and protected failure
handling.

See [durable workflow patterns](docs/workflows.md) for races, timed waits,
and the replay rules that keep their winner deterministic, and
[the API reference](docs/api.md) for the branch shapes and typed results.

Before upgrading the engine, workers or clients, [drain groups whose
delivery subject changes](docs/readiness.md#drain-groups-before-upgrading-subject-encoding).
A replacement worker can otherwise miss a suspended workflow when it resumes.

See [worker readiness and reconnect](docs/readiness.md) for the worker state
contract, connection ownership, option precedence, and shutdown behavior.

See [outage traffic and caller waits](docs/outages.md) for measured request,
heartbeat, resubscribe, log, recovery, and caller-deadline behavior.

See [worker operational events](docs/operational-events.md) for the worker
event table, observer registration, isolation bounds, and what is not
measured.

See [live tests](docs/live-tests.md) for disposable and existing-broker
profiles, prerequisite handling, ownership, cleanup, and the harness rule
tests.

See [resource bounds](docs/resource-bounds.md) for the measured SDK counters,
the suspend/resume plateau, abandoned-wait cleanup, worker-stop reaping, and
the bounds on retry, suspension, and connection state.

## Installation

Path dependency from a source checkout:

```elixir
def deps do
  [
    {:durable_nats_sdk, path: "../../sdks/elixir/durable_nats_sdk"}
  ]
end
```

## Client quickstart

```elixir
{:ok, client} =
  DurableNats.Client.connect(
    "nats://127.0.0.1:4222",
    "http://127.0.0.1:8080",
    group: "default"
  )

# Durable promises
{:ok, _promise} = DurableNats.Client.create_promise(client, "p1", timeout_ms: 60_000)
{:ok, _promise} = DurableNats.Client.resolve_promise(client, "p1", %{result: 42})
{:ok, promise} = DurableNats.Client.get_promise(client, "p1")

# Workflows
{:ok, _promise} =
  DurableNats.Client.start_workflow(client, "order-1", "process_order",
    param: DurableNats.Codec.encode([123])
  )

handle = DurableNats.Handle.new("order-1", client)
{:ok, settled} = DurableNats.Handle.result(handle, 30_000)
```

`DurableNats.Handle.result/2` is a hybrid await: it registers a push
listener as a best-effort fast path and always runs a `promise.get` poll
backstop, so a lost push can never hang the caller.

### Promise and task records

A promise record exposes `settlementSeq` after the promise settles. The field
is absent while the promise is pending and on records that settled before the
engine added settlement numbering. The first settlement in an origin gets 1,
and later settlements in that origin get the next integer. Numbers from
different origins are not ordered. Engines that support the field advertise
`promise.settlement_sequence.v1` through `engine.info`.

A task record exposes `attempt` after its first acquisition. The field is
absent before acquisition and on a task created already fulfilled. The first
acquisition sets it to 1. A release or lease expiry ends the attempt without
changing the number, and the next acquisition increments it. Suspend/resume
and halt/continue keep the same number. Engines that support the field
advertise `task.attempt.v1` through `engine.info`.

Use `attempt` for telemetry only. It counts acquisitions, including lease
handoffs that are not application failures, and it does not implement a retry
budget. Do not branch workflow code on it.

## Worker quickstart

```elixir
charge = fn _ctx, args ->
  [order_id] = args
  %{"order" => order_id, "charged" => true}
end

process_order = fn ctx, args ->
  [order_id] = args
  {:ok, charged} = DurableNats.Context.run(ctx, "charge", [order_id])
  {:ok, _} = DurableNats.Context.sleep(ctx, 5_000)
  charged
end

functions = %{
  "charge" => charge,
  "process_order" => process_order
}

{:ok, _worker} =
  DurableNats.Worker.start_link(client, functions,
    group: "default",
    max_concurrency: 4
  )
```

`max_concurrency` bounds active handler attempts in this worker process.
Additional deliveries remain queued until a running attempt finishes. The
default is unlimited, and the bound does not extend the server task lease.

### Deployment function versions

A registration without `:version` is legacy and receives untagged runs. A
registration with `version: token` receives only runs created with the same
token. The token is opaque and matches `[A-Za-z0-9_-]{1,64}`; it is never
ordered. Tests: `a registration without a version is legacy and a versioned
one is declared`, `the wire validator accepts exactly the engine's function
version tokens`, `a legacy-only acquire keeps the old wire shape`, `legacy and
versioned registrations share a group without taking each other's runs`.

```elixir
functions = %{
  "charge" => [
    {charge_v1, version: "v1"},
    {charge_v2, version: "v2"},
    {charge_legacy, []}
  ]
}
```

One function may register several versions in one worker by using a list of
registrations. A legacy registration must be explicit; a version-only worker
does not subscribe to the legacy worker subject. Test: `one function can
register several versions and a legacy name`, `a version-only worker
subscribes only to its versioned subject`, `a version-only worker never
subscribes to legacy and leaves an untagged run unexecuted`.

Start a versioned run or child by passing `:version` at the call site:

```elixir
{:ok, _promise} =
  DurableNats.Client.start_workflow(client, "order-42", "charge", version: "v2")

{:ok, charged} =
  DurableNats.Context.run(ctx, "charge", [order_id], version: "v2")
```

The call writes `workflow:fn-version` beside `workflow:fn`; omitting `:version`
writes no deployment tag. Tests: `starting a run writes workflow:fn-version
only when a version is given`, `a child run writes workflow:fn-version only
when a version is given`.

A versioned task with no compatible claimant stays pending. Its task record
reports `parked.reason == "version_unavailable"`, the required function and
version, and the versioned subject; its lease version does not change. A
worker announce that declares the same function and version re-offers it, and
the engine's fixed 30 second backstop covers a missed announce. Test: `a
v2-only child parks, wakes on announce, and completes`.

Workers send one `worker.announce` after their subscriptions are ready. A
failed announce is logged and does not stop the worker. Test: `announce is
sent once after subscriptions and a failed announce does not stop the worker`.

Registration is fixed when the worker starts; `DurableNats.Worker.register/3`
returns `{:error, :registration_closed}`. Test: `registration after start is an
error`.

## Wait for external approval

`DurableNats.Context.external/3` waits on an application-chosen ID without
consuming a workflow sequence number. `DurableNats.Client.resolve_external/4`
creates and settles the same promise, so approval can arrive before or after
the workflow reaches the wait.

```elixir
approval_id = "order-42/approval"

process_order = fn ctx, [approval_id] ->
  {:ok, decision} = DurableNats.Context.external(ctx, approval_id)

  %{
    "order" => "order-42",
    "approved" => decision["approved"],
    "approved_by" => decision["approved_by"]
  }
end

{:ok, _promise} =
  DurableNats.Client.resolve_external(client, approval_id, %{
    approved: true,
    approved_by: "release-manager"
  })
```

Use `reject_external/4` to reject the wait, or `settle_external/4` with
`{:resolved, value}` or `{:rejected, reason}`. The first settlement wins.
Repeating the same settlement returns the recorded promise, while a different
settlement returns `{:error, %DurableNats.ExternalWait.ConflictError{}}` and
leaves the first outcome unchanged. An ID that already belongs to an ordinary
promise returns `{:error, %DurableNats.ExternalWait.NotExternalError{}}`.

A worker may suspend on the wait and stop. Settling the ID while no worker is
running is durable, and a replacement worker resumes the same run.

## Check engine capabilities before subscribing

`DurableNats.Client.engine_info/2` returns a `DurableNats.EngineInfo` with the
protocol version, engine version, process instance ID, capability names and
scope. The default `:connect` transport uses the Connect HTTP path. Pass
`transport: :nats` to use the NATS request path instead.

```elixir
{:ok, info} = DurableNats.Client.engine_info(client)
{:ok, nats_info} = DurableNats.Client.engine_info(client, transport: :nats)
```

The response describes only the engine process that answered. During a rolling
upgrade, another process can report a different contract. Operators who require
a capability across a deployment must verify every serving instance.

Elixir SDK 0.1.0 supports `engine.info.v1` as a discovery capability and has no
mandatory capabilities. A default client or worker configures no capability
sets and performs no startup probe. Opt in on `Worker.start_link/3`:

| Surface | Version | Required capabilities | Optional capabilities |
| --- | --- | --- | --- |
| Client | 0.1.0 | none | `engine.info.v1` |
| Worker | 0.1.0 | none | `engine.info.v1` |

```elixir
{:ok, worker} =
  DurableNats.Worker.start_link(client, functions,
    required_capabilities: ["engine.info.v1"],
    optional_capabilities: ["engine.recovery.v1"],
    discovery_transport: :connect
  )
```

`discovery_transport` defaults to `:connect`; use `:nats` to perform the
admission check over the NATS request path. The check runs during
`Worker.start_link/3`, before the worker subscribes, so a failure cannot invoke
user code. `DurableNats.Worker.engine_info(worker)` returns the response
observed during admission, or `nil` when no check ran or optional discovery was
unavailable.

A required capability that is absent from a successful response returns
`{:error, %DurableNats.EngineIncompatibleError{}}` with `missing_capabilities`
and `engine_info` populated. An older engine without discovery returns the same
error type: its NATS response is status 400, while its Connect HTTP endpoint is
status 501. A missing optional capability logs a warning and does not block the
worker.

A timeout, HTTP 408, HTTP 429, or server 5xx returns
`{:error, %DurableNats.EngineUnavailableError{}}`. Retry `Worker.start_link/3`
after the service recovers. Optional-only workers log the discovery failure and
continue. Authentication and authorization failures keep their transport error,
such as `{:error, {403, "engine.info", "access denied"}}`, including for
optional-only workers.

### Worker shutdown

`DurableNats.Worker.stop(worker, timeout \\ 5_000)` first unsubscribes the
worker's delivery subject. Deliveries waiting for a local concurrency permit
are discarded without acquiring a task lease, so they stay eligible for the
engine's normal redelivery. Active attempts are allowed to finish their
settlement path. The call returns `:ok` only after those attempts are done and
the worker has stopped. Deliveries that arrive while draining are ignored, and
no delivery can reach user code after `:ok`. A second stop caller receives
`{:error, :stopping}`.

A handler that never settles keeps `stop/2` pending until its caller timeout
expires. Use `DurableNats.Worker.stop_with_deadline(worker, timeout \\ 5_000)`
when the caller needs an explicit result at that deadline:

- `{:drained, %{active: 0}}` means every admitted attempt finished.
- `{:deadline, %{active: count, outcome: :unknown}}` means the deadline expired
  with `count` admitted attempts still active. The deadline does not cancel
  them. They may have committed effects whose fulfillment was not observed, so
  reconcile their task identities before retrying or abandoning the work.

Heartbeat processes belong to the worker and stop with their handler. They
cannot renew a lease after a successful stop. If the worker process exits
abruptly, its supervisor terminates the admitted handlers and heartbeats so the
task lease can expire and another worker can take over.

Execution model: one process per execution attempt. `Context.run/3`,
`Context.sleep/2`, and `Context.external/3` create child promises via
`task.fence`; an unsettled child suspends the task (the attempt process exits,
the engine parks the task) and a fresh attempt replays deterministically from
the effects cache when the child settles. Workers subscribe to
`workers.{group}` and heartbeat while running.

## Replay safety

The contract is `../../../docs/replay-semantics.md`. Each attempt loads the
journal (the children `<id>/0`, `<id>/1`, ... including pending ones) and
checks every `Context` call against it.

### Server and network failures

A `run/3` or `sleep/2` whose `task.fence` fails with a transport error or a 5xx
status raises `DurableNats.TransientError`, and the context remembers that the
attempt aborted. The worker then releases the task whatever the function does
next: a function that rescues the error and returns or raises something else is
not settled or rejected, and the unconsumed journal check does not run. A
failed `task.suspend` is released the same way.

The same holds for every other journal access: recorded `now/1`, `random/1`,
and `uuid/1` values, `version/3` markers, the journal load, and the in-flight
markers.

Client errors (4xx) are not infrastructure failures. A journal access refused
with one raises `DurableNats.RequestError`, and a refused `task.suspend` fails
the attempt the same way; both go through the retry policy.

A 409 on `task.fence` or `task.suspend` means another worker now holds the
task. The write raises `DurableNats.LeaseLostError`, the context remembers it,
and the worker abandons the attempt: it neither releases nor settles the task
and does not count the attempt.

### Retries

A function that raises fails its attempt. The worker counts failed attempts
per task, waits the delay of the function's `DurableNats.RetryPolicy`, then
releases the task so it runs again. Once the policy runs out of attempts the
task is rejected. Infrastructure releases, lease loss, and suspensions do not
count. Pass a policy with the `:retry` option:

```elixir
functions = %{
  "charge" => {charge, retry: DurableNats.RetryPolicy.exponential(max_attempts: 5)}
}
```

The default is `DurableNats.RetryPolicy.default/0`: exponential back-off from
1 second, doubling up to 30 seconds, with 3 attempts.
`DurableNats.RetryPolicy.constant/1` and `DurableNats.RetryPolicy.never/0` are
also available.

When the engine advertises `task.retry_accounting.v1`, the failed-attempt
count is retained on the task and a replacement worker continues it. Without
that capability, `DurableNats.Worker.init/1` creates an ETS table in the
worker process and a replacement worker starts with a full budget, so
`max_attempts` bounds executions in one worker process, not across the run.
Transport recovery and worker replacement are separate mechanisms.

`DurableNats.Context.retry_attempt/1` exposes the count for telemetry only.
`DurableNats.Context.retry_attempt_scope/1` reports whether the count is
`:run_wide` or `:worker_local`. It is not journaled and can change on
replacement, so branching on it can change the replay path. The determinism
lint reports direct reads of it.
`DurableNats.Worker.retry_attempt/2` reads the same count outside workflow
code, and `DurableNats.Worker.retry_accounting_mode/1` labels the mode.

See [docs/retries.md](docs/retries.md) for the counter inventory, delay and
terminal behavior, transport recovery, replacement semantics, and safe
telemetry.

### Divergence

A call whose identity (`workflow:fn` for `run/3`, `workflow:timer` for
`sleep/2`) differs from the child stored under the same ID raises
`DurableNats.NondeterminismError` with `child_id`, `expected` and `found`. The
same check applies to the child returned by `task.fence`. The worker logs it
at error level and releases the task without settling, so a corrected deploy
resumes the run. Children written without identity tags are not checked.

`run/3` also records the lowercase hex SHA-256 of the JSON bytes of its
arguments in the child's `workflow:args` tag. On replay a different digest
raises the same error with `kind: :args` and the two digests as `expected` and
`found`. Children stored without the tag are not checked, and the identity check
runs first.

When the function returns a value or raises while stored children remain past
the last position it claimed, it took a different path than the stored run. The
error has `kind: :unconsumed`, `child_id` is the first unconsumed child,
`expected` is its identity and `found` is `"returned"`. Version and in-flight
markers never trigger it. The worker handles it like any other divergence, and
`DurableNats.Replay` reports both as `{:diverged, error}`.

### Interrupted effects

Functions are idempotent by default. Register one as not idempotent with a
`{function, options}` tuple:

```elixir
functions = %{
  "charge" => {charge, idempotent: false}
}
```

Before running such a function the worker probes `<id>/inflight/<n>`. A
pending last marker means a previous attempt died mid-run: the worker resolves
it and rejects the task with the header `workflow:error=interrupted` instead
of running the function again. Otherwise it opens the next marker and resolves
it when the attempt ends. A parent sees the rejection as
`{:error, %DurableNats.InterruptedError{child_id: id}}` from `Context.run/3`.
Elixir has no inline step, so only the task path applies.

A child that fails normally is returned as
`{:error, %DurableNats.ChildRejectedError{child_id: id, state: state, reason: reason}}`
from `Context.run/3`. The `state` is `"rejected"`, `"rejected_timedout"`, or
`"rejected_canceled"`, and `reason` is the decoded rejection value. The error is
distinct from the interrupted-effect error above. In a protected origin, the
error message and Inspect output show only the failure name and message.

### Versioning

```elixir
case DurableNats.Context.version(ctx, "split-charge", 2) do
  0 -> old_path()
  2 -> new_path()
end
```

A stored marker (`<id>/version/<change_id>`) wins. Otherwise a run already
past this point gets `0` and a run arriving for the first time gets `latest`;
the decision is persisted. Markers never consume a sequence number.

### Recorded time, randomness, and UUIDs

```elixir
now = DurableNats.Context.now(ctx)
roll = DurableNats.Context.random(ctx)
request_id = DurableNats.Context.uuid(ctx)
```

`now/1` returns the wall clock as integer milliseconds since the Unix epoch,
`random/1` a float in `[0, 1)`, and `uuid/1` a lowercase canonical RFC 4122
version 4 UUID string. Each call claims the next sequence number and is
journaled as a child promise created and resolved inline by the calling
worker, with the reserved identity `workflow:fn=durable-nats:now`,
`workflow:fn=durable-nats:random`, or `workflow:fn=durable-nats:uuid`. On
replay the stored value is returned, and swapping one of them for a `run/3`
or `sleep/2` at the same position is a divergence. The replay debugger returns
stored values and reports a missing one as a new effect. Registering a
function whose name starts with `durable-nats:` is rejected by
`Worker.start_link/3` and `Replay.replay/3` with
`{:error, {:reserved_function_name, name}}`, and `Context.run/3` raises
`ArgumentError` for such a name.

#### Safe: a recorded UUID

```elixir
def workflow(ctx, _args) do
  request_id = DurableNats.Context.uuid(ctx)
  {:ok, _} = DurableNats.Context.run(ctx, "remember", [request_id])
  request_id
end
```

The first attempt creates `<parent>/0` with
`workflow:fn=durable-nats:uuid` and resolves it with the generated string. A
later attempt finds the same child and returns its value without generating a
replacement. Two `uuid/1` calls claim `<parent>/0` and `<parent>/1`, so each
has a distinct recorded value.

#### Unsafe: an ambient UUID

```elixir
def workflow(ctx, _args) do
  request_id = UUID.uuid4()
  {:ok, _} = DurableNats.Context.run(ctx, "remember", [request_id])
  request_id
end
```

`UUID.uuid4()` reads fresh process randomness on every attempt. The first
attempt records the argument digest for the `remember` call. On replay the
new UUID produces a different digest, so the engine raises
`DurableNats.NondeterminismError` with `kind: :args` at that child.

The linter catches direct calls to `Ecto.UUID.generate/0`,
`Ecto.UUID.bingenerate/0`, any function on `UUID` or `Uniq.UUID`, and any
function on the Erlang `:uuid` module. Their findings point to
`DurableNats.Context.uuid/1`. `DurableNats.Context.uuid/1` itself is not
flagged.

The linter only scans calls written directly in the workflow body. It does not
follow local helper functions or library internals, resolve a module renamed
with `alias ... as:`, or inspect dynamic calls such as `apply/3`:

```elixir
defp ambient_uuid, do: UUID.uuid4()

def workflow(ctx, _args) do
  request_id = ambient_uuid()
  {:ok, _} = DurableNats.Context.run(ctx, "remember", [request_id])
  request_id
end
```

This helper-hidden form is not a static lint finding. Replay diagnoses it when
the value changes a `run/3` argument, as above, or changes which context calls
are made. If the ambient value only changes plain computation without
changing context calls or their arguments, replay cannot detect it either.

#### Supported: a nested child workflow

Nested child workflows are supported and are the right tool when the child
has its own orchestration. Keep `uuid/1` as a leaf recorded value when the
child only needs an identifier.

```elixir
functions = %{
  "leaf_effect" => fn _ctx, [prefix, request_id] ->
    "#{prefix}:#{request_id}"
  end,
  "child_workflow" => fn ctx, [prefix] ->
    request_id = DurableNats.Context.uuid(ctx)
    {:ok, leaf} = DurableNats.Context.run(ctx, "leaf_effect", [prefix, request_id])
    leaf
  end,
  "parent_workflow" => fn ctx, _args ->
    {:ok, result} = DurableNats.Context.run(ctx, "child_workflow", ["child"])
    result
  end
}
```

For a parent promise `root`, this journal layout is stable across replay:

| Promise | Call |
|---------|------|
| `root/0` | `child_workflow` |
| `root/0/0` | Recorded UUID inside the child |
| `root/0/1` | `leaf_effect` |

The child has its own sequence below its promise ID. On replay the UUID comes
from `root/0/0` and the settled leaf child is not executed again.

### Determinism lint

```sh
mise exec -- mix durable_nats.lint            # defaults to lib
mise exec -- mix durable_nats.lint lib test --strict
```

The task parses source with `Code.string_to_quoted/2` and needs no extra
dependency. It finds workflow bodies by the SDK's idioms: functions whose
first parameter is passed as the context to `DurableNats.Context` calls, and
functions referenced as values of a registry map (`&workflow/2` or an inline
`fn`, bare or inside `{fun, options}`). Inside them it reports wall-clock and
monotonic time, random numbers, UUID generation, environment variables,
`File` and `:file`, HTTP clients (`Req`, `HTTPoison`, `Finch`, `Tesla`,
`:httpc`) and `Process.sleep` or `:timer.sleep`, each as `file:line` with the
`ctx` replacement. It exits 0 by default; `--strict` fails on any finding or
unparsable file.

Opt a function out by setting the attribute before its definition. It applies
to the next `def` or `defp` only:

```elixir
@durable_nats_allow_nondeterminism true
def workflow(ctx, args), do: ...
```

`DurableNats.Lint.check_paths/1` and `check_string/2` expose the same
analysis as functions.

### Replay debugger

```elixir
{:ok, report} = DurableNats.Replay.replay(client, functions, "order-1")
report.calls
report.outcome
```

`replay/3` takes a `DurableNats.Client` (or a transport function), a registry
that may hold patched code, and the root promise ID. It only reads. The
outcome is one of `{:completed, value, matches}`, `{:failed, exception,
matches}`, `{:diverged, error}`, `{:new_effect, call}` and `{:frontier,
child_id}`. In a protected origin, a stored Value that cannot be authenticated
or decrypted adds `{:corrupt, %DurableNats.Replay.Corrupt{}}`, carrying only
the stable error type and reason. Each call records `seq`, `child_id`, `kind`,
`name` and the stored `outcome`.

### Check pending runs before deploying

```elixir
{:ok, client} = DurableNats.Client.connect(nats_url, http_url)

{:ok, summary} =
  DurableNats.Replay.replay_pending(client, patched_functions, "order", page_size: 100)

summary.safe_to_deploy and not summary.truncated
summary.counts
```

`replay_pending/4` lists the pending runs of one function with `promise.search`
(state `pending`, tag `workflow:fn` equal to the name), following cursors, and
replays each root with the debugger above. The SDK requests are limited to
`promise.search` and `promise.get`. A result whose ID ends
in `/<digits>` is a child and is skipped; this SDK writes the same tags on roots
and children, so the ID shape is the rule. Pass `limit: n` to cap the runs
replayed; `truncated` tells whether the cap stopped the scan and
`inventory_uncertain` marks an observably unstable page sequence. A release
check must reject either flag. The server's revision-bound `promise.search`
inventory token is carried across pages, and missing or inconsistent metadata
sets `inventory_uncertain`. The status aggregate has no equivalent token yet.

Replay wraps its transport so only `promise.get` and `promise.search` reach the
provider; every other request fails with `DurableNats.Replay.WriteAttemptError`.
The wrapper does not revoke a replayed function's ambient authority. See
[docs/replay.md](docs/replay.md) for the boundary and the provider spy.

The summary holds one report per run, `counts` per outcome, and
`safe_to_deploy`, which is true only when the scan is complete and no inspected
run diverged, made a new effect, or was corrupt. The scan continues past a
corrupt run and counts it. `inspect/2`, `to_string/1`, and JSON encoding of a
protected report or summary redact decoded values, calls, and failures.
A release check that requires complete coverage needs a stable inventory and a
scan without truncation. A frontier covers only the recorded history.

Connect requests use a 30-second complete-operation budget by default. Set
`request_timeout_ms` in `Client.connect/3` to choose a positive budget. A
budget expiry returns `{:error, {:request_timeout, timeout_ms, kind}}`. For a
mutation, this only says that the reply was not observed. Reconcile the
durable operation by its stable identity before retrying it.

## Cancel a run

Durable cancellation is additive. An application that never cancels sends no
cancellation request kinds and no changed request bodies, apart from the
`workflow:parent` tag that normal child creation now carries. A canceled
promise does not prove that an external effect did not happen.

Use `DurableNats.Client.cancel_run/4` with the run ID and a required reason
code. The reason envelope version is always 1. `:detail`, `:requester`, and
`:cancel_id` are optional. When `:cancel_id` is absent, the call generates one
identity and reuses it for every transport retry of that call. Reuse the same
`:cancel_id` when a caller retries the operation in a new call.

```elixir
{:ok, result} =
  DurableNats.Client.cancel_run(client, "order-42", "user_request",
    detail: "customer asked to stop",
    requester: "support",
    cancel_id: "cancel-order-42"
  )

result.cancellation.winner
result.cancellation.stage
result.cancellation.effect
result.promise.state
```

`result.created` is true only for the call that wrote the record. A retry with
the same `:cancel_id`, reason, and requester returns the retained record with
`created: false`. Reusing that `:cancel_id` with a different reason or
requester raises `DurableNats.CancelIdConflictError` with the retained record.
A different `:cancel_id` returns the first record unchanged.

Read and reconcile through the same client:

```elixir
{:ok, read} = DurableNats.Client.get_cancellation(client, "order-42")

{:ok, reconciled} =
  DurableNats.Client.reconcile_cancellation(
    client,
    "order-42",
    "no_effect",
    "provider has no charge"
  )
```

Pass `transport: :nats` to any of these operations to use the NATS request
transport instead of Connect. The same operations are available as
`DurableNats.Cancellation.request/4`, `get/3`, and `reconcile/5`.

The result carries the cancellation record and root promise. `winner` is
`"canceled"` when cancellation settled the run as `"rejected_canceled"`, or
`"completed_before_cancel"` when completion won first. A completion winner
keeps its retained root state and produces no worker cancellation notice.

`stage` is `"accepted"` after the durable request, `"worker_observed"` after
the recorded lease holder's heartbeat sees it, `"acknowledged"` after that
worker reports cleanup, and `"reconciled"` after the caller records the
external-effect outcome.

`effect.certainty` is `"none"` when no effect is known, `"completed"` when an
effect happened, and `"unknown"` when the worker could not determine it.
Reconciliation with `"no_effect"` sets it to `"none"`; `"effect_kept"` and
`"effect_reverted"` set it to `"completed"`. `"effect_reverted"` means an
effect happened and was undone. Reconciliation is authoritative over a later
worker acknowledgement.

### Observe cancellation in a handler

The worker observes a cancellation notice on its heartbeat and records it on
the run's context. A `parent_canceled` refusal while the handler creates a
child or marker is the same observation. Read the flag with
`DurableNats.Context.canceled?/1`; the next durable context operation raises
`DurableNats.RunCanceledError` before it writes to the engine.

```elixir
def handle(ctx, _args) do
  :ok =
    DurableNats.Context.register_cleanup_hook(ctx, fn ->
      {:completed, "provider request canceled"}
    end)

  DurableNats.Context.run(ctx, "charge", ["order-42"])
end
```

Register at most one cleanup hook per execution. A second registration raises
`DurableNats.CleanupHookAlreadyRegisteredError`. The hook starts after the
worker observes cancellation and runs in a separate supervised task. The
worker option `cleanup_timeout_ms` bounds it and defaults to 10,000 ms.

The hook may return `{certainty, evidence}` with certainty `:none`,
`:completed`, or `:unknown`, or an `{:error, reason}` to report failure. A
hook that returns another value still counts as returned, with unknown effect
evidence. A hook that raises, returns an error, or exceeds the bound is
reported as `failed` or `timed_out`. With no hook, cleanup is `skipped`. A
failed or timed-out hook never changes the run's terminal state.

After cleanup, the worker sends one `cancel.ack` for the run and lease
version. `cleanup.outcome` is `"completed"`, `"failed"`, `"timed_out"`, or
`"skipped"`. The acknowledged `effect` is the hook's evidence, or
`"unknown"` with an explanation that the worker could not determine it. A
transport failure retries the identical acknowledgement body. An
`ack_conflict` is logged and is not retried.

A child create refused with `parent_canceled` raises
`DurableNats.ParentCanceledError` and names the parent run. Normal children
carry `workflow:parent`; detached children use `workflow:scope: global` and
stay outside propagation. This SDK has no detached child API, so application
code can create one only through the raw promise operation.

The typed refusal errors are `DurableNats.CancellationNotFoundError`,
`DurableNats.UnsupportedReasonVersionError`,
`DurableNats.CancelIdConflictError`, `DurableNats.CancelNotAcquiredError`,
`DurableNats.LeaseHolderMismatchError`, `DurableNats.AckConflictError`, and
`DurableNats.ReconcileConflictError`. Conflict errors carry the retained
record when the engine returns one or when a follow-up read finds it.

## Compensate a run

Compensation is an engine-visible plan whose actions execute as ordinary
recorded children. Require `DurableNats.Compensation.capability()` on the
worker, then call `DurableNats.Context.compensate/3` from the failure branch:

```elixir
plan =
  DurableNats.Compensation.plan()
  |> DurableNats.Compensation.add(%{
    action_key: "release",
    target_child_id: reserve_child,
    run: "release",
    args: [seat]
  })

{:ok, compensation} =
  DurableNats.Context.compensate(ctx, plan,
    failure: failure,
    failure_child_id: charge_child
  )
```

The result is a `DurableNats.Compensation.RunResult` with status
`:completed`, `:failed`, `:needs_intervention`, `:waiting`, `:interrupted`,
or `:open`. Actions default to reverse declaration order; completed actions
replay from the engine record. An empty plan is refused with `ArgumentError`
before any request; with nothing to undo, raise the original failure instead.

An unknown external effect raises
`DurableNats.CompensationActionUnknownError` and opens an operator
intervention. Resolve it with `DurableNats.Client.resolve_compensation/3`
and a definite `action_outcome`:

```elixir
{:ok, resolved} =
  DurableNats.Client.resolve_compensation(client, "order-42",
    action_id: action_id,
    resolution: "mark_completed",
    action_outcome: :completed,
    evidence: "provider confirms the refund"
  )
```

Read state with `DurableNats.Client.get_compensation/3` and inspect the run
with `DurableNats.Client.inspect_run/3`. The local backend implements the
same record, resolution, cancellation, and inspection rules. Protected
origins keep failure values on the configured codec path.

## Design notes

1. NATS connects lazily: a pure request/poll client works even when NATS is
   unreachable; `DurableNats.Worker.start_link/3` fails fast with a clear
   error when it is not reachable.
2. `DurableNats.Local` is a bounded in-process backend for local workflow,
   timer, replay, and recovery tests. See
   [docs/local-testing.md](docs/local-testing.md). Unit tests also use the
   shared conformance fixtures and a stub `Client` transport function
   (`../../../conformance/`); the e2e tests run a real engine.
3. See `../../../docs/rpc-protocols.md` before making any RPC-transport
   decision.

## Tests

```sh
mise exec -- mix test                                    # unit + conformance
mise exec -- mix test --include e2e                      # Docker + engine binary
mise exec -- mix test --include e2e test/e2e/live_search_e2e_test.exs   # search paging + replay_pending
```
