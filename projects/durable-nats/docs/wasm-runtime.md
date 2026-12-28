# Wasm runtime

The [Wasm worker prototype](../runtimes/wasm-worker) runs guests under Wasmtime and journals host calls through the Rust SDK. See [Replay a Wasm run offline](how-to/replay-a-wasm-run.md) for capture and debugging, [determinism](./determinism.md) for the execution model, and [replay semantics](./replay-semantics.md) for SDK behavior.

## Architecture

The runtime is one more worker kind that speaks the workflow protocol, next to the language SDK workers. The server, the promise and task model, and the SDKs do not change.

```
  wasm worker                                durable-nats server
  ┌────────────────────────────────┐         ┌────────────────────┐
  │ Wasmtime store (one per attempt)│         │ promises / tasks / │
  │   guest module, host imports   │ acquire │ schedules          │
  │            │                   │ promise │ JetStream KV       │
  │   host-call layer = SDK Context├────────►│                    │
  └────────────────────────────────┘         └────────────────────┘
```

- A run is an ordinary root promise whose function name resolves to a guest module instead of a registered closure.
- Each attempt instantiates the module in a fresh store and calls its entry point from the top, the same re-run-from-the-top model the SDKs use. Guest state lives in locals and linear memory and is rebuilt by replay; there is no snapshot.
- Every host import is implemented on top of the SDK `Context`, so sequencing, journal loading, identity checks, suspension, and release-on-divergence are the code paths the language SDKs already exercise. The worker adds only the sandbox and the import table.
- Lease handling, heartbeats, retries, and the in-flight markers for functions registered as not idempotent come from the existing worker loop. The prototype registers the guest as one function in a `Registry` and lets `process_task` drive it.

## Component interface

Use [`wit/worker.wit`](../runtimes/wasm-worker/wit/worker.wit) for new guests.
The `worker` world imports `durable:nats/workflow@1.0.0` and exports
`run(input: s64) -> s64`. The [Rust guest](../runtimes/wasm-worker/examples/wit-guest/src/lib.rs)
and [Wasmtime host](../runtimes/wasm-worker/src/host/component.rs) generate
bindings from the same file. The host generates the `replay-patch` world,
which includes `worker`, and links its extra `diagnostics` interface only
during [offline patch replay](how-to/replay-a-wasm-run.md).

Pass the finished component bytes to `WasmWorker::new`. The worker and debugger
detect the binary format and use the same digest, fuel, memory limits and
journal rules. Keep the original bytes for each pinned run. Converting a core
module to a component changes its digest. Neither linker supplies WASI.

Components pass strings and byte lists directly. `try-call`, `rpc`,
`await-child` and `external` return typed results. `detached` returns the
handle string. Pass JSON array text to `rpc` and `detached`. The component
linker checks the imported types before running the guest.

### Recover an interrupted HTTP request

Call `next-provider-key()` immediately before `http`. The key uses the SDK's
origin, root run and next child ID. Reading it leaves the sequence unchanged.
A timer, another child or a batch flush can advance that position. Keep the
original key in a guest variable and send it in the provider's request body
or URL. The host does not add a header.

- A response carries a status and body, including for HTTP errors.
- A `denied` error means policy blocked dispatch. A transport failure can
  leave the provider outcome unknown.
- A `response-too-large` error means the provider received the request but
  its reply exceeded the body cap. The inventory guest looks up the original
  key before reporting whether the reservation exists.
- An interrupted attempt carries the child ID. The host will not resend that
  request. The guest can reconcile with a new read-only call using the saved key.

The inventory example sends `<key>:<quantity>` and expects a matching receipt.
It retries a failed read once on transport failure. It returns the quantity
on confirmation, `-2` for invalid input or a denied dispatch and `-1` for an
unconfirmed reservation, including an expired reference. A missing receipt
does not authorize another write. A real provider must support lookup by the
reference and define how long it retains it.

### Build and test the Rust component

From `projects/durable-nats`, use the repository Rust toolchain with the
`wasm32-unknown-unknown` target, `wasm-tools`, `protoc` and Docker.

```sh
cargo build --locked --bin durable-nats
cd runtimes/wasm-worker
(
  cd examples/wit-guest
  cargo build --release --target wasm32-unknown-unknown --lib --example checkpoint
  wasm-tools component new target/wasm32-unknown-unknown/release/wit_guest.wasm -o target/wit-guest.wasm
  wasm-tools component new target/wasm32-unknown-unknown/release/examples/checkpoint.wasm -o target/checkpoint.wasm
  wasm-tools component wit target/checkpoint.wasm
)
cargo test --example checkpoint_latency -- --ignored
cargo test --test component_test --test component_http_test --test process_recovery_test \
  -- --include-ignored --test-threads=1
```

The [component HTTP tests](../runtimes/wasm-worker/tests/component_http_test.rs)
cover interruption by dropping the first task after dispatch and explicitly
releasing its lease. The [process recovery test](../runtimes/wasm-worker/tests/process_recovery_test.rs)
kills a worker after the simulated provider accepts the reservation. A
replacement process must recover through lease expiry, look up the original
key and finish without a second POST. The test checks that a matching
receipt returns the quantity and an expired receipt returns `-1`. It
replays both outcomes offline. Both tests use the built component, a real
broker and the engine.

