# durable-nats

Durable-execution server (promises, tasks, schedules) on
[NATS JetStream](https://docs.nats.io/nats-concepts/jetstream), with a
Connect-RPC HTTP transport (Connect + gRPC + gRPC-Web) sharing state with the
NATS path. Four first-party SDKs (Rust, TypeScript, Python, Elixir).

See the [roadmap](ROADMAP.md) for SDK coverage, open work and acceptance criteria.

[Durable objects](docs/durable-objects.md) keep application state under a
stable key across workflow runs. All four SDKs can read and update the same
object over NATS or Connect. Supply a command ID to recover the original
result after a lost reply, even from a different SDK. Use an
[exclusive actor turn](docs/durable-objects.md#exclusive-actor-turns) when
a second caller must wait before running a handler on the same key. All
four SDKs share one FIFO queue per key in engine registration order.

[Durable actors](docs/durable-actors.md) let the caller submit work and exit.
A registered worker picks up the oldest eligible call. If that worker dies,
another worker can resume from the last checkpoint before the next call runs.
Try the [four-SDK crash test](conformance/interop.md#durable-actors).

## Recover a support agent after a refund

Alice asks for a refund. The payment service accepts it, then the worker
dies before it can save the receipt. Can a replacement finish the conversation
without issuing a second refund?

Try the [support agent](sdks/ts/docs/samples/support-agent.ts) with Node.js
and pnpm. From this directory, run the in-memory example. It tries both a
confirmed refund and an unknown outcome. No model key or payment account is needed.

```sh
cd sdks/ts
pnpm install --frozen-lockfile --ignore-scripts
trace="$(mktemp -d)/support.jsonl"
DURABLE_NATS_TIMELINE="$trace" pnpm run demo:support:local
pnpm run inspect:timeline replay "$trace"
```

Press **→** to follow each simulation through the lost reply and receipt
lookup. Press **q** to quit. Omit `DURABLE_NATS_TIMELINE` and the replay
command to run without writing a transcript.

Then [kill a real worker](sdks/ts/docs/support-recovery.md) with a disposable
JetStream broker. Watch Bob's chat finish while Alice's follow-up stays queued.
The replacement uses the saved intent to find Alice's receipt.

## Try a durable agent on JetStream

Each example starts a disposable broker and a local engine. Start Docker
and follow the linked setup in the TypeScript or Python SDK.

| Run | What to watch |
| --- | --- |
| [`pnpm run demo:factory`](sdks/ts/docs/software-factory.md) | Kill a coordinator and sandbox workers on a live board. Recover on a second Docker host and run the project's tests from the published artifacts. |
| [Pi session](sdks/ts/examples/pi/session.md) | Kill a worker mid-stream, cancel the next reply and decide whether to repeat an interrupted print command. |
| [OpenCode](sdks/ts/examples/opencode/README.md) | Import the saved session in an empty workspace. Cancel a shipping request and look up its receipt. |
| [LangGraph](sdks/python/examples/langgraph/README.md) | Resume a graph in a new Python process after a reservation commits. Check that cancellation keeps a late reply out of the conversation. |
| [`pnpm run demo:refund`](sdks/ts/examples/pi/refund.md) | Steer Pi while it works. Bob gets an answer while Alice waits for approval. Authorize the refund offline, kill the payment worker and watch the receipt wake Alice. Requires a model gateway. |
| [`pnpm run demo:approval`](sdks/ts/docs/offline-approval.md) | Approve or deny a refund after the worker exits. A replacement finishes the review before the next message. |
| [`pnpm run demo:pi`](sdks/ts/examples/pi/README.md) | Ask a model for a tracking code. Kill Pi after a tool call and recover the answer without repeating the lookup. Requires a model gateway and the example dependencies. |
| [`pnpm run demo:sandboxes`](sdks/ts/docs/sandbox-workers.md) | Replace an isolated container with an empty workspace, then repeat with a private Docker volume. Check which results came from JetStream and which files survived. |

Use the [interactive actor inspector](docs/inspect-a-run.md#browse-an-actor-timeline)
to review approvals, retries and committed messages after a demo exits or
to inspect a running actor. The framework examples use real model requests
and synthetic orders. Each guide lists its optional dependencies.

## Recover an order on a replacement worker

An order reserves inventory in an independent local ledger and waits for
approval. If worker A disappears, worker B can reuse a recorded receipt.
If the reservation started but the receipt is missing from the workflow,
worker B queries the ledger with the original operation key before proceeding.

With Rust, the protocol compiler (`protoc`), Docker, curl and Python 3 installed,
run the command below. It builds the example, starts a fresh JetStream broker,
and checks the final order against the independent ledger.

```sh
./scripts/smoke-recovery-quickstart.sh
```

The script first kills worker A after the reservation settles, approves the
order while both workers are offline and starts worker B. Then it tests four
crash points with inline and queued reservations over Connect-RPC and NATS.

| Worker A stops | Provider attempts | Reservations | Worker B's decision |
| --- | --- | --- | --- |
| Before dispatch | 0 | 0 | Look up the key. Report an unknown outcome. |
| After dispatch, before the ledger commits | 1 | 0 | Look up the key. Report an unknown outcome. |
| After the ledger commits, before returning a receipt | 1 | 1 | Look up the key. Use the matching receipt and wait for approval. |
| After the engine settles the child, before the SDK receives the reply | 1 | 1 | Reuse the settled receipt without a lookup. |

The [crash tests](scripts/recovery_crash.py) use `--transport connect|nats`,
`--queued` for a separate task and `--pause` to hold the worker at each
boundary. They read promises through Connect-RPC in every case. The inline
child itself marks an attempt. A queued task has a separate inflight marker
that remains pending when its acknowledgement is lost. The settled child
still determines the result.

Two more Connect-RPC cases hide a committed receipt during lookup. They pause
the replacement after it records `Unknown` and verify that cancellation or
timeout preserves this evidence. Neither outcome authorizes a second reservation.

### Run the offline approval steps manually

Start a fresh, dedicated NATS 2.14 or newer broker with JetStream enabled on
port 4222. Build and run the workflow server in a terminal.

```sh
cargo build --bin durable-nats
./target/debug/durable-nats connect-serve \
  --nats-url nats://127.0.0.1:4222 \
  --http-addr 127.0.0.1:8080 \
  --partitions 1 \
  --retry-ttl 500
```

In another terminal, start worker A and the order. Keep this terminal open for the remaining commands.

```sh
(cd sdks/rust/durable-nats-sdk && cargo build --example recovery_quickstart)
EXAMPLE="$PWD/sdks/rust/durable-nats-sdk/target/debug/examples/recovery_quickstart"
RUN_DIR="$(mktemp -d)"
LEDGER="$RUN_DIR/ledger"

"$EXAMPLE" worker worker-a \
  --order-id order-42 \
  --ledger "$LEDGER" \
  --start-order >"$RUN_DIR/worker-a.log" 2>&1 &
WORKER_A_PID=$!
```

Wait for the reservation result to commit, confirm that the order is waiting
for approval, then terminate worker A.

```sh
"$EXAMPLE" wait-for order-42/0 resolved
"$EXAMPLE" wait-for order-42-approval pending
kill -KILL "$WORKER_A_PID"
wait "$WORKER_A_PID" 2>/dev/null || true
```

`order-42/0` is the first `ctx.step` child. Its `resolved` state is the commit
check. Settle approval while no worker is running.

```sh
"$EXAMPLE" approve order-42-approval --approved-by release-manager
"$EXAMPLE" wait-for order-42 pending
```

Start worker B and await the same order.

```sh
"$EXAMPLE" worker worker-b \
  --ledger "$LEDGER" >"$RUN_DIR/worker-b.log" 2>&1 &
WORKER_B_PID=$!

"$EXAMPLE" await-result order-42
kill "$WORKER_B_PID"
cat "$LEDGER/reservations.jsonl"
```

The order confirmation names the worker that made the reservation and the
operator who approved the order.

```json
{
  "orderId": "order-42",
  "reservationId": "order-42-reservation",
  "reservedBy": "worker-a",
  "approvedBy": "release-manager"
}
```

The [single-writer ledger](sdks/rust/durable-nats-sdk/examples/recovery_quickstart/ledger.rs)
records attempts, commits and lookups separately. It accepts duplicate calls
so the smoke test can detect them. It models process loss on one host.
For provider retention limits and inconclusive lookups, see
[Recover an interrupted payment](docs/external-effect-recovery.md) and the
[worker implementation](sdks/rust/durable-nats-sdk/examples/recovery_quickstart.rs).

The [durable actor capability matrix](docs/research/DURABLE_ACTOR_MATRIX.md)
tracks implementation gaps and acceptance tests. For proposed agent recovery
scenarios, see [What a durable agent should survive](docs/research/DURABLE_ACTORS.md).

## What's in this repo

```
durable-execution/
├── src/                          # Server: state machine + pipeline + NATS + Connect-RPC
├── proto/                        # buf/Connect-RPC service definitions
├── tests/                        # Server tests (incl. Docker e2e)
└── sdks/
    ├── rust/
    │   ├── durable-nats-sdk/     # Rust SDK
    │   └── durable-nats-macros/  # #[function] proc-macro
    ├── ts/                       # @durable-nats/sdk (TypeScript)
    ├── python/                   # durable-nats-sdk (Python)
    └── elixir/durable_nats_sdk/  # durable_nats_sdk (Elixir)
```

## Architecture

The system is three layers. NATS is the infrastructure, the engine is one
shared implementation, and the transports are thin translation layers over it.

```
                  ┌──────────────────────────────────────────────┐
                  │              durable-nats server             │
                  │                                              │
   NATS clients ─►│  ┌──────────┐      ┌────────────────────┐    │
   (Rust/TS/Py    │  │   NATS   │ ───► │  execution         │    │
    SDKs, CLI)    │  │ consumer │ ◄─── │  pipeline          │    │
                  │  └──────────┘      │  (pipeline.rs)     │    │
                  │  ┌──────────┐      │        │           │    │
   HTTP clients ─►│  │ Connect- │ ───► │  state machine     │    │
   (any lang)     │  │   RPC    │ ◄─── │  (CAS over KV)     │    │
                  │  └──────────┘      └─────┬──────┬───────┘    │
                  │                          │      │            │
                  │        JetStream KV ─────┘      └── outbox ──┼─► execute /
                  │                                              │   unblock to
                  │   JetStream scheduler ── timers/cron ──►     │   workers
                  │   (self-addressed messages back into the     │   (NATS
                  │    NATS consumer above)                      │   subjects)
                  └──────────────────────────────────────────────┘
```

**Layer 1: NATS as infrastructure.** JetStream KV stores each origin behind one
authoritative CAS revision. The value is JSON when it fits, or a manifest over
immutable chunks when host-owned migration metadata needs more space. The JetStream scheduler
implements every timer and cron firing as a scheduled message the server
addresses back to itself. Worker dispatch (`execute` / `unblock`) is a plain
subject publish. Partitioned durable consumers give serial processing per
origin across multiple server instances.

**Layer 2: one execution pipeline.** Both transports run the identical code
path (`src/pipeline.rs`): load state, dispatch through the pure state machine,
CAS save, publish the outbox, clear it. The per-transport differences are
captured in a small options struct (time source, headers, debug capability,
outbox deferral, server URL) so behavior cannot drift between doors.

**Layer 3: two translation layers.** The NATS door accepts raw JSON envelopes
on `workflow.requests.*` (used by the SDKs, the CLI, and the server's own
timer messages). The Connect-RPC door translates protobuf requests into the
same envelopes. A promise created via HTTP is readable via NATS and vice
versa.

The [RPC protocol reference](docs/rpc-protocols.md) describes the HTTP listener and the shared request handling.
See [Durable objects and durable execution](docs/research/DURABLE_OBJECTS_AND_EXECUTION.md)
for how object state and workflow replay share the engine.
The [request payload limits](docs/payload-limits.md) guide records the measured NATS and HTTP request ceilings, persistence budget, read-back behavior, and guidance for values that belong in external storage.
The [signal inbox](docs/signal-inbox.md) adds durable named signals with
per-signal receipts, dedupe, bounded capacity, and rollover carry-forward.
The [run cancellation](docs/cancellation.md) contract records cancellation
requests, worker acknowledgement, effect reconciliation, and parent-child
propagation without changing the meaning of `rejected_canceled`.
The [run compensation](docs/compensation.md) contract records a durable
compensation plan, per-action outcomes, and intervention state while SDKs
execute the actions as ordinary recorded children.

Traffic direction rule of thumb: requests flow up through either translation
layer; work flows down to workers over NATS subjects. The NATS consumer can
never be removed even in an HTTP-only deployment posture, because the timer
and cron machinery delivers through it.

## Quickstart: run the server

Use NATS 2.14 or newer with JetStream enabled. The server enables
`allow_msg_schedules` on the workflow stream; delayed timers and cron need
the broker scheduler. See [timer recovery](docs/timer-recovery.md) when
upgrading persisted state from a server with unscoped timer subjects.
Request and worker subjects use bounded identifiers for long origins and
groups; see [routing](docs/routing.md) for the wire mapping and rollout rules.

```sh
cargo build --release

# Containerized NATS + ephemeral store
./target/release/durable-nats dev

# External NATS (NATS-only transport)
./target/release/durable-nats serve --nats-url nats://localhost:4222

# External NATS + Connect-RPC HTTP side-by-side
./target/release/durable-nats connect-serve \
    --nats-url nats://localhost:4222 \
    --http-addr 0.0.0.0:8080 \
    --partitions 16
```

### Talk to it via HTTP (Connect, gRPC, gRPC-Web)

The HTTP door is served by the official
[connect-rust](https://github.com/connectrpc/connect-rust) crate and accepts
Connect (JSON or proto), gRPC, and gRPC-Web on the same port.

Connect (JSON):

```sh
curl -X POST http://localhost:8080/durable_nats.v1.PromiseService/Create \
  -H "Content-Type: application/json" \
  -d '{"origin":"my-app","id":"p1","timeoutAt":9999999999999}'
```

gRPC (requires grpcurl and the proto files):

```sh
grpcurl -plaintext -import-path proto -proto durable_nats/v1/promise.proto \
  -d '{"origin":"my-app","id":"p1","timeoutAt":9999999999999}' \
  localhost:8080 durable_nats.v1.PromiseService/Create
```

### Talk to it via the CLI (NATS)

```sh
./target/release/durable-nats promises create p1 \
  --nats-url nats://localhost:4222 --origin my-app --timeout 1h
```

## SDKs: pick a language

| SDK | Path | Docs |
|---|---|---|
| **Rust** | `sdks/rust/durable-nats-sdk/` | [README](sdks/rust/durable-nats-sdk/README.md) · [getting-started](sdks/rust/durable-nats-sdk/docs/getting-started.md) · [API](sdks/rust/durable-nats-sdk/docs/api.md) |
| **TypeScript** | `sdks/ts/` | [README](sdks/ts/README.md) · [getting-started](sdks/ts/docs/getting-started.md) · [API](sdks/ts/docs/api.md) |
| **Python** | `sdks/python/` | [README](sdks/python/README.md) · [getting-started](sdks/python/docs/getting-started.md) · [API](sdks/python/docs/api.md) |
| **Elixir** | `sdks/elixir/durable_nats_sdk/` | [README](sdks/elixir/durable_nats_sdk/README.md) |

All SDKs:

- Send every request over the Connect-RPC HTTP API (both URLs required at
  connect; server must run `connect-serve`); work delivery always arrives
  over NATS.
- Provide a client surface (`promises.create / get / resolve / reject`, `schedules.*`).
- Provide a worker surface that registers durable functions and dispatches them.
- Implement a coroutine-based durable runtime with replay-on-resume, `ctx.run` /
  `ctx.sleep` / `ctx.rpc` / `ctx.detached`, retry policies, heartbeat, and
  dependency injection.
- Ship a `LocalNetwork` for unit tests that runs the state machine in-process
  (Rust/TS/Python; the Elixir SDK deliberately relies on the shared
  conformance fixtures and real-engine e2e instead).

### Choosing an SDK

- Want the same language as the server? **Rust**: zero translation.
- Targeting a Node.js or browser runtime? **TypeScript**: strict types, ESM-only.
- Targeting an async Python codebase? **Python**: asyncio + Pydantic v2.
- Targeting the BEAM? **Elixir**: OTP-native worker, process-per-attempt replay.
- Targeting any other language? Use the **Connect-RPC HTTP API**
  ([proto definitions](proto/durable_nats/v1/)) or speak JSON over NATS directly
  using your language's NATS client.

## Wire protocol: high-level

Every request is a JSON envelope published to NATS subject
`workflow.requests.<base64url-nopad(origin)>` with a `Workflow-Reply-To`
header:

```json
{
  "kind": "promise.create",
  "head": { "corrId": "<32 hex>", "version": "2026-04-01", "workflow:origin": "my-app" },
  "data": { "id": "p1", "timeoutAt": 9999999999999, "param": { "data": "" }, "tags": {} }
}
```

The server replies on the inbox subject with:

```json
{
  "kind": "promise.create",
  "head": { "corrId": "<same>", "status": 200, "version": "2026-04-01" },
  "data": { "promise": { /* ... */ } }
}
```

Status codes: `200` success, `300` resume-immediately (task.suspend), `400` bad
request, `404` not found, `409` conflict, `422` business-rule violation, `500`
server error, `501` not implemented.

Kinds: `promise.{create,get,settle,register_callback,register_listener,search,timeout}`,
`task.{create,get,acquire,release,heartbeat,fulfill,suspend,fence,halt,continue,search,timeout}`,
`schedule.{create,get,delete,search,timeout}`,
`object.{get,commit,turn,turn.commit,invoke}`,
`signal.{send,receive,bind,receipt,close}`,
`cancel.{request,get,ack,reconcile}`,
`compensation.{begin,action_report,intervention_open,resolve,get}`,
`run.inspect`, `engine.info`,
`debug.{start,stop,reset,tick,snap}`.

The Connect-RPC HTTP transport exposes a subset of these as `POST
/durable_nats.v1.{Promise,Task,Schedule,Object,Signal,Cancel,Compensation,Engine}Service/<Method>`:
every promise, task, schedule, object, signal, cancel, and compensation kind above
except the `timeout` kinds, plus `engine.info`. `run.inspect`, the `debug`
kinds and the `timeout` kinds have no HTTP route and are reachable over NATS
only. The server accepts
Connect (JSON or proto), gRPC (HTTP/2), and gRPC-Web on the same port (see
`proto/durable_nats/v1/`).

See the [lifecycle specification draft](docs/lifecycle-spec.md) for promise identity, task leases, and lost-reply reconciliation.
See the [release evidence runbook](docs/release-gate.md) for the commands and operational receipts required before releasing retained workflow data.
See the [self-hosting guide](docs/self-hosting.md) for deployment ownership, broker resources and permissions, readiness gaps, and the tested backup and restore procedure.

## Tests

The server and SDKs each carry their own suite, including
Docker-gated end-to-end tests against real NATS containers. Run each
component:

```sh
# Server
cargo test                                        # offline
cargo test -- --include-ignored --skip regenerate_conformance_fixtures --test-threads=1 # incl. Docker e2e

# Rust SDK
(cd sdks/rust/durable-nats-sdk && cargo test -- --include-ignored --test-threads=1)

# Rust macros crate
(cd sdks/rust/durable-nats-macros && cargo test)

# TypeScript SDK
(cd sdks/ts && DURABLE_NATS_E2E=1 pnpm exec vitest run)

# Python SDK
(cd sdks/python && DURABLE_NATS_E2E=1 uv run pytest)
```

## Commands (CLI reference)

| Command | Description |
|---|---|
| `dev` | Start with a containerized NATS server and a fresh state KV |
| `serve` | Connect to an existing NATS server (NATS-only transport) |
| `connect-serve` | Run NATS server AND Connect-RPC HTTP server side-by-side, sharing state |
| `promises` | Create, get, settle, register-callback, register-listener, journal, runs, retention-report, archive, delete-archive |
| `tasks` | Create, acquire, release, heartbeat, fulfill, suspend, fence, halt, continue |
| `schedules` | Create, get, delete |
| `invoke` | Invoke a target with a promise (convenience for function-style calls) |
| `versions` | Check whether a `ctx.version` branch can be removed ([how-to](docs/removing-version-branches.md)) |
| `repair` | Inspect or republish a request quarantined at max-deliveries |
| `status` | Read-only readiness and retained-origin progress status, with bounded `--all` aggregation |

Run any subcommand with `--help` for full flag documentation. To look at a run before replaying it, see [docs/inspect-a-run.md](docs/inspect-a-run.md). To build a guest from the [WIT interface](runtimes/wasm-worker/wit/worker.wit), see [Build and test the Rust component](docs/wasm-runtime.md#build-and-test-the-rust-component). To compare a Wasm patch without a broker, see [Replay a Wasm run offline](docs/how-to/replay-a-wasm-run.md).

By default the server [evicts eligible finished runs](docs/settled-run-retention.md)
after five minutes, or sooner under payload pressure. A bounded receipt lets
callers retry. To preserve the full journal for inspection or replay, set
`--settled-run-retention 0s` and [archive the journal](docs/run-retention.md).
`promises retention-report` lists runs ready for archiving. Normal request
processing can still settle overdue work and evict eligible runs during a search.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [`LICENSE`](LICENSE).
