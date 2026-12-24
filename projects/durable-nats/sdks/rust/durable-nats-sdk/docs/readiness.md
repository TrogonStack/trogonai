# Worker readiness and reconnect

`Worker::readiness()` returns a synchronous snapshot of one worker. A
`Client` that starts the worker exposes the same snapshot through
`Client::readiness()`. The call does not block on the network. It does not
await. It does not start a request.

## States

The return type is `WorkerReadiness`. It has five states.

| State | Meaning | Application action |
| --- | --- | --- |
| `Startup` | The delivery subscription is not active yet, or no request result has arrived. | Wait. Do not route work that requires a healthy worker. |
| `Healthy` | The delivery subscription is active and the last request-transport check succeeded. | Keep the worker in service. |
| `Degraded { transport: Delivery }` | The delivery subscription or its connection is unavailable. The worker is recovering or resubscribing. | Keep the process alive and alert. Restart only after the application's recovery window. |
| `Degraded { transport: Request }` | The last request to the engine failed at the transport level. The worker keeps checking. | Keep the process alive and alert. Check the engine endpoint and network. |
| `Draining { active }` | Shutdown was requested. `active` admitted attempts are finishing. No new delivery is accepted. | Wait for the start call to return. Reconcile an attempt left after a deadline. |
| `Closed { reason }` | The worker will not recover on its own. | Stop this worker and start a replacement. |

`WorkerTransport::as_str()` returns `delivery` or `request`.
`WorkerClosedReason::as_str()` returns one of these values:

| Reason | Meaning |
| --- | --- |
| `stopped` | A normal shutdown completed. |
| `start_failed` | The initial connection, subscription, or admission failed. |
| `engine_incompatible` | Required engine capabilities were missing. |
| `connection_closed` | Delivery ended and cannot be recovered by this worker. |

`WorkerReadiness::as_str()` returns `startup`, `healthy`, `degraded`,
`draining`, or `closed`. Each enum also implements `Display`.

The state precedence is `closed`, `draining`, `startup`, delivery, request,
then `healthy`. Delivery wins when both transports are unavailable because no
new work can arrive without it. The request failure remains recorded and is
reported after delivery recovers. The tests
`delivery_precedes_request_when_both_are_down` and
`readiness_uses_the_documented_precedence` cover this.

## Signals

A successful subscribe makes the delivery subscription active. Shutdown and
the end of the subscription stream clear it. The worker does not infer
delivery health from a flag set at startup.

The delivery connection state is read synchronously when readiness is
computed. An SDK-owned NATS connection uses the NATS client connection state.
An application-provided network uses `Network::connection_state()`.
`Connected` is available. `Disconnected` is unavailable but recoverable.
`Closed` is terminal for an application-owned network.

A request result is any result from the worker request path. It includes
discovery, task acquisition, settlement, heartbeats, and child calls. A
successful reply marks the request transport available. A reply with a
status from 200 through 499 also marks it available, except for 401, 403, 408,
and 429. Those four statuses describe the path to the engine. A transport
failure, a timeout, and every 5xx status mark it unavailable. The table test
`reply_classes_decide_request_reachability` covers every class.

The worker sends a read-only `promise.get` liveness request after the first
request result. The request uses a reserved internal ID. It does not carry a
task ID, a promise ID, or a payload. The liveness cadence is
`max(1_000, ttl / 2)` milliseconds. The default is 15 seconds. A liveness
result does not create the first request result.

At most one liveness request runs at a time. A tick is skipped when a request
result arrived within the cadence. A liveness request has a 5 second timeout.
Shutdown stops the liveness timer and aborts an in-flight liveness request.
The tests `no_liveness_request_precedes_the_first_request_result`,
`liveness_runs_no_more_often_than_the_heartbeat_cadence`,
`liveness_never_overlaps_and_is_bounded_by_its_timeout`,
`liveness_stops_on_shutdown`, and
`shutdown_aborts_an_in_flight_liveness_request` cover these rules.

After a failed liveness probe, the next delay is uniform from one to two
cadence intervals so workers do not probe in lockstep. A successful probe
restores the fixed cadence. The first failure emits one warning with the
transport, operation, bounded reason, and next action. Recovery emits one
summary with the outage duration and failed requests by operation. See
[Outage traffic and caller waits](outages.md).

## Reconnect rule

Degraded means the worker can still act to recover. Closed means it cannot.

For an SDK-owned NATS connection, the NATS client reconnects and restores its
subscriptions. If the subscription stream ends while the client is
disconnected, the worker creates a new connection and subscription. Retry
delay starts at 250 milliseconds, doubles, and stops growing at 5 seconds.
Each delay is jittered between half and all of that value. If the stream ends
while the client is connected, the subscription cannot be restored on that
client and the worker becomes `connection_closed`.

