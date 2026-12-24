# Workflows

A workflow is any function registered with the worker. The SDK supports three
function styles, but only **generator coroutines** participate in deterministic
replay and durable sub-step tracking.

## Generator coroutine model

A generator function uses `yield` to hand control back to the coroutine engine.
Each `yield` suspends the generator, lets the engine execute the effect
durably, then resumes the generator by sending the result (or throwing an
exception on rejection).

```python
from typing import Generator
from durable_nats_sdk import Context


def fetch_user(ctx: Context, user_id: int) -> int:
    # ... some computation ...
    return user_id * 10


def send_email(ctx: Context, address: str, body: str) -> bool:
    return True


def notify_workflow(ctx: Context, user_id: int) -> Generator:
    # Yield an LfiEffect: engine runs fetch_user locally
    user_data = yield ctx.lfi.run(fetch_user, user_id)

    # Yield a SleepEffect: engine suspends for 1 second durably
    yield ctx.sleep(1.0)

    # Yield another LfiEffect
    sent = yield ctx.lfi.run(send_email, "recipient-42", f"data={user_data}")

    return sent
```

The return type annotation `Generator` (from `typing`) is optional but helpful
for documentation. The engine inspects the function with `inspect.isgeneratorfunction`
to decide whether to drive it with the coroutine engine.

## Effect types: LFI, LFC, `step`, `detached`

| Effect | `ctx` API | Execution | Blocks parent? |
|--------|-----------|-----------|----------------|
| LFI | `ctx.lfi.run(fn, *args)` | Inline, same process | Yes |
| Step (alias) | `ctx.step(fn, *args)` | Inline, same process | Yes |
| LFC | `ctx.lfc.run("name", *args)` | Remote, dispatched to a worker | Yes |
| Sleep | `ctx.sleep(seconds)` | `asyncio.sleep` + promise settle | Yes |
| Detached | `ctx.detached(fn, *args)` | Background asyncio task | No |

### LFI: local-first invocation

`ctx.lfi.run(fn, *args, **kwargs)` executes `fn` in the same process,
recursively through the coroutine engine. The child function can itself be a
plain function, an async function, or another generator.

```python
def double(ctx: Context, x: int) -> int:
    return x * 2


def pipeline(ctx: Context, n: int):
    # Child runs inline; parent waits for result
    doubled = yield ctx.lfi.run(double, n)
    return doubled
```

`ctx.step(fn, *args)` is the canonical alias for `ctx.lfi.run(fn, *args)`:

```python
result = yield ctx.step(double, 5)
```

The child function can be passed as a callable or as a string name registered
in the worker:

```python
result = yield ctx.step("double", 5)   # look up by registered name
result = yield ctx.step(double, 5)     # pass callable directly
```

### LFC: local-first call (RPC)

`ctx.lfc.run(fn_name, *args, **kwargs)` dispatches a child promise with
`workflow:target` set to the current worker group's address. The server then
delivers an `execute` message to any worker that has `fn_name` registered. The
parent suspends (via `task.suspend`) until the child settles.

```python
def orchestrator(ctx: Context, x: int):
    # "data-processor" can run in a different worker process
    result = yield ctx.lfc.run("data-processor", x)
    return result + 1
```

> Note: With `LocalNetwork` (for tests), LFC dispatches to any worker
> subscribed to the same group subject in the same process; there is no actual
> inter-process boundary, but the durable behavior is identical.

Pass `version=` to route a child to one deployment version:

```python
result = yield ctx.lfc.run("data-processor", x, version="v2")
```

The child promise then carries `workflow:fn` and `workflow:fn-version`
(`test_lfc_child_writes_version_tag`). `name@version` is equivalent sugar
(`test_child_name_at_version_sugar_writes_version_tag`). A child call with no
version is legacy. If no worker declares the required version, the child stays
pending and parked until a matching worker announces itself or the 30 second
backstop re-offers it (`test_v2_child_parks_and_wakes_on_announce`).

### Sleep

`ctx.sleep(duration)` suspends the workflow for `duration` seconds. On the
first execution the engine actually calls `asyncio.sleep`. On replay (when the
sleep child promise is already settled) it returns instantly.

