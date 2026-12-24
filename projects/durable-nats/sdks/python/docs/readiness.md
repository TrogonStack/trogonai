# Worker readiness and reconnect

`await worker.readiness()` returns a frozen `WorkerReadiness` value. Its
`state` is one of five values. `transport` is set only for `degraded`. `reason`
is set only for `closed`. The values are exported from `durable_nats_sdk` as
`WorkerReadiness`, `WorkerReadinessState`, `WorkerTransport`, and
`WorkerClosedReason`.

Readiness describes one worker process. It does not describe the whole worker
group or the engine cluster.

## States

### `startup`

The worker has not subscribed yet, or the engine has not answered a request
yet. A supervisor should wait and keep the process running. Do not route new
dependencies on this worker until it reports `healthy`.

### `healthy`

The delivery subscription is active and the last request-transport check
succeeded. The worker can receive deliveries and reach the engine.

### `degraded`

One transport is unavailable and the worker is still trying to recover.
`transport` is `delivery` or `request`.

- `delivery` means the worker cannot currently receive execute deliveries.
  The NATS client is disconnected, or the subscription ended and is being
  recreated. The request path can still be usable.
- `request` means the last request failed at the transport level. Delivery can
  still be active. The next successful request returns the worker to
  `healthy`.

A supervisor should keep the process alive while it is `degraded`. It should
check the named transport. It should replace the worker if the state does not
recover.

### `draining`

`stop()` was requested. Admitted in-flight tasks are finishing. No new
delivery is admitted. A supervisor should wait for `WorkerStopResult`. It
should treat a `deadline` result as an unknown outcome, not as success.

### `closed`

The state is terminal. The worker will not recover on its own. `reason` is one
of these bounded values:

- `stopped`: `stop()` completed, or `start()` was cancelled.
- `start_failed`: the first subscription or discovery attempt failed.
- `engine_incompatible`: a required engine capability is missing.
- `connection_closed`: the underlying NATS connection closed for good.

A supervisor should replace the worker or restart the process. It should not
wait for a `closed` worker to recover by itself.

## Signals

Readiness comes from three real signals:

1. The subscription lifecycle. `start()` marks delivery active only after
   `subscribe` returns. If the subscription iterator ends, the worker marks
   delivery lost and subscribes again while the connection is still usable.
2. NATS connection callbacks. The SDK chains its own callbacks onto the NATS
   client without replacing application callbacks. `disconnected` makes
   delivery degraded. `reconnected` makes delivery usable again after the
   subscription is active. `closed` is terminal.
3. Request results. Every request sent through the worker's network updates
   the request-transport signal. A response, including a 4xx response, proves
   the request path is reachable. Transport errors, timeouts, and server
   faults make the request transport unavailable.

`readiness()` can send one `engine.info` request as a liveness check. It does
this only when the worker is subscribed, the connection is not closed, and no
request signal arrived within the last 15 seconds. Fifteen seconds is the
default heartbeat cadence. The probe has a five second timeout. It runs only
inside a `readiness()` call. There is no background probe loop. Other request
traffic, such as heartbeats, task acquisition, and settlement, refreshes the
same signal and suppresses the probe.

## Degraded or closed

The rule is based on whether recovery is still possible:

- Stay `degraded` while the NATS client is open and reconnecting, while a
  subscription is being recreated, or while request failures are transient.
- Become `closed` when the NATS client reports that it is closed, when the
  first subscription or discovery attempt fails, when a required engine
  capability is missing, or when `stop()` completes.

An explicit `nc.close()` on an application-owned connection is a terminal
event. Exhausting the NATS client's reconnect attempts is also terminal. A
connection drop with later recovery is not terminal.

## Connection ownership

`Client.connect(nats_url, http_url, ...)` opens the NATS connection lazily and
owns the HTTP client. The client owns those resources. When the last worker
created by that client stops, the connection closes. `await client.close()`
also closes it. Stopping one of several workers leaves the connection open
for the remaining workers.

`Client(network, group, pid)` and `Worker(network, group, pid)` use an
application-supplied network. `worker.stop()` leaves that network open and
usable. The application can still publish, subscribe, and send requests on
it. The application decides when to close it.

`Client.local()` uses an in-process network. `worker.stop()` leaves it open.
`await client.close()` closes it.

## Option precedence

Connection options are explicit function arguments. The SDK does not read
environment variables for them. There is no environment layer between an
explicit argument and a default.

- `nats_url` and `http_url` are required. They have no defaults.
- `group` defaults to `"default"`.
- `pid` defaults to a random UUID.
- `request_timeout` defaults to 30 seconds per HTTP request.
- `required_capabilities` and `optional_capabilities` default to empty. The
  worker does not send a startup discovery request when both are empty.

Explicit arguments always win over the defaults. There is no inconsistent
precedence to override.

## Shutdown

`await worker.stop(timeout=None)` moves the worker to `draining`. It stops
subscription intake and cancels deliveries that are still waiting for a
concurrency permit. Deliveries that already hold a permit finish. Their
result or release is sent and their heartbeat stops before stop reports
`drained`.

After a `drained` result the worker reports `closed` with reason `stopped`.
An SDK-owned connection closes. An application-owned network stays open.

With a finite timeout, a handler that is still running at the deadline causes
`WorkerStopResult("deadline", unknown_outcome=True, active_deliveries=n)`.
Readiness stays `draining` until those handlers finish. It then becomes
`closed`. The connection closes at that point when the SDK owns it. Reconcile
the unknown outcome before discarding the process.

Cancelling `worker.start()` also ends in `closed` with reason `stopped`.

A worker created by `Client.connect(...)` cannot be started again after its
last stop closes the SDK-owned connection. Create a new client and worker
instead. A worker on an application-supplied network can be started again
while that network remains open.

## Not covered

- Readiness does not prove that the engine can commit every kind of request.
  A 4xx response proves reachability, not authorization.
- Readiness does not prove that another worker in the group is available.
- A `drained` stop does not prove anything about handlers still running after
  a `deadline` result.
- Readiness cannot detect a network partition before the NATS client or a
  request observes it.
- Readiness does not change settlement, retry, fencing, or heartbeat
  semantics. It reports their transport signals.