For an application-owned network, a `Disconnected` state makes readiness
`degraded(delivery)`. The worker resubscribes when the network reports
`Connected`, with the same bounded backoff. A `Closed` state makes the worker
`connection_closed`. A subscription stream that ends while the network is not
disconnected also makes the worker `connection_closed`. The worker never
recreates an application-owned network.

The request transport has no persistent connection to rebuild for the
Connect HTTP path. The next successful request or liveness request restores
`healthy`. A request failure never closes the worker.

An initial connect, subscribe, or admission failure is `start_failed` or
`engine_incompatible`. These are closed states. The tests
`delivery_drop_restores_after_a_resubscribe`,
`request_drop_restores_after_a_successful_liveness_request`,
`application_owned_close_is_terminal`,
`subscribe_failure_reports_start_failed`, and
`missing_required_capabilities_report_engine_incompatible` cover the rule.

## Connection ownership

There are two delivery ownership modes.

- `Worker::new` without `with_delivery_network`, and `Client::connect`, open
  an SDK-owned NATS connection for delivery. Returning from the start call
  drops that connection. The request transport is separate. Stopping the
  worker does not close a `Client`'s request transport.
- `Worker::with_delivery_network`, `Client::with_network`, and
  `NatsNetwork::from_client` use an application-owned network. Stopping the
  worker leaves it open. The application can still publish, subscribe, and
  send on it. The test `application_owned_network_remains_usable_after_stop`
  covers this.

A worker with an application-owned network does not close that network on
shutdown. It also does not replace the network when the network reports
`Closed`.

## Option precedence

The SDK reads no environment variables for connection options. There is no
environment layer. Explicit options come first. Defaults apply only when an
option is absent.

- `ClientConfig::new(url, http_url)` requires both URLs. The group defaults
  to `default`. The PID defaults to a random value. The TTL defaults to 30
  seconds. The request timeout defaults to 30 seconds. Required and optional
  capability sets default to empty.
- `WorkerConfig::new(nats_url, group, pid, ttl)` takes explicit values. The
  remaining capability sets default to empty.
- The worker transport origin is the group. The heartbeat and liveness
  cadence derive from the TTL.

No precedence behavior changed for this contract.

## Shutdown

Shutdown stops intake first. Deliveries waiting for a local concurrency
permit are left untouched. A delivery that arrives after shutdown begins does
not start a handler. A handler that acquired its lease before shutdown
finishes and settles once. Readiness reports `draining` with the admitted
attempt count while that work finishes.

A normal shutdown ends as `closed` with `stopped`. A deadline result keeps
its existing meaning: the remaining attempts were aborted and their outcomes
are unknown. Reconcile those attempts through durable task identity.
Readiness ends as `closed` with `stopped` after that abort.

The liveness request stops when shutdown begins, before the drain completes.
The tests `draining_finishes_admitted_work_and_rejects_new_deliveries`,
`shutdown_aborts_an_in_flight_liveness_request`, and
`liveness_stops_on_shutdown` cover these rules.

## Differences from the TypeScript contract

- Rust uses `Worker::readiness()` and `Client::readiness()`. TypeScript uses
  `worker.readiness()`.
- Rust returns an enum with `as_str()` and `Display`. TypeScript returns a
  tagged object.
- A direct Rust worker and a `Client::connect` worker open a separate NATS
  delivery connection. The request path uses the configured transport, which
  is Connect HTTP for `Client::connect`. TypeScript uses one `Network` for
  both paths.
- Rust exposes application-owned delivery through
  `with_delivery_network`, `Client::with_network`, and
  `NatsNetwork::from_client`. TypeScript uses `Worker.createLocal`.
- Rust uses `connection_closed` when an application-owned network reports
  `Closed` and when a subscription ends while its transport is connected.
  TypeScript uses it for an application-owned connection close.
- Rust resubscribes an SDK-owned subscription that ends while disconnected.
  TypeScript recreates an SDK-owned network after a terminal close.
- Both SDKs use a 5 second liveness timeout and the same cadence rule.
- Both SDKs read no environment variables for these options.

## What is not covered

- Readiness describes the engine instance that answered. It does not verify
  every instance behind a load balancer.
- A healthy worker does not guarantee that a task will succeed. Application
  failures, lease loss, and retry behavior are separate contracts.
- The worker does not restart itself after `closed`. A supervisor must act.
- An application-owned network cannot be replaced in place. Start a new
  worker after replacing it.
- A worker with no request result reports `startup` even when the engine is
  reachable.
- An application-owned `Network` must report `Closed` from
  `connection_state()` for a terminal close. The SDK cannot infer that state
  from a transport that only reports `Disconnected`.