### Application checkpoints

Use `WasmWorker::checkpoint_registry` for a component that can rebuild its
state from a signed 64-bit value. Rust workflows can opt in with
`RegistrationOptions::new().application_checkpoints()` and save serializable
state. Keep the schema and the meaning of each saved value stable across
attempts. Deploy a compatible worker before starting a guest that imports
these functions.

Call `restore-checkpoint` before other workflow imports. Start from the
beginning when it returns none. Otherwise resume immediately after the work
represented by the saved state. Call `checkpoint` only after the represented
effects have settled. For example, the [counter guest](../runtimes/wasm-worker/examples/wit-guest/examples/checkpoint.rs)
saves its completed count and uses it as the input to the next call.
A checkpoint preserves application data only. Memory, locals and pending
operations remain the guest's responsibility.

When a signed integer cannot hold the state, import `byte-checkpoint` and use
its `save` and `restore`. The same rules apply. A run must use one interface
throughout. Changing a guest from one to the other changes its journal.

- **Schema version.** The guest sets `schema-version` and receives it back
  from `restore`. Trap on a version the guest cannot decode instead of
  starting over. The run is rejected if the checkpoint is its last journal
  entry. Otherwise the unread entries count as a divergence and the run stays
  pending.
- **Size.** `data` can hold 65,536 bytes. A larger save rejects the root before
  a marker is written. The limit is fixed because the marker stores the encoded
  state twice, at about four times its raw size, and must fit the broker's
  default 1 MiB payload.
- **Storage format.** The worker wraps the state in an envelope with its own
  format number. A worker that finds a format it does not know releases the
  task, so a newer worker can resume the run.

A worker built before this interface cannot instantiate a guest that imports
it, and rejects the root. Existing guests keep working unchanged.

Each marker consumes one journal position. The worker searches for resolved
markers by parent and function, reads the newest by numeric position, then
loads the remaining children. Search scans the origin's promises and returns
matching markers in pages. Keep state small and measure with representative
origin sizes. A pending marker remains in the tail for retry. Live recovery
trusts the saved prefix and checks the tail. Offline replay checks the whole
history. Ordinary registrations still load every child.

The Rust worker requests up to 32 consecutive children per `promise.get`
on both NATS and Connect. The engine reads them from one origin state and
stops at the first gap. It limits the engine response to 128 KiB when
adding children. A larger first child still uses the ordinary single read.
The worker keeps reading from the next position until it gets a 404, so
short pages and engines that return one child at a time are safe.

For workflows like the 200-call counter, start with a checkpoint every
50 settled effects if recovery latency matters. The counter saves progress
at 50, 100 and 150, leaving 50 effects to replay after the last marker.
Keep checkpoints disabled if the guest cannot reconstruct its state.
Batch reads work in either case.

### Measure recovery locally