```python
def delayed_workflow(ctx: Context, n: int):
    yield ctx.sleep(5.0)   # durable 5-second pause
    return n * 2
```

The sleep is durably recorded: if the worker crashes mid-sleep and the server
re-delivers the execute message, the replay skips the sleep and returns
immediately.

### External waits: one-time approval

`ctx.external(id)` waits for a value settled by someone outside the workflow.
The ID is supplied by the application, so the wait claims no sequence number.
The first settlement supplies the outcome on every replay.

```python
def approve_order(ctx: Context, order_id: str):
    decision = yield ctx.external(f"order-{order_id}/approval")
    return "shipped" if decision["approved"] else "cancelled"
```

Settle the wait from any process that holds the ID:

```python
await client.waits.resolve(
    f"order-{order_id}/approval",
    {"approved": True},
)
```

Settlement is first-write-wins: repeated identical calls are accepted, and a
later conflicting decision returns the original outcome without changing it.
An ID already used for an ordinary promise is rejected rather than treated as
an approval.

### Racing child calls, timers, and external waits

`ctx.race(*branches)` waits for the branch the engine settled first, not the
branch a worker happened to observe first. Branches can be child calls
(`ctx.step`, `ctx.lfc.run`), sleeps (`ctx.sleep`), and external waits
(`ctx.external`). LFI branches start as concurrent in-process tasks; LFC
branches are dispatched to workers.

```python
def approval_or_deadline(ctx: Context, order_id: str):
    result = yield ctx.race(
        ctx.external(f"order-{order_id}/approval", timeout_at=deadline_ms),
        ctx.sleep(30.0),
    )
    return result
```

The winner is the settled branch with the lowest `settlement_seq`. A rejection
counts as a settlement, so a rejected branch can win. The engine assigns the
sequence in the same write that settles the promise, and it numbers a batch of
due timeouts in `(timeoutAt, id)` order. Worker observation order, preload
order, and code order do not choose the winner.

The race claims one sequence position for a choice child and creates every
child-producing branch at its fixed sequence position before it waits. The
choice child records the winning branch index and the winning promise ID.
Replay reads the choice first and still claims every branch position, so a
loser that was created is never reported as an unconsumed journal entry.
When a recorded choice no longer fits the race (its index is out of range,
the promise at that index is not the recorded winner, or the recorded winner
is still pending), the engine raises `NondeterminismError` with
`kind == DivergenceKind.CHOICE`. A choice whose race descriptors differ from
the current race raises `kind == DivergenceKind.ARGS`.

A resolved winner returns a `RaceResult` with `index`, `promise_id`, `value`,
`settlement_seq`, and `state`. A rejected winner raises `RaceRejectedError`
with the same branch information and the decoded reason; if the workflow
catches it, the choice still records that branch and replay raises the same
typed failure. An interrupted non-idempotent child raises
`EffectInterruptedError`.

Losers keep running. The SDK does not cancel them, wait for them, or settle an
external loser. It settles only its own losing timer children after recording
the choice, which purges their timer registrations. Settling a loser after the
parent completed does not change the parent's result.

Every branch needs a finite bound. Child calls use the SDK's finite child
timeout and sleeps must have a finite duration. `ctx.race` rejects an external
branch created with the default far-future `EXTERNAL_WAIT_TIMEOUT_AT`; pass a
finite `timeout_at`, or use `ctx.wait_for` so a workflow-owned timer supplies
the bound. A pending external promise that a caller already created with a
far-future timeout is rejected for the same reason.

Race requires the engine capability `promise.settlement_sequence.v1`. Before
creating any branch or choice, the SDK asks the engine for its capabilities
and raises `EngineIncompatibleError` when that capability is missing. There is
no fallback to worker observation order.

### Timed waits: approval or deadline

`ctx.wait_for(awaited, timeout)` builds a race between the awaited child or
external wait and a workflow-owned timer child. It returns a
`TimedWaitResult` with `timed_out`, `value`, `index`, `promise_id`,
`settlement_seq`, and `state`.

```python
def wait_for_approval(ctx: Context, order_id: str):
    result = yield ctx.wait_for(
        ctx.external(f"order-{order_id}/approval"),
        timeout=30.0,
    )
    if result.timed_out:
        return "no decision"
    return result.value
```

