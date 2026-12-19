# Worker readiness and reconnect

`DurableNats.Worker.readiness/1` returns a snapshot of one worker. It does not
block on the network. It does not start a request. It reports state derived
from the delivery subscription, connection process monitors, and request
results.

```elixir
DurableNats.Worker.readiness(worker)
```

The return value is one of these shapes:

| State | Meaning | Supervisor action |
| --- | --- | --- |
| `%{state: :startup}` | The delivery subscription is not active yet, or the engine has not answered this worker yet. The worker subscribes before it is callable, so the usual case is waiting for the first request result. | Wait. Do not route work that requires a healthy worker yet. |
| `%{state: :healthy}` | The delivery subscription is active and the last request-transport check succeeded. | Keep the worker in service. |
| `%{state: :degraded, transport: :delivery}` | The delivery subscription or its connection is unavailable. The worker is resubscribing. | Keep the process alive and alert. Restart only if the worker stays degraded beyond the application's recovery window. |
| `%{state: :degraded, transport: :request}` | A request to the engine failed at the transport level. The worker keeps checking. | Keep the process alive and alert. Check the engine endpoint and network. |
| `%{state: :draining, active: count}` | Stop was requested. `count` admitted attempts are finishing. No new delivery is accepted. | Wait for the stop call. Reconcile any attempt left after a deadline. |
| `%{state: :closed, reason: :connection_closed}` | The worker cannot recover on its own. The application-owned connection process exited, or the connection holder exited. | Stop this worker and start a replacement with a live connection. |

When both transports are unavailable, readiness reports
`%{state: :degraded, transport: :delivery}`. Delivery has precedence because
no new work can arrive without it. A request failure is still recorded and can
be observed after delivery recovers.

## Drain groups before upgrading subject encoding

Compare `DurableNats.Client.worker_address(group)` on the deployed SDK and
the new SDK for each group. If the addresses match, skip this procedure.
For the literal group `ops%2Feast`, the old Elixir client stored
`nats://workers.ops%2Feast` in `workflow:target`. The new client stores
`nats://workers.ops%252Feast`. Retries and resumptions use the stored target.
The new engine matches announcements against the encoded subject, so even
a versioned worker announcing its availability cannot retarget parked work.

1. Pause new starts and schedules for affected groups. Keep the old workers
   and their function versions running. Keep new workers for `ops/east` off
   this broker during the drain because their encoded subject matches the
   old target for `ops%2Feast`. If both groups already share that subject,
   isolate them and verify ownership before processing more work.
2. Search each origin for pending promises using the exact old address.
   For example, with the broker URL and origin set in your shell, run

   ```sh
   durable-nats promises search --nats-url "$NATS_URL" --origin "$ORIGIN" \
     --state pending --tag 'workflow:target=nats://workers.ops%2Feast'
   ```

   Follow each returned cursor with `--cursor` and the same filters.
   Include suspended workflows, parked tasks and children. Allow outstanding
   approvals and timers to complete on the old workers. An idle worker alone
   does not prove the group has drained.
3. Wait for all producers of old targets to finish. Repeat the search from
   the first page until it succeeds with no matches in every affected origin.
   If a run cannot finish, keep its old workers available and defer the switch.
4. Stop the old workers, upgrade the engine, clients and workers, and check
   a new run's `workflow:target` and completion before resuming traffic.
   Never subscribe the new worker to the old address as an alias.

## Signals

The delivery subscription is active after a successful subscribe. The worker
monitors the NATS connection process and the connection holder. A process
exit marks delivery unavailable. A successful resubscribe marks it available
again.

A request result is any result from the worker's request path. A success, or an
engine response that proves the request reached the engine, marks the request
transport available. A transport failure marks it unavailable.

After the first request result, the worker sends a read-only `promise.get`
liveness request at the heartbeat cadence. The cadence is
`max(1_000, div(ttl, 2))` milliseconds. The default is 15 seconds. A worker
with no request traffic sends no liveness request and remains in `startup`.
This keeps the extra engine traffic at or below the existing heartbeat rate.