[Build the engine and Rust components](#build-and-test-the-rust-component)
first. Rebuild the counter after changing its Rust source or the worker WIT.
From `runtimes/wasm-worker` run
`cargo run --example checkpoint_latency -- 3` with Docker available.
Each round uses a fresh local JetStream broker per transport and rotates the
order of disabled, 50-entry and 100-entry checkpoints. Each case uses a fresh
origin and the same component. The counter omits a redundant final checkpoint.

The JSON lines report the component hash (`guest`), execution including journal writes (`write_us`)
and recovery through task acquisition, journal loading, guest replay and
root settlement (`resume_us`). The harness discards the first execution
result after 200 calls and verifies that recovery returns 200 without
repeating any child effect. It reuses the compiled component and connection.
This simulates loss before settlement and excludes process startup, delivery
delay and lease expiry.

For a paired comparison, build the baseline and changed engine with
`cargo build --release --locked --bin durable-nats` and keep both binaries.
Build the worker example once with
`cargo build --release --locked --example checkpoint_latency` in
`runtimes/wasm-worker`. Run
`DURABLE_NATS_E2E_BINARY="$engine" target/release/examples/checkpoint_latency 1 "$round"`
from that directory with each engine's absolute path. The optional second
argument selects the starting round. Use rounds 0, 1 and 2, running the
baseline first in even rounds and the changed engine first in odd rounds.
Each pair uses the same transport and checkpoint order.

#### Choosing a checkpoint interval with batch reads

The Rust counter ran on a shared macOS host with a local JetStream broker,
one partition, two Tokio threads and tracing disabled. The release workers
used the same batch-capable engine. The sequential worker requested one
entry at a time. The other requested up to 32. Each pair used the same
checkpoint order, alternating which worker ran first across six rounds.

| Transport | Checkpoint interval | Sequential median recovery (ms) | Batched median recovery (ms) |
|---|---|---:|---:|
| NATS | Off | 335.4 | 26.4 |
| NATS | 50 | 89.2 | 22.6 |
| NATS | 100 | 181.9 | 30.1 |
| Connect | Off | 317.8 | 23.7 |
| Connect | 50 | 85.5 | 16.0 |
| Connect | 100 | 164.3 | 22.7 |

Batching reduced recovery time in every matched trial. The 50-effect
interval had the lowest median recovery time on both transports. It also
adds marker writes during normal execution. Measure both phases with
representative state sizes and concurrency before setting a latency budget.

#### Earlier counter measurements

The following release and debug measurements used the earlier handwritten
WebAssembly counter. Rerun both engines with the same Rust component for
a new comparison.

#### Release builds with the shared request executor

Both adapters use the same cache policy. A journal read starts from
JetStream KV because a cached response has no revision check. Writes can
reuse state and must pass a revision check. Reads still run expiration
and outbox processing. A change during a read follows the normal write path.

[Release samples and binary hashes](../conformance/latency/wasm-executor.json)
compare the previous engine at `e7221bd620` with the shared executor on
a shared macOS arm64 host. Each cell is median recovery time in milliseconds
over three serial rounds. The write measurements are in the sample file.

| Transport | Interval | Previous | Shared executor |
|---|---:|---:|---:|
| NATS | Off | 1811 | 1870 |
| NATS | 50 | 295 | 910 |
| NATS | 100 | 531 | 1561 |
| Connect | Off | 938 | 1064 |
| Connect | 50 | 547 | 198 |
| Connect | 100 | 944 | 592 |

Run `target/release/examples/checkpoint_latency 4 --compare "$before" "$after"`
to compare native recovery under simultaneous load. Both engines run on
separate brokers with fresh origins and wait for each other just before
recovery. This mode reuses the brokers across rounds.

| Interval | Previous median (ms) | Shared executor median (ms) | Faster pairs | Median paired reduction |
|---|---:|---:|---:|---:|
| Off | 1825 | 1720 | 3 of 4 | 4.7% |
| 50 | 1491 | 957 | 2 of 4 | 9.9% |
| 100 | 1185 | 1142 | 3 of 4 | 3.8% |

The last column takes the median of the percentage reduction within each
pair. Across all pairs the median reduction was 4.7%. The serial and paired
results disagree. Other validation overlapped the first serial round and
a separate read probe overlapped the start of paired recovery. The shared
executor eliminates a redundant dispatch, but these runs cannot establish
a production speedup or a preferred checkpoint interval.

#### Earlier debug build

[Raw samples and binary hashes](../conformance/latency/wasm-checkpoints.json)
for the debug build on December 20, 2026. Each row summarizes three trials
in milliseconds. This workload measures the Wasm counter separately from
the Python latency matrix.

| Transport | Interval | Median write | Median recovery | Recovery range |
|---|---:|---:|---:|---:|
| NATS | Off | 5672.6 | 4050.1 | 4015.5 to 4064.6 |
| NATS | 50 | 5683.1 | 1067.9 | 1040.6 to 1337.6 |
| NATS | 100 | 5888.9 | 1910.5 | 1833.4 to 2796.4 |
| Connect | Off | 7227.9 | 2909.6 | 2364.5 to 3088.4 |
| Connect | 50 | 7798.8 | 717.6 | 683.7 to 1237.7 |
| Connect | 100 | 7439.9 | 1546.5 | 1322.6 to 2276.5 |

Saving every 50 calls gave the fastest recovery in each round. The last
marker covered 150 calls, leaving 50 to replay. Saving every 100 left 100.
Write times varied, including a 23.64 s Connect trial at interval 100.
This small local sample cannot establish production tail latency or the
cost of searching a busy origin.

## Core module compatibility

Existing core modules import functions from `durable` and export `run`.
Their pointer and length arguments and outcome buffer retain the original
calling convention. The table describes that interface.

| Import | Meaning | Journal entry |
|---|---|---|
| `now` | Wall-clock milliseconds | Fine-grained, stored in a batch, identity `durable-nats:now` |
| `random` | Float in [0, 1) | Fine-grained, stored in a batch, identity `durable-nats:random` |
| `call` | Run a child function by name, await its result; a failure ends the attempt | Coarse child, identity is the function name |
| `try_call` | Same, but a rejected child returns `-1` and the message is read from the outcome buffer | Same coarse child |
| `sleep` | Durable timer | Coarse child with `workflow:timer` equal to `true` |
| `version` | `ctx.version` for a change id, returns the version number | Marker promise `<run>/version/<change_id>` |
| `http` | HTTP request as a coarse effect, returns the status or `-1` | Coarse child of the reserved function `wasm-worker:http` |
| `rpc` | Call a child function by name with a JSON array of arguments and await it; returns `0` with the result JSON, or `-1` with the rejection text | Coarse child, identity is the function name, carries the args digest |
| `detached` | Start a child by name without awaiting it; returns `0` and leaves the handle id in the outcome buffer | Coarse child, created and not awaited |
| `await_child` | Await a handle from `detached` (or any promise id); same `0` or `-1` result shape as `rpc` | Sequenced wait marker and existing promise |
| `external` | Create or reference an external promise by id and await it; same result shape | Sequenced wait marker and external promise |
| `outcome_len`, `outcome_read` | Read the body, failure message, result JSON, handle id, or error text left by the last `try_call`, `http`, `rpc`, `detached`, `await_child`, or `external` | None, a view of the stored child value |

Engine configuration also removes nondeterminism the import table cannot: NaN bit patterns are canonicalized, relaxed SIMD is disabled, and threads are not compiled in. Resource limits are covered below.

## Mapping host calls to the journal

Every host call goes through the matching `Context` method, so it inherits the rules in [`replay-semantics.md`](./replay-semantics.md) without a second implementation.

- **Identity.** Coarse host calls claim `<run>/0`, `<run>/1`, and so on. Fine-grained calls take no sequence number; they live in the batch of the coarse child that follows them. A guest that calls `random` where the batch holds a `now` fails with the SDK nondeterminism error naming `<child>#journal/<index>` and both identities, and the worker releases the task instead of settling it.
- **Arguments.** For `call`, the guest passes arguments as values the host encodes. `call` goes through the SDK step path, so the child carries the `workflow:args` digest of the encoded arguments and a guest that calls the same function with different arguments at the same position diverges instead of replaying the stored result.
- **Interrupted.** In a core module, a child function registered as not idempotent goes through the existing in-flight rules; the `http` function is registered that way, so a child left open by a dead attempt is reported as interrupted and the request is not sent again. `call` lets the SDK error end the attempt. `try_call` and `http` turn a stored rejection or transport failure into a return value the guest can branch on; suspension, nondeterminism, interruption, and transient errors still end the attempt.
- **Versioning.** `version` maps to `ctx.version`, the existing marker promise `<run>/version/<change_id>` with the same three-case rule: a fresh run records the latest version the guest passes, a run whose journal already went past that point under old code gets `0`, and a recorded marker replays. Code identity is a second, coarser axis: the module hash, below.
- **Suspension.** When `sleep` or a remote `call` suspends the task, the host returns a trap to unwind the guest, hands the SDK suspension error back to the worker unchanged, and the worker treats it as a suspension. The guest never observes it. On resume the module is instantiated again and replays to the frontier.
- **Errors from the host.** The original SDK error is kept beside the trap and returned in place of it, so nondeterminism, transient, and suspension errors keep their distinct handling in the worker.

### Child runs, detached starts, and external promises

In core modules, `rpc`, `detached`, `await_child`, and `external` take pointer and length pairs for UTF-8 strings (function name or promise id, and for `rpc` and `detached` the arguments as JSON array text). An empty argument string means no arguments. Arguments that are not a JSON array, or larger than the HTTP `request_cap`, end the attempt as `Terminal` before any child is written. Names and ids are value types in the host (`FunctionName`, `PromiseId`, `JsonArgs`).

Each of these core imports returns `0` on success and `-1` on rejection, with the result JSON or the rejection text in the outcome buffer. A rejection stored by a codec is decoded to its JSON text, so a remote client rejecting with a string or an object reaches the guest as JSON, never as a trap. Suspension, nondeterminism, interruption, transient, and terminal errors still end the attempt, as for `try_call`.

- **`rpc`.** Goes through the SDK step path with the function name as identity and the digest of the encoded arguments, so a changed function or changed arguments at the same position diverges on replay, and a stored outcome is returned without running the function again. A function registered in the worker runs inline and gets no target, so nothing else runs it a second time. An unregistered one is delivered to a worker in the same group and the run suspends until that worker settles the child. The replay kind recorded for it is Rpc.
- **`detached`.** Goes through `Context::detached_with`, which creates the child with the identity, digest, and batch headers and returns without awaiting. The handle is the child id. A replay returns the same handle and creates nothing; a changed function or arguments diverge. The child is addressed to the task's own worker group, so a worker in the group runs it, including one that registers the function the guest worker does not.
- **`await_child`.** Reads the promise by id through `Context::await_handle`. A missing id is `Terminal`. A pending one suspends the run exactly as `sleep` does, with no polling, and the settle resumes it.
- **`external`.** Goes through `Context::external`, which creates the promise with the tag `workflow:external` and the longest timeout, or references an existing one, and then waits as `await_child` does. An id that names an existing promise that is not awaitable externally is `Terminal`. A promise already settled before the guest reaches it returns at once without suspending.
- **Wait identity.** New Wasm roots carry `workflow:wasm-journal=1`. Before `await_child` or `external` the host claims a `durable-nats:flush` child even when the batch is empty. Its `workflow:wasm-wait` param header stores JSON with `kind`, `target` and the zero-based child `sequence`. Older live roots keep their old child numbering for these waits. Offline replay stops at an unmarked wait. [Timed waits](#upgrade-workers-that-run-timed-waits) use a race child instead.
- **Call identity.** The `workflow:wasm-call` param header identifies the import, including the requested milliseconds for `sleep`. This distinguishes a detached start from a blocking call with the same function and arguments.
- **Independent promises.** Replay follows the order of waits in the guest. If B settles before A and the guest waits for A then B, it observes A then B. Duplicate settlements retain the first outcome. The [signal inbox](signal-inbox.md) assigns a cursor per signal name for repeated messages. That cursor cannot order unrelated promise IDs. The markers record observation order across worker replacements, without reconstructing network arrival order.

Routing. Every child a context creates carries `workflow:fn`. A child that is not run inline (a remote `rpc` or any `detached`) also carries `workflow:target` set to `nats://workers.<group>`, the group of the task being run, which is the only form the server delivers. The group subscription is a plain subscribe, so every worker in it receives every execute message. A worker therefore reads the promise before acquiring the task and ignores it when it does not register the function. Arguments of a child a context created are decoded from the param as a list of values.

The SDK gained `Context::external`, `Context::await_handle`, and `Context::detached_with`; the first two did not exist before. The replay mode returns a settled promise's outcome, stops at the frontier for a pending one, and reports a new effect for a missing one.

## Fine-grained values: batched into the next coarse child

One child promise per clock read or random number costs a create and a resolve round trip each. The runtime instead buffers `now` and `random` values and writes them in the param headers of the next coarse child.

Constraint: a value must be durable before anything observes a decision that depended on it. The first observable thing after a fine-grained call is a coarse effect (a child creation, a timer, a task suspension) or completion of the run. Making the buffered values durable atomically with the next coarse effect is as safe as one promise per call.

### Rejected alternative

The task fulfill value is written once, when the run ends. It cannot cover a run that suspends, and `task.suspend` carries no value, so using it would extend a protocol the project tracks.

### What is built

- **Header.** The batch is one header entry, `workflow:journal`, on the `param` of the next coarse child, holding a JSON list of `{k, v}` entries (`now` as epoch milliseconds, `random` as a unit interval). It is a header and never the data, so a remote callee never sees it. The batch and the child are one `promise.create`, so they are atomic with each other. The server treats param headers as opaque; no protocol or server change.
- **Live.** `now` and `random` peek at the next stored child. If none exists they produce a value and append it to the buffer. Before `checkpoint`, `call`, `try_call`, `rpc`, `detached`, `http`, or `sleep` creates its child, the buffer moves into that child's param headers. A suspending `sleep` carries its batch on the timer, so the suspension path flushes too.
- **Replay.** If the next stored child exists, values are served from its batch by index. Values are parsed with exact float round-tripping, so a replayed `random` is bit-for-bit the value the live attempt used. The args digest does not cover the batch: the batch is journal data, not an argument.
- **Divergence inside a batch.** A kind mismatch at an index, a guest that asks for more values than the batch holds, and a guest that reaches its coarse call after consuming fewer values than the batch holds are each a nondeterminism error naming the child (with `#journal/<index>` for a position inside a batch).
- **Cap.** When the buffer reaches the batch cap (default 256), the host forces a flush: a child with the reserved identity `durable-nats:flush`, created and resolved immediately, that carries the batch and nothing else. It takes a sequence number, replays like any child, and a replaying guest that consumes fewer values than a stored flush marker holds diverges on it. A recorded value costs about 34 bytes of header, so a full batch at the default cap is about 9 KB, far under the measured transport limit below.
- **Tail.** Values consumed after the last coarse child ride on the root's resolved value as the same header when the run completes. Offline replay consumes this batch after the last child, including when the root has no children. Missing values stop replay. It never samples a replacement.

### Upgrade workers that run timed waits

The race child for `timed_wait_until` cannot carry buffered `now` or
`random` values. When the buffer is nonempty the host first records a
`durable-nats:flush` child without a `workflow:wasm-wait` header. An empty
buffer adds no child. Older workers and offline debuggers expect the race
at the flush position on marked roots and reject that history, even with
the same guest module.

Drain affected runs on the old workers before switching a group, or start
new runs in a separate group served only by upgraded workers. Upgrade the
offline replay tools and every replacement worker for that group before
accepting new runs. Keep compatible binaries with retained histories.
During rollback, stop new submissions and keep runs that recorded the
flush on upgraded readers until they finish. An upgrade cannot recover
clock or random values an older host omitted from a recorded wait.

### Why it is safe

- **Crash.** An attempt that dies with unflushed values wrote nothing durable that depended on them, so the next attempt regenerates fresh values. A guest that traps after producing values leaves no journal entry, and a later attempt records its own batch.
- **Suspension.** The batch is durable on the suspending child or on a preceding flush before the task suspends.
- **Completion.** Values after the last coarse child influenced only the result, which is written once; the tail copy is informational.
- **Concurrent attempts.** Two attempts that race to create the same child may hold different values. Create is idempotent by id, so the loser reads back the winner's child; the SDK compares the created child's `workflow:journal` header with its own and returns a transient error when they differ, so the loser is released and replays from the winner's batch instead of continuing with values the journal does not hold.

### Measured header limits

Measured with `batch_limits_test` against a real server, a fresh server per probe:

| Path | Largest `workflow:journal` header that round-trips | First failure |
|---|---|---|
| NATS | 1,047,552 bytes | 1 MiB: the client times out |
| Connect-RPC | 1,047,552 bytes | 1 MiB: HTTP 500 |

Those first failures were measured before the server checked the size. The server now rejects them, as described below.

The ceiling is the NATS server's default 1 MiB `max_payload`, which bounds the stored promise state. A guest batch of 2,048 values over NATS and 2,560 over Connect-RPC (70 to 87 KB) round-tripped and replayed identically; larger runs hit the probe's time limit in a debug build before any size limit.

The server compares the encoded state with the connection's `max_payload`, less 256 bytes for the headers JetStream adds to a KV write, before it saves. A request whose resulting state is larger is rejected with status 400 on NATS (Connect-RPC `invalid_argument`) and the message `resulting state of N bytes exceeds the M byte payload limit`. The stored state is unchanged, and on NATS the message is terminated instead of redelivered, so later requests on the partition proceed. A request that is itself larger than `max_payload` never reaches the server: the NATS client times out or the transport refuses it. The batch cap keeps the worker far from that limit.

### Costs and limits

- Param size grows with values between coarse effects; the cap bounds it. Whether every intermediary on the NATS and Connect paths passes the header at the cap size is not measured.
- Child IDs stay positional but fine-grained calls consume none, which differs from `ctx.now()` in the language SDKs. A guest module and a language SDK worker do not share a journal layout, which is already true because a journal is read only by the SDK that wrote it.

## Results, HTTP, and limits

### Result shape

`try_call` returns `0` and writes an `i64` little-endian at the out pointer on success, or `-1` on failure. On failure `outcome_len` and `outcome_read` give the message, which is the stored value of the rejected child, so replay returns the same bytes. This settles the result shape for `call` and `http`; `call` is unchanged for guests that do not handle errors.

### HTTP

The host registers the reserved function `wasm-worker:http` on the guest's behalf (the `durable-nats:` prefix cannot be registered by users). The request is journaled as a child with the `workflow:args` digest of the encoded request, so a replay with a different method, URL, or body diverges. The function is registered as not idempotent. The stored outcome is one of a response (status and body), a transport failure, or a denial, all recorded as data, so a non-2xx status, a refused connection, and a policy denial replay without a second request. The client uses a timeout and ignores proxy environment variables.

**Policy.** `HttpPolicy` is configured with `WasmWorker::http_policy` and denies everything by default. Each `HostRule` is an exact host, optionally with a port (no port means any port), or a leading wildcard such as `*.example.com`, which matches subdomains but not the apex or lookalike suffixes. Only `http` and `https` are accepted.

**SSRF guard.** After the allowlist check the client resolves the host itself and drops loopback, private, link-local (including `169.254.169.254`), unique-local, unspecified, multicast, broadcast, CGNAT, and reserved addresses, including IPv4-mapped and NAT64 forms. If nothing public remains the request is denied. The request is then sent with a client pinned to the validated addresses (`resolve_to_addrs`), so a second lookup cannot rebind the name. IP literals are checked directly. A rule opts out per host with `HostRule::including_private_addresses`, which tests use for a local listener. Rules grant access, so when several rules admit a host the widest scope wins: a narrower rule for the same host never revokes a broader rule's private opt-in. Redirects are never followed: a 3xx is returned to the guest as an ordinary response, so the guest must make a new `http` call, which the policy checks again.

**Caps.** `response_cap` (default 256 KiB) is enforced while streaming: a declared `Content-Length` over the cap is refused before reading, and an undeclared body is cut off at the cap. `request_cap` (default 256 KiB) bounds the request body. Both stay well under the 1 MiB `max_payload`, because the request is stored in the child's param and the response in its value, each larger after base64.

**Denials are results, except an oversize request.** A denied host, a non-public address, an unsupported scheme, and an oversize response are stored as `Denied` outcomes. A core guest sees `-1` and `outcome_read` gives the reason, so it can branch like it does for a transport failure, and the stored outcome replays without consulting the policy again: tightening or loosening the policy never changes what an existing run observes. An oversize request body is different. It cannot be journaled, because the request itself would overflow the stored state, so it ends the attempt as `Terminal` before any child is written, like the other resource limits. It is a function of the policy in force, so changing `request_cap` mid-run can change that outcome.

### Resource limits

- **Fuel.** The engine consumes fuel and each attempt starts with the same budget (default 1e9), counted from the top of the guest. An attempt that replays and one that runs live execute the same instructions up to the frontier, so exhaustion happens at the same point either way. Fuel is deterministic for a fixed Wasmtime version and module; a Wasmtime upgrade can change the cost of an instruction and therefore the exhaustion point of an existing run.
- **Memory.** A resource limiter caps each linear memory (default 64 MiB). A grow past the cap, or an initial memory above it, ends the attempt.
- **Outcome: reject, not release.** Fuel exhaustion, a memory-cap breach, a guest trap, and an instantiation failure are errors that the SDK reports as `Terminal`. The worker rejects the root once, without consuming retries. Releasing would run the same guest against the same journal and fail at the same place forever, because the outcome is a function of the module, the journal, and the limits. The children already journaled stay in place for inspection.
- **Compiled-module cache.** Modules compile once per hash in a shared cache whose engine carries the determinism settings.

## Module identity

`WasmWorker::start` pins the exact input bytes, including whitespace for WAT,
by storing their SHA-256 in the root tag `workflow:module`. The
`workflow:wasm-runtime` tag records the resolved Wasmtime release, host
interface (`durable@1` for core or `durable:nats/workflow@1.0.0` for WIT)
and guest execution limits at creation. The existing protocol carries both
tags. The digest gates live execution. The runtime tag provides
[offline comparison evidence](how-to/replay-a-wasm-run.md#compare-runtimes)
and does not constrain replacement workers.

- Before instantiating, the worker reads the root and compares its tag with the hash of the module it holds. A mismatch is refused with a transient error: the task is released without consuming a retry, so a worker that holds the right module can pick it up, and the journal is untouched. A failure to read the root for the check is also transient, so a resumed run is released for retry and never reported as a divergence. This is proven by the prototype.
- A root without the tag is accepted, so runs started by other means still work. Keep legacy roots on their original deployment until they finish. The local digest router admits only pinned roots.
- Only the [offline debugger](how-to/replay-a-wasm-run.md) accepts a patch. The live worker has no pin override. The debugger checks the original hash, replays the original, and compares the patch only after a matching result, reproduced failure or pending wait.
- The operator supplies the module store and selects the bytes for each worker. A version marker preserves a recorded branch choice within a guest. It cannot authorize a different digest for a pinned run.

### Roll out and roll back a guest

Keep the exact guest bytes for each release in a store keyed by SHA-256.
Retain the compatible host and its configuration alongside each guest.
Verify the digest after retrieval, before starting the worker. Keep both
releases available while either has runs that can resume.

When rolling back, direct new starts to the prior release. Runs started
during the rollout still need the newer guest. If a worker releases a task
because its digest differs, read `workflow:module` on the root and restore
capacity for that digest. Repeated delivery to the wrong worker cannot
make progress. Leave the original pin and journal intact.

Before retiring an artifact, check for pending runs that reference it,
including suspended runs. Keep a copy for as long as retained histories
need offline replay. Use the [release rehearsal](release-gate.md#verify-opt-in-wasm-support)
to check recovery in both directions.

## Host choice

The worker embeds Wasmtime 47 with asynchronous host functions.

- The worker needs per-attempt control of the store, async host functions that borrow the SDK `Context`, and the ability to unwind a guest with a trap when the task suspends. An embedded engine provides these directly. A component host such as wasmCloud owns invocation, scheduling, and its own NATS wiring, which overlaps with the worker loop here (lease, heartbeat, acquire) and would make the host-call layer a plugin inside a scheduler that was not designed around replay.
- Both guest formats use the same SDK context. Component bindings handle argument conversion and the core linker adapts the original ABI.
- Determinism knobs (NaN canonicalization, no relaxed SIMD, no threads) are engine configuration, which is simplest to guarantee when the worker builds the engine itself.

## What the tests prove

Unless noted, these run against the in-process local network.

- `now`, `random`, `call`, and `sleep` journal as described; fine-grained values ride in the next coarse child's header and take no sequence numbers.
- Replay yields identical values and adds no journal entries. Divergence is detected for a swapped kind inside a batch, for fewer values than the batch holds, and for more values than it holds.
- A guest that traps before any coarse call leaves no journal entry, and a later attempt records its own batch.
- Batch cap: three values at a cap of two produce a flush child and a call child, replay identically, and diverge on the flush child when the guest consumes fewer values.
- A sleep carries its batch on the timer and resume replays it. A completed run carries its tail on the root value.
- `version` records the latest for a fresh run, gives `0` to a run already past the change, and replays.
- `http` journals once, replays without calling the client again, diverges on a different URL, records a transport failure and a non-2xx status as results, reports a child left open as interrupted without sending, and works with the default client against a local listener. No test reaches an external network.
- HTTP policy (`http_policy_test` against the default client, plus worker tests): no rules denies every host, an unlisted host is denied before any lookup, wildcard and port rules match only what they should, a name resolving to loopback and a list of private, link-local, metadata, mapped, and NAT64 literals are denied without a connection, the private opt-in reaches a local listener, a declared and an undeclared oversize response are refused (the latter while streaming), a response exactly at the cap is returned, and a redirect is returned as data without contacting its target. At worker level, denials and oversize responses are journaled and replay identically, loosening the policy after a denial and tightening it after a response both replay the stored outcome without a request, and an oversize request body is `Terminal` with no child written.
- `try_call` returns the value, returns the stored rejection message identically on replay, and does not hide a remote suspension.
- Fuel exhaustion, a memory-cap breach (grow loop and initial memory), and a guest trap are `Terminal`; the root is rejected after one task run with its earlier child kept; fuel used is equal live and on replay.
- The module cache compiles identical bytes once and different bytes separately.
- A core module importing outside `durable` fails to instantiate before any write. The module hash is recorded on the root, and a different module is refused before anything is written.

Against a real server, over both NATS and Connect-RPC, `live_wasm_test` proves that a batch is stored on the call child, that a sleep suspends and resumes from the stored batch, that a replay with a different guest diverges on the stored batch, and that completion carries the tail on the root value.

Child runs (`child_runs_test`, in-process): for `rpc`, a first run that journals identity and args digest, a replay that does not run the function again, divergence on a changed function and on changed arguments, a rejection and a codec-encoded rejection as data, a remote child that suspends and resumes, and bad or oversize arguments as `Terminal` with no child written. For `detached`, the handle and a pending child, replay without a second child, and divergence on a changed function or arguments. For `await_child`, suspend and resume, a rejected handle as data, and a missing handle as `Terminal`. For `external`, suspend then resolve then resume, a promise settled before the guest reaches it, a rejection as data, and a non-external promise as `Terminal`. The flush marker before a wait replays exactly, and a patched guest that replaces the wait after a flush diverges on the marker. The SDK `external_promise_test` covers `external`, `await_handle`, and `detached_with` including the replay modes.

Against a real server, over both NATS and Connect-RPC, `live_child_runs_test` proves two workers in one group, where the guest worker does not register the called functions: a guest `rpc` delivered to the second worker, an `rpc` to a locally registered function that runs inline without a target, an `rpc` with several arguments, a detached start run by the second worker, a detached start of a locally registered function delivered and run, a detached handle awaited with no manual settle, and an external promise that a `PromiseClient` resolves and another that it rejects.

The live tests use Docker by default and require a built server (`cargo build`
in `projects/durable-nats`, or `DURABLE_NATS_E2E_BINARY` pointing at a binary). They are
skipped by default. From `runtimes/wasm-worker`:

```sh
cargo test --test live_wasm_test -- --include-ignored
cargo test --test live_child_runs_test -- --ignored --test-threads=1
cargo test --test guest_rollback_test -- --ignored --test-threads=1
cargo test --test batch_limits_test -- --ignored --nocapture --test-threads=1
```

The child-run fixture accepts an owned external broker when Docker networking
is unavailable. Set `DURABLE_WASM_LIVE_NATS_URL` to its literal-loopback NATS
URL and `DURABLE_WASM_LIVE_MONITOR_URL` to its HTTP monitoring URL. The broker
must already have JetStream enabled. The fixture still starts an isolated
`durable-nats connect-serve` process against that broker and tears it down when
the test exits. This hook proves the selected broker path without changing the
default Docker fixture or establishing the intended deployment profile.

The limits run starts a server per probe and takes about eleven minutes.

The SDK tests cover the header-bearing `step_with`, `sleep_with`, and `flush`, their replay and divergence, the transient error on a header mismatch, and `Terminal` rejecting without a retry.

`live_wasm_test` and `live_child_runs_test` export real NATS and Connect-RPC runs and replay the captures after the server fixture is dropped.

The [guest rollback test](../runtimes/wasm-worker/tests/guest_rollback_test.rs)
suspends two WIT components on the same external promise over each transport.
It delivers each resumed task to the wrong guest first. The task returns to
pending with a new version, no charged retry and an unchanged journal. Each
pinned guest then returns its own result. Offline replay matches the original
bytes and rejects the other digest. The test selects workers through the SDK,
so deployment routing still needs a separate rehearsal.

The [concurrent batch test](../runtimes/wasm-worker/tests/batch_race_test.rs)
holds two creates for the same child until each guest has sampled its own
clock and random values. The losing attempt sees the pending child first
and stops before the effect. A fresh worker reuses the retained batch and
result. This test controls SDK delivery in process. Broker redelivery and
lease races require separate evidence.

## Release policy for this prototype

Use these constraints when qualifying the local deployment. They preserve the
existing guest ABI. See the [rehearsal and measurements](wasm-release-evidence.md)
for the tested limits.

- Start new Wasm roots with a pin. Isolate older unpinned roots on their
  original worker and retain its bytes. If the bytes cannot be identified,
  stop routing that run and reconcile its effects before migration.
- A function child can run different code from its caller. It keeps its
  function, arguments and group, without inheriting the caller's module
  digest. To run another independently pinned guest, start a separate pinned
  root. Never repoint a pending run on the strength of a version marker.
- Keep fuel and memory limits hard. Preserve recorded effects on rejection.
  Qualify each runtime against retained histories at the same limits before
  changing engines. A single passing boundary gives no universal fuel margin.
- Keep HTTP responses bounded. After an oversized write response, look up
  the provider receipt before any retry. Do not copy a large body to external
  storage implicitly. HTTP arguments use sorted JSON keys. Replay also checks
  the earlier method, URL and body order against the same request.
  Before writing sorted HTTP records, retain a rollback worker and debugger
  that read both orders. An older build that only reads declaration order
  can reject a sorted record even with the correct guest. Route affected
  runs to a compatible worker and keep the journal intact.
- External waits expose `timed-wait-until(id, deadline)` in the WIT workflow
  interface. `deadline` is an absolute Unix-millisecond `s64`, and the race is
  recorded by the SDK's durable race choice. A reply, a deadline, or a
  `rejected_canceled` promise settlement is replayed as the same guest result
  after worker replacement. A late reply cannot reopen the wait. The losing
  external promise remains untouched, so ending the root does not undo a
  provider operation.
- Guests can call `is-canceled()` to read the current worker cancellation
  signal without advancing the journal. The operation is deliberately
  nonblocking. A blocking cancellation wait would depend on a worker-local
  signal that offline replay cannot reproduce, and a run canceled while
  suspended is settled by the engine before a replacement executes it.
- Keep remote children in the caller's group. Inspect the function, subject,
  version and dispatch count in the observed `version_unavailable` reason
  for a parked task. Check the deployment registry and live capacity before
  diagnosing a missing handler. A pending task alone proves neither.
