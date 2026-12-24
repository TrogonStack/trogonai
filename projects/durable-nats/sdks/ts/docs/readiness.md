# Worker readiness and reconnect

`worker.readiness()` returns a synchronous snapshot of one worker. It does not
block on the network. It does not start a request. It reports state derived
from the delivery subscription, the NATS connection status, and request
results.

```ts
const readiness = worker.readiness();
```

The return value is one of these shapes:

| State | Meaning | Application action |
| --- | --- | --- |
| `{ state: "startup" }` | The worker has not subscribed yet, or no request result has arrived. | Wait. Do not route work that requires a healthy worker yet. |
| `{ state: "healthy" }` | The delivery subscription is active and the last request-transport check succeeded. | Keep the worker in service. |
| `{ state: "degraded", transport: "delivery" }` | The delivery subscription or its connection is unavailable. The worker is recovering or resubscribing. | Keep the process alive and alert. Restart only after the application's recovery window. |
| `{ state: "degraded", transport: "request" }` | The last request to the engine failed at the transport level. The worker keeps checking. | Keep the process alive and alert. Check the engine endpoint and network. |
| `{ state: "draining", active: count }` | Stop was requested. `count` admitted attempts are finishing. No new delivery is accepted. | Wait for `stop()`. Reconcile an attempt left after a deadline. |
| `{ state: "closed", reason }` | The worker will not recover on its own. `reason` is a bounded string. | Stop this worker and start a replacement. |

The closed reasons are `stopped`, `start_failed`, `engine_incompatible`, and
`connection_closed`. `stopped` follows a normal `stop()`. `start_failed`
means the first subscription or connection attempt failed. `engine_incompatible`
means capability admission failed. `connection_closed` means an
application-owned connection closed.

When both transports are unavailable, readiness reports
`{ state: "degraded", transport: "delivery" }`. Delivery has precedence
because no new work can arrive without it. The request failure stays recorded.
It is visible after delivery recovers.

## Signals

The delivery subscription becomes active after a successful subscribe. The
worker listens to the NATS client status events. `disconnect` and
`reconnecting` make delivery unavailable. `reconnect` makes it available
again. The NATS client restores its subscriptions on reconnect.

A request result is any result from the worker request path. This includes
task acquisition, settlement, heartbeats, child calls, and discovery. A
successful reply marks the request transport available. A refusal that
answers the request marks it available too, such as 400, 404, 409 or 422. A
transport failure or timeout marks it unavailable. So does a reply with
status 401, 403, 408, 429, or any 5xx status, because those describe the path
to the engine and not the request.

After the first request result, the worker sends a read-only `promise.get`
liveness request at the heartbeat cadence. The cadence is
`max(1_000, floor(ttl / 2))` milliseconds. The default is 15 seconds. The
liveness request uses a reserved internal ID. It never carries task IDs,
promise IDs, or payloads. A worker with no request result sends no liveness
request and stays in `startup`.

While the request transport is unavailable, the next probe is jittered from
one to two cadences. This keeps the per-worker upper bound at one probe per
cadence while spreading workers that observed the same outage. See
[docs/outages.md](outages.md) for the measurements and log contract.

A liveness request has a 5 second timeout. At most one liveness request runs
at a time. A tick is skipped while a request is in flight or while another
request result arrived within the cadence. `stop()` clears the timer and
aborts an in-flight liveness request.

## Reconnect rule

Degraded means the worker can still act to recover.

- The NATS client reconnects automatically and re-sends its subscriptions.
  Readiness returns to `healthy` after delivery is active and a request
  result succeeds.
- If an SDK-owned NATS connection closes for good, the worker creates a new
  connection lazily. It resubscribes with a backoff that starts at 250
  milliseconds and stops growing at 5 seconds. Each delay is jittered between
  half and all of its current ceiling. This can stay degraded while the NATS
  server is unavailable.
- The Connect HTTP request path has no persistent connection to rebuild. The
  next successful request or liveness check restores `healthy`.
- An application-owned connection is never recreated. If it closes, the
  worker becomes `closed` with `connection_closed`. Start a replacement with
  a live connection.

## Outage logs

A request or delivery outage emits one warning at the down transition. It
names the transport, a bounded operation, a bounded reason, and the next
action. Per-failure detail stays at debug level. Recovery emits one info
summary with the duration and failed requests by operation. Counts reset for
the next outage. See [docs/outages.md](outages.md) for the exact shapes,
bounds, and caller-side result deadline.

## Connection ownership

Ownership has two modes.

- `Worker.connect(...)` opens an SDK-owned NATS connection on the first
  `start()`. `stop()` closes it. There is one owned connection per worker.
- `Worker.createLocal(network, ...)` uses an application-owned network. This
  includes a `NatsNetwork`, a `ConnectNetwork`, or a `LocalNetwork`. `stop()`
  leaves it open. The application must close it.

A worker subscribes through the application-owned network, but it does not
close that network. After stop, the application can still publish, subscribe,
and send on it.

## Option precedence

The SDK does not read environment variables for connection options. An
application can read the environment before it calls. There is no
environment layer in the SDK. Explicit options come first. Defaults apply
only when an option is absent.

- NATS URL: `Worker.connect({ url })`, or the `url` passed to
  `NatsNetwork.connect`. It is required. There is no default.
- Worker group and PID: `group` and `pid` are required.
- Worker origin: `origin`, then `group`.
- Task TTL: `ttl`, then 30 seconds. Heartbeat and liveness cadence derive
  from this value.
- Worker concurrency: `maxConcurrency`, then no local limit.
- Client NATS URL and HTTP URL: `natsUrl` and `httpUrl` are required.
- Client request timeout: `requestTimeoutMs`, then 30 seconds.
- Client PID: `pid`, then a random value. Client origin: `origin`, then
  `group`.

No precedence behavior changed for this contract.

## Shutdown

`await worker.stop()` stops intake first. It clears the liveness timer and
reconnect timer, unsubscribes, and rejects deliveries waiting for a local
concurrency permit. Admitted attempts finish their settlement path.
Deliveries that arrive while draining are ignored. No user handler starts
after stop begins.

Readiness reports `draining` while admitted attempts remain. The `active`
count is the number of admitted handlers. When the last attempt finishes,
the stop call returns and readiness reports `closed` with `stopped`.

`stop({ timeoutMs })` keeps its deadline contract. A deadline result means
the caller must reconcile the active attempts. Readiness does not change
that requirement.

## Differences from the Elixir contract

- The accessor is a synchronous method, `worker.readiness()`. Elixir uses
  `DurableNats.Worker.readiness(worker)`.
- TypeScript workers accept any `Network` through `Worker.createLocal`. That
  network is always application-owned. There is no option to transfer a
  client-owned connection to a worker.
- TypeScript has four bounded closed reasons. Elixir documents
  `connection_closed` for its process-based ownership model.
- The TypeScript liveness timeout is 5 seconds. The probe uses the same
  heartbeat cadence and the same rule that no probe runs before the first
  request result.
- The TypeScript SDK reads no environment variables. The Elixir SDK reads
  no application config for these options either.

## What is not covered

- Readiness describes the engine instance that answered. It does not verify
  every instance behind a load balancer.
- A healthy worker does not guarantee that a task will succeed. Application
  failures, lease loss, and retry behavior are separate contracts.
- The worker does not restart itself after `closed`. A supervisor must act.
- An application-owned connection cannot be replaced in place. Start a new
  worker after replacing it.
- A worker with no request result reports `startup` even when the engine is
  reachable.
