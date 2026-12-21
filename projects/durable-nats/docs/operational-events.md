# Operational events

The engine exposes a small typed event stream for the questions an operator
needs answered while it is running: is work being admitted, is ownership
moving, are promises settling, are timers firing late, and is recovery making
progress?

Events are defined by `durable_nats::events::OperationalEvent`. Every event has
a stable snake_case name, a documented unit, and bounded dimensions. No event
contains a promise id, task id, origin, function name, workflow name, address,
or payload.

The process-wide dispatcher is `durable_nats::events::dispatcher()`. The
default observer writes to `tracing`. Applications and tests can install their
own `EventObserver` values with `set_dispatcher`.

## Event inventory

The `unit` column is the event's primary measurement. Fields with a different
unit are called out in the dimensions column.

| Event | Unit | Dimensions and measurements | Emitted where the state change commits | Healthy system | Stalled system |
| --- | --- | --- | --- | --- | --- |
| `task_acquired` | count | `transport`: `nats`, `connect_rpc`, or `in_process` | A `task.create` creates or re-acquires a task, or a `task.acquire` succeeds, after the task and lease are updated | Admissions track offered work | No admissions while pending work exists |
| `task_ownership_lost` | count | `reason`: `lease_expired` or `execution_limit_reached` | A due lease timeout returns an acquisition to pending, or a heartbeat observes the execution deadline and releases the acquisition | Rare lease expiries; no execution-limit releases | Repeated lease expiries or execution-limit releases for the same work |
| `task_settled` | count | `outcome`: `resolved`, `rejected`, `rejected_canceled`, `rejected_timedout`, or `unknown` | A task becomes fulfilled through `task.fulfill`, through settlement of its promise, or because its promise was already terminal at creation | Settlements advance and outcomes match application expectations | No settlements while `queue_progress` stays non-zero |
| `promise_settled` | count | `outcome`: the same bounded set as `task_settled` | A pending promise settles through `promise.settle`, a timeout sweep, or a fenced settle action; an already-terminal promise created at its deadline also emits it | Outcomes advance without unexpected timeouts | Repeated `rejected_timedout` or no settlements |
| `timer_fired_late` | ms | `timer`: `task_lease`, `task_retry`, `promise_timeout`, or `schedule`; `lateness_ms` | A due task timer, promise timeout, or cron occurrence is observed after its deadline | Zero or a small, bounded lateness | Lateness grows across timer kinds, or retries stay late |
| `recovery_pass_started` | count | `kind`: `outbox` or `timer_reconciliation` | An outbox flush or a timer-reconciliation pass starts | Passes run and finish | Starts without finishes, or passes repeat without repairs |
| `recovery_pass_finished` | ms | `kind`; `items_examined` count; `items_repaired` count; `duration_ms` | The matching recovery pass finishes, including when it finds no work | `items_repaired` is usually zero and durations stay bounded | `items_examined` stays high while `items_repaired` stays zero, or durations grow |
| `queue_progress` | count | `pending_tasks` | After a request for one origin commits, including a read that observes the committed state | The pending count drains toward zero | The pending count grows or stays flat while acquisitions and settlements stop |

The `unknown` settlement outcome is a defensive bucket for state written by an
unrecognized producer. Current protocol validation accepts only the named
settlement states.

For an outbox recovery pass, `items_examined` counts queued messages and
timeouts inspected and `items_repaired` counts entries published and cleared.
For a timer-reconciliation pass, `items_examined` counts expected timer
registrations and `items_repaired` counts missing registrations rebuilt.

## Reading the events

The default observer writes one `tracing` event per operational event under the
target `durable_nats::operational_events`. The field names are stable:
`event`, `unit`, and the dimensions listed above.

Events are written at `debug`, because every request emits at least one. A
server running with the default `--log-level info` therefore prints none of
them. To see them without turning on every other debug line, pass a filter
that raises only this target:

```text
durable-nats --log-level info,durable_nats::operational_events=debug serve
```

The default log format renders fields as `name=value` pairs, so a line
contains values such as:

```text
event=task_acquired unit=count transport=nats
event=task_ownership_lost unit=count reason=lease_expired
event=timer_fired_late unit=ms timer=task_lease lateness_ms=1250
event=recovery_pass_finished unit=ms kind=outbox items_examined=4 items_repaired=4 duration_ms=3
event=queue_progress unit=count pending_tasks=2
```

Operational events intentionally have no identifiers. Use `status`,
`promises inspect`, or the application's own correlation data to identify the
affected work after the aggregate event tells you where to look.

## Isolation guarantees

Observers are consumers, not participants in the workflow:

- `emit` uses a bounded queue with a default capacity of 1024 events. It never
  waits for an observer. When the queue is full, the event is dropped and the
  dispatcher's `dropped` counter increases.
- Observer calls run on a dedicated worker thread. A panic is caught per
  observer call and increments the dispatcher's `panicked` counter. The worker
  continues with later events and later observers.
- `EventDispatcher::stats()` returns both counters. `dropped()` and
  `panicked()` read them individually.
- Events collected while a request is dispatched are published only after the
  state change is saved. A CAS conflict discards that attempt's events, so a
  retried request does not duplicate them.
- Events contain only bounded values and are passed by shared reference. An
  observer cannot mutate the event or the stored workflow state.

Limits:

- Delivery is best effort. A full queue drops events, and there is no replay.
- One slow observer delays delivery to every observer behind it on the shared
  worker. If it never returns, the queue fills and all later events are
  dropped until the process ends.