The liveness request uses a reserved internal ID. It does not log task IDs,
promise IDs, or payloads. Readiness values contain only the state name,
a bounded transport name, a bounded reason, or an active count.

## Reconnect rule

Degraded means the worker can still act to recover.

- A worker-owned NATS connection is recreated lazily. The worker resubscribes
  with a backoff that starts at 250 milliseconds and stops growing at 5
  seconds. Readiness becomes `healthy` after the subscription and request
  check succeed.
- The Connect HTTP request path has no persistent connection to rebuild. The
  next successful request or liveness check restores `healthy`.
- An application-owned NATS connection is never recreated by the worker. If
  that process exits, the worker becomes `closed` with
  `:connection_closed`. A new worker needs a new application connection.
- If the connection holder process exits, the worker becomes `closed` with
  the same reason. The worker cannot safely recreate the holder's state.

An owned connection can stay degraded while the NATS server is unavailable.
That is intentional. The worker keeps retrying. An application-owned
connection does not stay degraded after its process exits because the worker
has no authority to replace it.

## Connection ownership

Ownership has these modes.

- `DurableNats.Client.connect(nats_url, http_url)` creates a client-owned NATS
  connection. Stopping a worker leaves that connection open for the client
  and other workers. `DurableNats.Client.stop/1` closes it.
- `DurableNats.Client.connect(nats_url, http_url, nats_connection: gnat_pid)`
  uses an application-owned Gnat connection. Stopping a worker leaves it
  open. `DurableNats.Client.stop/1` also leaves it open. The application must
  stop it.
- `DurableNats.Worker.start_link(client, functions, own_connection: true)`
  transfers a client-owned connection to the worker. Stopping that worker
  closes the connection. This option is rejected when the client uses an
  application-owned connection. Do not share a worker-owned connection with
  another worker or with application code.

A worker opens the underlying NATS connection on its first subscribe when it
owns the connection. That is why stopping it closes the connection.

## Option precedence

The SDK does not read application config or environment variables for these
options. Explicit options are the only overrides. Defaults apply when an
option is absent.

- NATS connection: explicit `nats_connection`, then `nats_url`. The URL is
  still required for the connect call and for diagnostics.
- Worker group: worker `group`, then `client.group`. The client group comes
  from the explicit client `group`, then `"default"`.
- Worker task TTL: worker `ttl`, then 30 seconds. The heartbeat and liveness
  cadence is derived from this value.
- Request timeout: client `request_timeout_ms`, then 30 seconds.
- Discovery transport: worker `discovery_transport`, then `:connect`.

No precedence behavior was changed for this contract.

## Shutdown

`DurableNats.Worker.stop/2` unsubscribes first. Deliveries waiting for a local
concurrency permit are discarded without acquiring a task lease. Admitted
attempts finish their settlement path. Deliveries received while draining are
ignored. No delivery reaches user code after stop returns.

The worker reports `draining` while admitted attempts remain. When the last
attempt finishes, the stop call returns `:ok` and the worker exits. A
worker-owned connection is closed at that point. An application-owned
connection stays open.

`DurableNats.Worker.stop_with_deadline/2` keeps the existing deadline
contract. `{:deadline, %{active: count, outcome: :unknown}}` means the caller
must reconcile those attempts. Readiness does not change that requirement.

## What is not covered

- Readiness describes the engine instance that answered. It does not verify
  every instance behind a load balancer.
- A healthy worker does not guarantee that a task will succeed. Application
  failures, lease loss, and retry behavior are separate contracts.
- The worker does not restart itself. A supervisor must act on `closed`.
- An application-owned connection cannot be replaced in place. Start a new
  worker after replacing it.
- The liveness request starts after the first request result. A worker that
  has never handled a request reports `startup` even when the engine is
  reachable.