The timer belongs to the workflow, so the deadline is the one supplied here
even when a caller created the external wait first with a different timeout.
The SDK never copies the deadline onto the shared external wait and never
settles that wait from the workflow side.

Approval must settle strictly before the deadline. If the approval and the
timer are due in one engine dispatch, the engine expires the timer first, so
the timeout wins at exactly the deadline. After the choice is recorded, the
losing timer is settled and its registration is purged.

### Detached: fire-and-forget

`ctx.detached(fn, *args, **kwargs)` schedules a child in the background and
immediately resumes the parent with the child promise ID (`str`). The parent
does not wait for the child to complete. Exceptions in the child are recorded
in the child promise (as `"rejected"`) but do not propagate to the parent.

```python
def cleanup(ctx: Context, path: str) -> None:
    # ... delete temporary files ...
    pass


def upload_workflow(ctx: Context, data: dict):
    result = process(data)   # hypothetical sync helper
    # Fire-and-forget: parent returns before cleanup finishes
    child_id: str = yield ctx.detached(cleanup, "/tmp/scratch")
    return result
```

The child ID follows the pattern `f"{parent_id}/0"` for the first detached
call, `f"{parent_id}/1"` for the second, and so on.

On replay, if the child promise already exists, `detached` returns the
existing ID without re-creating the promise or re-starting the background task.

## Deterministic child IDs and replay

Every time the coroutine engine drives a generator, it resets a sequence counter
to `0`. Each `yield` increments the counter by 1. The child promise ID for
yield `N` (0-indexed) is:

```
child_id = f"{parent_promise_id}/{N}"
```

This determinism is the foundation of replay. When the server re-delivers an
`execute` message (after a worker crash or a retry), the engine rebuilds the
generator from the start. For each `yield` it checks whether the child promise
`f"{parent_id}/{N}"` is already settled:

- **Settled**: decode the value and inject it into the generator via
  `gen.send(value)`. No side effects are re-executed.
- **Rejected child**: throw a `ValueError` into the generator at the `yield`
  boundary.
- **Not settled**: execute the effect for real; the generator advances.