- Panic isolation relies on unwinding. A panic hook can still print the panic,
  and an observer that aborts the process cannot be isolated.
- Drop and panic counters are process-local and are not persisted. There are
  no per-observer counters.
- Events from concurrent requests can interleave. There is no total order
  across requests and no ordering guarantee across a process restart.

## What `status` can and cannot tell you

`status --origin <origin>` reads one origin's retained record and reports its
revision, pending and overdue promises and tasks, queued outbox entries, and
age gauges. `status --all` reads a bounded inventory of up to 128 origins and
adds consumer acknowledgement pressure, aggregate work gauges, truncation and
corruption markers, and an inventory token.

These are scans at one moment, not a transaction. A task can be acquired,
settled, or lose ownership while the scan is running, and the report does not
show the transition that happened. `inventoryUncertain` and the `--all`
inventory token detect some key-set changes between scans; they do not turn
the result into a consistent snapshot of every origin and consumer.

Use `status` to answer "what is retained right now, and how old is it?". Use
operational events to answer "what changed, in which direction, and at what
rate?". A non-zero `pending_tasks` in `queue_progress` with no corresponding
`task_acquired` or `task_settled` events is a stall signal. A `status` scan
with the same pending count cannot distinguish a healthy queue that is about
to move from one that has stopped.

`status` also has deliberate scope limits. `ready` for one origin means the
retained record was read; it does not prove that the engine, scheduler, direct
reads, consumers, or worker processes are healthy. Aggregate `ready` covers
corruption, truncation, and inventory change, not scheduler support, resource
configuration, missing partitions, or consumer saturation. Neither form proves
that an external effect ran.

## Distributed traces

The Rust SDK and engine emit OpenTelemetry spans independently of the event
dispatcher. The SDK uses the application's global OpenTelemetry tracer provider
and current OpenTelemetry context. It installs neither a subscriber nor an
exporter. Scope a caller's future with `FutureExt::with_context` to attach a
parent across awaits. A plain `tracing` subscriber alone does not export spans.

The engine binary and the checkpoint example export batched OTLP over HTTP
with protobuf when configured. Set `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` to the
full traces URL, or `OTEL_EXPORTER_OTLP_ENDPOINT` to the collector base URL.
With neither set, or with `OTEL_SDK_DISABLED=true`, they skip exporter setup.
Use a trusted collector and set a sampling policy before enabling this on a
busy deployment. Each journal read can generate several spans.

The standalone engine applies the local root policy from `OTEL_TRACES_SAMPLER`
and `OTEL_TRACES_SAMPLER_ARG` to each incoming request. For example, use
`parentbased_traceidratio` with `0.1` for a ten percent sampling probability.
The engine keeps the remote trace ID for correlation and draws local randomness
for the decision. Callers cannot force recording or suppression by choosing
a trace ID or sampled flag. Local child spans inherit the engine decision.
Independent sampling can leave gaps between services. For a complete diagnostic
run, use `always_on` on both sides in a controlled environment. Applications
that supply their own provider control their own trust and sampling policies.

For a diagnostic run, build the engine and counter component as described in
[Wasm recovery](wasm-runtime.md). From `runtimes/wasm-worker`, with Docker and
a local collector listening, run

```sh
OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://127.0.0.1:4318/v1/traces \
  cargo run --example checkpoint_latency -- 1
```

Find `process task` in service `durable-nats-checkpoint`. Expand `load journal`
and select a `read journal batch` on the same trace. Each batch reads up to
32 consecutive children. The final lookup that finds no child also emits
a span. Checkpoint recovery also
shows `search checkpoints` and, when a marker exists, `read checkpoint`.
Keep traces off for baseline latency measurements.

| Span | What it measures |
| --- | --- |
| `call engine` | Request preparation, transport and response envelope decoding |
| `send request` | Client round trip, tagged with `durable_nats.transport` (`nats` or `connect`) |
| `subscribe inbox`, `publish request`, `await reply` | Native client subscription, local publish call and wait for the response |
| `send HTTP request`, `read HTTP response` | Connect request through response headers, then body read |
| `process request`, `POST` | Engine handling on NATS or Connect in service `durable-nats` |
| `execute request`, `load state`, `save state` | Shared executor and individual load and save attempts, including cache hits and retries |
| `publish reply` | Native engine's local reply publish call |

The engine spans overlap the client's wait. Compare individual trace timelines
with synchronized clocks. A publish call can finish before the broker receives
the message. The gap before engine processing includes scheduling and delivery.
These spans cannot separate JetStream enqueue from consumer pull time.
On Unix the traced example requests graceful engine shutdown to flush the
last batch. The engine and example allow one second for the final flush.
A timeout warns on stderr and leaves the command result unchanged. Verify
both services in the collector because a successful run can still lose spans.

Each request carries only W3C `traceparent` and optional `tracestate` for tracing.
The NATS payload limit includes these headers. The engine uses a valid remote
parent for a single request and links an existing ambient span. Missing or
invalid parents leave the ambient context in place. Each worker attempt starts
from its current context. Workflow state and journal entries never supply or
store the trace parent. Instrumentation omits baggage, payloads, identifiers
and error text. It does not enable NATS message path tracing. See
[ADR 0042](../../../docs/adr/0042-nats-trace-context-and-message-path-tracing.md).

## Not covered

- No metrics exporter or metrics endpoint. Events are `tracing` output and an
  in-process observer API, not a scrape target.
- No SDK-side events. Workers and clients do not emit these events.
- No persistence of events. The engine does not store them in JetStream, the
  origin state, or a separate log, and a restart loses the counters.
