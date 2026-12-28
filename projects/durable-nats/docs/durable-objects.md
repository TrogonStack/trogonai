# Durable objects

A durable object keeps an application's state under **(origin, name, key)**.
For example, `account/alice` can serve many transfers. Each transfer can finish
without deleting Alice's balance. The engine stores the latest state, its
version and optional command receipts in the [origin record](../src/store.rs).
It needs no workflow, task, active worker or replay history to read the balance.

To submit a call while workers are offline, use a [durable actor](durable-actors.md).
On a clear origin, its handlers share this object's state and commit
checkpoints during a turn.

## Use the same account in any SDK

Each example deposits 10 and then 5. Retrying the first deposit returns its
original result of 10. A fresh view still reads 15.

| SDK and example | Bind Alice's account | Deposit 10 or retry the first deposit |
| --- | --- | --- |
| [Rust](../sdks/rust/durable-nats-sdk/README.md#durable-objects) | `client.object(&account, "alice")?` | `alice.call("deposit", 10, Some("payment-1"), deposit).await?` |
| [Python](../sdks/python/README.md#keep-application-state-across-workflow-runs) | `client.object(account, "alice")` | `await alice.call("deposit", 10, command_id="payment-1")` |
| [Elixir](../sdks/elixir/durable_nats_sdk/docs/objects.md) | `Client.object(client, account, "alice")` | `Object.call(alice, "deposit", 10, command_id: "payment-1")` |
| [TypeScript](../sdks/ts/docs/samples/durable-object.ts) | `client.object(account, "alice")` | `await alice.call("deposit", 10, { commandId: "payment-1" })` |

Use connected clients on the same origin to share an object. Agree on the
name, key, initial state, method names and JSON shapes for state, input and
results. Each caller supplies its own handler code. Local clients are useful
for tests and keep state only in memory.

### TypeScript example

Define the initial state, the handlers that change it and the views that
read it. Bind the definition to a key with a [connected client](../sdks/ts/README.md).

```ts
import { object } from "@durable-nats/sdk";

const account = object({
  name: "account",
  initialState: { balance: 0 },
  handlers: {
    deposit(ctx, amount: number) {
      ctx.state.balance += amount;
      return ctx.state.balance;
    },
  },
  views: {
    balance(ctx) { return ctx.state.balance; },
  },
});

const alice = client.object(account, "alice");
await alice.call("deposit", 10, { commandId: "payment-1" }); // 10
await alice.call("deposit", 5, { commandId: "payment-2" });  // 15
await alice.call("deposit", 10, { commandId: "payment-1" }); // 10, original receipt
await alice.view("balance");                                // 15, current state
```

The [runnable sample](../sdks/ts/docs/samples/durable-object.ts) also checks
that Bob starts at zero. From `sdks/ts`, run it locally after installing
dependencies. The in-memory client discards state when closed.

```sh
pnpm run build
pnpm exec tsx docs/samples/durable-object.ts
```

With [a running server](../README.md#quickstart-run-the-server), run the
following command twice against a dedicated development origin. The sample
uses `object-example` and fixed command IDs. Both runs should print the
original receipt of 10 and the current balance of 15.

```sh
DURABLE_NATS_E2E=1 pnpm exec tsx docs/samples/durable-object.ts
```

## What a call commits

The SDK reads a snapshot and invokes your function in the calling process.
A missing key has version zero. Each view sees a fresh snapshot or a copy of
the initial state. A view never commits. The first successful mutation creates
version one. Changing `initialState` later leaves existing keys unchanged.

An optimistic call computes a replacement state. The server checks the object's
version in the [origin commit pipeline](../src/pipeline.rs). If another writer
won, the SDK reloads and evaluates the handler again, up to eight total
attempts, then reports contention. Two handlers can run at the
same time. Only one can advance a given version.

Each method accepts an optional input value after the context. Use an object
to group several fields. Keep optimistic handlers and views synchronous and deterministic.
Keep network calls, payments and other effects outside them. If a workflow uses an object, put
the call in a recorded step and use a stable command ID across attempts.
Committing an object does not also settle a workflow, send a message or
update another key. Use [effect reconciliation](external-effect-recovery.md)
for operations outside the engine.

## Exclusive actor turns

Use an exclusive call when the next handler must see the previous handler's
committed result before it starts. For example, while Alice's chat is waiting
for a model response, a second question for Alice waits. Bob's chat can
proceed. A view of Alice's chat still shows the last committed transcript.

Use the same account definitions as above. The following calls all identify
the same deposit within one origin.

| SDK | Run a deposit as an exclusive turn |
| --- | --- |
| [Rust](../sdks/rust/durable-nats-sdk/README.md#run-an-exclusive-turn) | `alice.call_exclusive("deposit", 10_i64, Some("payment-1"), async \|ctx, n\| deposit(ctx, n)).await?` |
| [Python](../sdks/python/README.md#run-exclusive-actor-turns) | `await alice.call_exclusive("deposit", 10, command_id="payment-1")` |
| [Elixir](../sdks/elixir/durable_nats_sdk/docs/objects.md#wait-for-an-exclusive-turn) | `Object.call_exclusive(alice, "deposit", 10, command_id: "payment-1")` |
| [TypeScript](../sdks/ts/docs/api.md#clientobjectdefinition-key) | `await alice.callExclusive("deposit", 10, { commandId: "payment-1" })` |

Run the [chat example](../sdks/ts/docs/samples/exclusive-turn.ts) from
`sdks/ts` with `pnpm exec tsx docs/samples/exclusive-turn.ts` after building
the SDK. It holds a turn on Alice while Bob completes a message.

### Which caller goes first

The engine admits exclusive calls in **first-in, first-out (FIFO) order**
for each **(origin, name, key)**. The order starts when the engine records
each request in JetStream. Network latency can change the order in which
calls reach the engine. NATS and Connect callers share the same queue.

Suppose Alice holds a turn and the engine registers Ben, then Cam, for the
same key. When Alice commits, Cam might poll first. The engine still reserves
the next turn for Ben. If Ben cancels or his registration expires, Cam moves
to the front. A retry with a new invocation joins at the back, even when it
reuses a command ID. The command ID recovers a result if the command already
committed.

After acquiring a renewable lease, the SDK reads the current state and
checks for an existing receipt before invoking the handler.
A successful commit replaces the state, records any receipt and releases the
lease atomically. The next holder reads the new version. The SDK never
re-evaluates an exclusive handler on contention.

- **Every writer that needs exclusion must use exclusive calls.** An
  optimistic handler can still execute concurrently. Its attempt to commit
  while a lease, live waiter or pending invocation exists fails with `turn_busy`. An optimistic
  writer can commit again once the key is free and the queue is empty.
- **Waiting is bounded.** By default, callers poll for up to 60 seconds
  and renew a 30-second lease while the handler runs. Choose a lease from
  1 to 300 seconds. Keep the event loop or executor responsive. An individual
  transport request may have its own timeout. On timeout or cancellation
  the SDK tries to withdraw its pending entry. If it cannot, the entry
  expires within five seconds of the last registration or refresh.
  Avoid waiting for a nested exclusive call on a key you already hold.
- **An abandoned lease expires.** On handler failure the SDK attempts to
  release ownership. If the process disappears, another caller can acquire
  the key after expiry. The server rejects an expired or superseded token
  with `turn_lost`, even when the object version has not changed.
- **A live call needs its caller.** Queue positions and lease tokens survive an
  engine restart until expiry. Only the caller holds the input and handler
  progress. For automatic retries, use [durable submission](durable-actors.md).
  A paused process can resume after losing its
  lease. The engine fences its writes but cannot stop user code or undo
  external effects. Give those operations their own idempotency keys.

Live waiters and durable invocations share admission order. A live waiter
records the latest durable sequence at registration. It must wait for those
earlier calls, even across retries. Later submissions wait for it until it
finishes, withdraws or expires. The reported waiter position counts only live
registrations.

## Recover a lost reply

Use a unique command ID for each logical operation that you may retry. The engine
commits the receipt and new state together. Repeating a command returns its
original result, even if a later command changed the state. Reusing the ID
with another method or input produces a `command_conflict` error. The SDK
does not automatically retry an ambiguous transport failure.

An omitted argument differs from an explicit JSON null. To omit input while
supplying a command ID, use `call_no_input` in Rust, leave out the input in
Python, pass `:no_input` in Elixir or pass `undefined` in TypeScript.

Without a command ID the engine retains only the new state and version for
that write. After a lost reply a later balance alone cannot tell you whether
your deposit committed. Repeating the call could apply it twice.

## Wire contract

The engine advertises `object.state.v1`, `object.turn.v1`, `object.turn.fifo.v1`,
`object.invoke.v1` and `object.coordination.v1`. Both transports share state,
leases and queues.
The [ObjectService schema](../proto/durable_nats/v1/object.proto) defines
the Connect, gRPC and gRPC-Web methods. NATS uses the existing origin subject.

| NATS request | ObjectService method | Request data |
| --- | --- | --- |
| `object.get` | `GetObject` | `name`, `key`, optional `commandId` |
| `object.commit` | `CommitObject` | `name`, `key`, required `expectedVersion` and `state`, optional `commandId` with `fingerprint` and optional `result` |
| `object.turn` | `TurnObject` | `name`, `key`, `action` and the lease fields below |
| `object.turn.commit` | `CommitObjectTurn` | Same fields as `CommitObject` plus the current `turnToken` |
| `object.invoke` | `InvokeObject` | [Actor submission, lookup and worker actions](durable-actors.md#wire-contract) |

The four SDKs use the following actions on `object.turn`. Use a fresh
`waiterId` per invocation, such as a UUID. It must be 1 to 128 Unicode
code points with no NUL. Keep it separate from the command ID.

| Action | Additional fields | Outcome |
| --- | --- | --- |
| `enqueue` | `waiterId`, `leaseMs` | Grant immediately if free, otherwise register once and return `granted: false` with a one-based `position` among pending callers. |
| `poll` | `waiterId`, `leaseMs` | Grant only to the live head when free. A denial without a position means the entry is gone. The SDK reports turn loss. |
| `withdraw` | `waiterId` | Remove a pending entry and return `granted: true` if removed. An existing owner keeps its lease. |

Pending registrations expire after five seconds on the engine clock. A poll
refreshes the expiry when at most 2.5 seconds remain. Between refreshes,
polling a busy key requires no queue write. Repeating a live registration preserves its
place. Repeating `enqueue` or `poll` for the current holder renews its lease
and returns the same token. Never reuse an ID after the invocation ends.

The original nonblocking `acquire` action takes only `leaseMs` and can
succeed only when both lease and queue are empty. All lease durations range
from 1,000 to 300,000 ms. A grant returns `granted: true` and an opaque
`turnToken` string. Renew with `action: "renew"`, the token and `leaseMs`. Release without writing
by sending `action: "release"` and the token. A busy acquisition or a
renewal or release with an expired or wrong token returns `granted: false`.
The shared engine clock controls expiry. Acquiring a turn leaves the
object version unchanged, including for an unwritten key.

Use `CommitObjectTurn` for a fenced write. A conflicting or missing owner returns
409. A matching receipt takes precedence over the ownership check and
returns the original result without releasing another owner's lease.

Supply the origin in the NATS request head or the RPC request body. Names,
keys and command IDs must be nonempty and contain no NUL bytes. State and
result use the existing `Value` envelope. Versions are integers from zero to
`2^53 - 1`. Protobuf JSON returns them as decimal strings. Include zero
explicitly on create.

All four SDKs default to UTF-8 JSON encoded as unpadded base64url in
`Value.data` for state and retained results. Use string keys, finite numbers
and integers in the range `-(2^53 - 1)` to `2^53 - 1`. This encoding also
applies to Rust objects. Rust workflow payloads retain their existing codec.

- `GetObject` returns the current `version` and `state`. Version zero omits state.
  Supplying a known command ID includes its `receipt` alongside current state.
- `CommitObject` and `CommitObjectTurn` return `version`, `committed` and
  `duplicate`. A stale version returns success with `committed: false` and the
  current version. Read again before recomputing. A successful duplicate
  returns the original version and receipt.
- A receipt holds the committed version, fingerprint and optional result.
  The SDK fingerprints the canonical encoding of `[name, key, method, input]`
  with lowercase SHA-256 hex. Omit the fourth element for a command without
  input. See the [shared vectors](../conformance/object_fingerprints.json).
  The engine compares
  the supplied fingerprint before checking the version. Raw clients are
  responsible for binding it to their command.
- Invalid requests return 400. A conflicting fingerprint or exhausted version
  returns 409 with `command_conflict` or `version_exhausted`.

## Deployment limits

- Upgrade every engine writer to `object.turn.fifo.v1` before using FIFO turns.
  Older writers can discard pending entries, lose lease metadata or accept an
  unfenced write.
  Upgrade every writer before the first object commit. Older engines can
  discard object state when rewriting an origin. Discovery describes one
  responding instance. See [compatibility](compatibility.md).
- Queues, leases, state and retained receipts share the [origin payload budget](payload-limits.md)
  with workflows. Receipts have no expiry or pruning API. Bound the lifetime
  and number of commands in each origin. There is no object deletion API.
- All four object APIs refuse clients configured for payload protection.
  Keep sensitive data out of object state and receipts. Use a separate
  origin for protected actors. Upgrade all engine writers before using them.
  A protected actor reserves its key while queued and after writing state.
  The engine rejects ordinary reads, turns and writes on that key with
  `409 state_protection_conflict`. The same conflict prevents a protected
  submission or message from taking over clear state, a queued clear actor
  or a live object turn or waiter. Rotating a key alias keeps the state
  protected. The engine checks the envelope header. Only the SDK can
  authenticate the value.
- Callers with write access can supply replacement state directly. SDK
  handlers and views are application code. Restrict engine access to trusted
  clients and enforce business permissions in the application.

The [server replacement test](../tests/object_connect_live_test.rs) checks
committed state and queue order on a new process with the same JetStream
broker. It also races two engines registering callers for one key. The
[TypeScript integration tests](../sdks/ts/test/objectsE2E.test.ts) cover racing
clients, separate runs on replacement workers and a disposable broker restart.
The [cross-SDK tests](../conformance/interop.md#durable-objects) check
state and receipt recovery between every pair of languages and transports,
then queue all four SDKs behind one lease and verify the order of their writes.