Before a stored child is used, its recorded call identity must match the
current call; see [Call identity and divergence](#call-identity-and-divergence).
To re-run a stored execution offline against new code, see
[debugging.md](debugging.md).

Example demonstrating replay:

```python
import asyncio
from durable_nats_sdk import Client, Context


side_effects: list[str] = []


def step_a(ctx: Context, x: int) -> int:
    side_effects.append("step_a")
    return x + 1


def step_b(ctx: Context, x: int) -> int:
    side_effects.append("step_b")
    return x * 3


def workflow(ctx: Context, n: int):
    a = yield ctx.step(step_a, n)
    b = yield ctx.step(step_b, a)
    return b


async def main() -> None:
    async with Client.local(group="replay-demo") as client:
        # Run once: both steps execute
        worker = client.worker()
        worker.register("step_a", step_a)
        worker.register("step_b", step_b)
        worker.register("workflow", workflow)

        wt = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("wf-replay", "workflow", [4])
        result = await handle.result()
        print(result)         # 15  ((4+1)*3)
        print(side_effects)   # ["step_a", "step_b"]

        wt.cancel()


asyncio.run(main())
```

## Call identity and divergence

Every child records which call created it: a function name in the
`workflow:fn` tag (the `workflow:target` tag is read as a fallback for
children written by other SDKs), or `workflow:timer` set to `true` for a
sleep. When a call claims `<parent>/<seq>` and a child already exists there,
the engine compares the two before using the child in any way. The same check
runs on the child returned by an idempotent `promise.create`.

A mismatch raises `NondeterminismError` (from `durable_nats_sdk.errors`),
which carries `child_id`, `expected` (the identity stored on the child) and
`found` (the identity of the current call):

```python
from durable_nats_sdk.errors import NondeterminismError

try:
    ...
except NondeterminismError as err:
    print(err.child_id, err.expected, err.found)   # root/0 fn:charge timer
```

This is not a failure of the workflow. The engine never rejects or resolves
the stored child, workflow code cannot swallow the error with `except
Exception`, and an inline child that diverges propagates the error to its
parent unchanged. The worker releases the task without consuming the retry
policy and logs the task ID, child ID, expected and found identities at error
level, so a corrected deploy resumes the run where it stopped.

Children written before identity tags existed carry no identity and are not
checked.

### Argument and unconsumed-journal checks

A `step`, `lfc`, or `detached` child also records the arguments of the call in
the `workflow:args` tag: the lowercase hex SHA-256 of the canonical JSON of
`{"args": [...], "kwargs": {...}}` (sorted keys, no whitespace, hashed before
any encryption so equal values always give the same digest). When a stored
child carries the tag and the digest of the current call differs, the engine
raises `NondeterminismError` with `kind == DivergenceKind.ARGS`, and
`expected` and `found` hold the stored and current digests. The identity check
runs first. Children without the tag, and `sleep`, `now`, `random`, version and
in-flight markers, are not checked.

When a durable function returns or raises and the journal still holds children
past the last sequence position it claimed, the engine raises
`NondeterminismError` with `kind == DivergenceKind.UNCONSUMED`. `child_id` is
the first unconsumed child, `expected` is its ID and identity, and `found` is
`"returned"`. Version and in-flight markers are not part of the journal length
and never trigger it. The check is skipped when the function ended because an effect failed with a server, network, or timeout error: that error is reported as itself and the task is retried. The worker treats both kinds like an identity mismatch:
it releases the task, settles nothing, and consumes no retry.

## Interrupted effects

Functions are idempotent by default: an interrupted attempt is simply run
again. Register a function with `idempotent=False` when running it twice is
unsafe:

```python
worker.register("charge_card", charge_card, idempotent=False)
```

For such a function, an attempt that started and left no recorded outcome is
reported as `EffectInterruptedError` instead of being run again. The error
carries `child_id`, and is raised for any rejected child whose value has the
header `workflow:error` equal to `interrupted`:

```python
from durable_nats_sdk.errors import EffectInterruptedError


def checkout(ctx: Context, order: str):
    try:
        return (yield ctx.step(charge_card, order))
    except EffectInterruptedError as err:
        # The charge may or may not have happened; reconcile before retrying.
        return (yield ctx.step(reconcile_charge, err.child_id))
```

How an interrupted attempt is detected depends on how the function runs:

- **Inline child** (`ctx.step` of a local function): the child promise is the
  marker. If it was already in the journal and still pending when the parent
  reaches it, an earlier attempt opened it and never settled it. The engine
  rejects the child as interrupted without running the function.
- **Task** (a function delivered to a worker on its own task): before running
  it the worker probes `<promise>/inflight/0`, `/1`, and so on. If the last
  marker is still pending, the worker resolves it, fulfills the task as
  rejected with the interrupted value, and does not run the function.
  Otherwise it creates the next marker (which never expires, so it stays
  pending until resolved), runs the function, and resolves the
  marker once the attempt ends.

## Undoing completed steps

When a later step fails, undo completed work with a compensating step. The
engine throws a rejected child into the generator at the `yield`, so an
`except` around the failing step can continue with the cleanup. The following
workflow reserves a seat, charges a card, and releases the seat when the charge
does not complete:

```python
def booking_workflow(ctx: Context, request: dict[str, str]) -> dict[str, object]:
    card = request["card"]
    reserve_key = f"{ctx.corr_id}/reserve"
    charge_key = f"{ctx.corr_id}/charge"
    release_key = f"{ctx.corr_id}/release"

    reserved_seat = yield ctx.step(
        reserve_seat,
        {"key": reserve_key, "seat": "12A"},
    )
    try:
        receipt = yield ctx.step(
            charge_card,
            {"key": charge_key, "seat": reserved_seat, "card": card},
        )
    except (EffectInterruptedError, ValueError) as err:
        if isinstance(err, EffectInterruptedError):
            charged = yield ctx.step(reconcile_charge, {"key": charge_key})
            if charged:
                return {
                    "status": "booked",
                    "seat": reserved_seat,
                    "reconciled": True,
                }
        yield ctx.step(
            release_seat,
            {"key": release_key, "seat": reserved_seat},
        )
        return {
            "status": "cancelled",
            "seat": reserved_seat,
            "seatReleased": True,
        }
    return {"status": "booked", "seat": reserved_seat, "receipt": receipt}
```

The executable workflow and fake provider are in
[`tests/test_booking_compensation.py`](../tests/test_booking_compensation.py).

For engine-visible compensation, use `ctx.compensate(...)` with a
`CompensationPlan` instead of hand-written cleanup steps. The engine persists
the plan, action outcomes, and interventions, and the root keeps the original
failure after the actions finish. See
[Durable run compensation](compensation.md) and the
[booking compensation sample](samples/booking-compensation.py).

Required cleanup is a recorded step in an `except`. A `ctx.detached()` child is
not a cleanup mechanism: the run does not wait for it or observe its failure,
so the run can finish as cancelled while the seat is still reserved. On a local
network the child can start after the run has finished. Use a detached child
only for work whose outcome the run does not depend on.

Each external effect takes an idempotency key derived from the run and step
identity, such as `<run_id>/charge`. A replacement worker may reach the provider
again after a crash, and the provider uses that key to deduplicate the effect.
Register the charge with `idempotent=False` so an interrupted attempt raises
`EffectInterruptedError` instead of charging again.

An `EffectInterruptedError` means the effect may have happened. Reconcile with
the provider by idempotency key, and release only when the provider reports
that the charge did not happen. Treating an interrupted charge as a plain
decline can release a seat that was paid for.

A `finally` block is not a durable cleanup surface. At suspension the engine
closes the generator. If `finally` yields a step, Python raises
`RuntimeError: generator ignored GeneratorExit`; the step is not dispatched, and
the attempt fails. A later replay can still run that `finally` on the success
path, so the release can happen for a paid booking. Required cleanup belongs in
an `except`.

The SDK does not provide a structured hand-off to a person: reconciliation is
an ordinary step, with no built-in escalation queue. Cancellation does not
execute compensating steps; it interrupts an open compensation record, which
then needs effect reconciliation.

## Versioning code changes

`ctx.version(change_id, latest)` tells a run which version of a code change to
follow, so a deploy that adds or reorders calls does not diverge runs already
in flight. `latest` is a positive integer; `0` means the code as it was before
the change existed. Yield the effect:

```python
def onboard(ctx: Context, user: str):
    v = yield ctx.version("send-welcome-email", 1)
    yield ctx.step(create_account, user)
    if v >= 1:
        yield ctx.step(send_welcome_email, user)
```

The decision is made once and persisted in a marker promise at
`<parent>/version/<change_id>`, created with the decided version as its param
and then resolved with it. If a crash left the marker pending, the next attempt
resolves it with the version from its param. Later attempts read the same
answer:

1. A resolved marker returns its stored value.
2. Otherwise, if the current sequence position is below the journal length,
   the run already went past this point under old code and the version is `0`.
3. Otherwise the run reaches the point for the first time and the version is
   `latest`.

Failing to read or write a marker raises `StoreUnavailableError` (from
`durable_nats_sdk.errors`); the worker releases the task without consuming the
retry policy, as it does when the journal cannot be loaded.

A call that fails with a `ServerError`, `ConnectionError`, `TimeoutError` or
`nats.errors.Error` aborts the attempt. If the function catches the failure and
returns or raises something else, the engine raises `AttemptAbortedError` (a
`StoreUnavailableError`) instead, so the worker releases the task without
settling it or consuming the retry policy. Other `OSError`s, such as
`FileNotFoundError`, are function failures.

Markers never consume a sequence number, so adding a `ctx.version` call does
not shift the IDs of existing children. Once no run that can return `0` is
still in flight, delete the `0` branch and then the call itself.

## Recorded time, randomness, and UUIDs

A workflow body is replayed from the start on every attempt, so reading the
clock or a random number directly gives a different answer each time. Ask the
context instead and yield the effect:

```python
def reminder(ctx: Context, user: str):
    started_at = yield ctx.now()     # integer milliseconds since the Unix epoch
    jitter = yield ctx.random()      # float in [0, 1)
    request_id = yield ctx.uuid()    # RFC 4122 version 4 UUID string
    yield ctx.sleep(60 + jitter * 10)
    yield ctx.step(send_reminder, user, started_at, request_id)
```

Each call claims the next sequence number and is journaled as an ordinary
child promise at `<parent>/<seq>`, created and resolved inline by the worker
in the same attempt. Its `workflow:fn` tag is the reserved name
`durable-nats:now`, `durable-nats:random`, or `durable-nats:uuid`, so the
identity check applies: replacing a `ctx.now()` with a step at the same
position raises `NondeterminismError`. Registering a function whose name starts
with `durable-nats:` raises `ValueError`.

See [determinism.md](determinism.md) for a safe recorded UUID, an unsafe
ambient `uuid.uuid4()`, a helper-hidden value that only replay diagnoses, and
a supported nested child workflow.

## Linting for nondeterminism

`python -m durable_nats_sdk.lint <paths>` statically reports direct
nondeterministic calls inside workflow bodies, with the location and the
suggested replacement:

```text
app/flows.py:12:15: time.time in workflow 'reminder' is nondeterministic (wall clock); use yield ctx.now()
```

Workflow bodies are found by the SDK's own idioms: generator functions whose
first parameter is annotated `Context` (or is named `ctx`), and functions
passed to `Worker.register`. Nested functions are not scanned, since a step
may do nondeterministic work. Reported calls cover wall and monotonic clocks,
`datetime` now, utcnow and today, `random`, `uuid.uuid1` and `uuid.uuid4`,
`os.environ` and `os.getenv`, `open`, `requests`, `httpx` and `urllib`, and
`time.sleep` or `asyncio.sleep`. UUID findings point at `yield ctx.uuid()`;
clock and random findings point at `ctx.now()` and `ctx.random()`.

The lint warns and exits `0` by default; `--strict` exits `1` when anything is
reported or a file cannot be parsed. To opt a function out, put a
`# durable-nats: allow-nondeterminism` comment on its `def` line (any line of
a multi-line signature works):

```python
def legacy(ctx: Context):  # durable-nats: allow-nondeterminism
    ...
```

The same check is available as `lint_source` and `lint_paths` in
`durable_nats_sdk.lint`.

## Failure handling

When a child promise is rejected (e.g., because the child function raised an
exception), the engine throws a `ValueError` into the parent generator at the
`yield` boundary. The parent can catch it:

```python
def safe_workflow(ctx: Context, x: int):
    try:
        result = yield ctx.step(risky_step, x)
    except ValueError as exc:
        # exc.args[0] contains the rejection reason string
        result = -1
    return result
```

If the parent does not catch the `ValueError`, it propagates out of the
generator and the worker rejects the parent promise too.

## Nested generator workflows

Generators can call other generators through LFI. The engine recursively drives
the inner generator:

```python
def inner(ctx: Context, x: int):
    a = yield ctx.step(double, x)
    return a + 1


def outer(ctx: Context, n: int):
    # inner is driven as a nested coroutine engine; its child IDs are
    # "<outer_promise_id>/0/0", "<outer_promise_id>/0/1", etc.
    result = yield ctx.step(inner, n)
    return result * 2
```

Each nested engine starts its own sequence counter at 0, so child IDs are
prefixed with the parent's ID:

```
outer promise: "wf-outer"
  inner call:  "wf-outer/0"
    double:    "wf-outer/0/0"
```

## Full generator workflow example

```python
import asyncio
from durable_nats_sdk import Client, Context, ExponentialRetry


def fetch(ctx: Context, url: str) -> dict:
    # Simulate an HTTP call
    return {"data": len(url)}


def transform(ctx: Context, raw: dict) -> dict:
    return {"processed": raw["data"] * 2}


def pipeline(ctx: Context, url: str):
    raw = yield ctx.step(fetch, url)
    yield ctx.sleep(0.5)                  # durable pause
    processed = yield ctx.step(transform, raw)
    return processed


async def main() -> None:
    async with Client.local(group="pipeline") as client:
        worker = client.worker()
        worker.register("fetch", fetch)
        worker.register("transform", transform)
        worker.register(
            "pipeline",
            pipeline,
            retry=ExponentialRetry(max_attempts=2, base_delay_ms=50.0),
        )

        wt = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("pipe-1", "pipeline", ["https://example.com"])
        result = await handle.result()
        print(result)   # {"processed": 46}

        wt.cancel()


asyncio.run(main())
```
