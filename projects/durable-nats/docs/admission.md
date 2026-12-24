# Fair admission measurements

This note records what the engine does today when one origin is noisy. It does
not change engine behavior. The reproducible harness is
`tests/admission_live_test.rs`; the workload and result schema are documented in
[`conformance/admission/README.md`](../conformance/admission/README.md), and the
recorded measurements are in
[`conformance/admission/results.json`](../conformance/admission/results.json).

## Limits and their scope

The limits do not share one scope. A caller can be blocked by a partition while
another partition is idle, and a task can hold a lease while its worker is
waiting for handler capacity.

| Limit | Scope | Enforced by | Default | How to change it | What happens at the limit |
| --- | --- | --- | --- | --- | --- |
| Request partition layout | Per stream; each origin maps to one partition | Engine bootstrap and broker subject transform | 16 for `serve` and `connect-serve`, 1 for `dev` | Set `--partitions` before first bootstrap and keep it consistent. Use `--subscribe` to assign a subset to an engine. | All engines selecting a partition pull from its shared durable consumer. Adding an engine leaves the partition layout intact. |
| `max_ack_pending` | Per partition consumer | Broker, from the consumer config in `src/stream.rs` | 2 | Twice the configured partition concurrency. Use the same value on all engines. | The broker stops delivering more requests on that partition until messages are acknowledged. At the default, two request failures with redelivery delay can block every other request on the partition, including heartbeats and settles. |
| `max_deliver` | Per partition consumer | Broker | `-1`, unlimited | `--max-deliver N` on `serve`, `dev`, or `connect-serve` | After N deliveries the broker terminates the message and emits a max-deliveries advisory. The engine logs the advisory. The caller receives no reply, and the retained intent needs operator repair. |
| `ack_wait` | Per partition consumer | Broker | 30 seconds observed; the engine does not set it | Change the broker consumer configuration outside the engine. | An unacknowledged message is redelivered and its delivery count grows. This is what eventually reaches a finite `max_deliver`. |
| Request processing concurrency | Per partition per engine | Engine request loop | 1 | Set [`--partition-concurrency`](self-hosting/scale-out.md) on `serve` or `connect-serve`. | Independent origins can run concurrently. Same-origin deliveries wait their turn within a partition loop. Separate engines and HTTP requests can contend through the origin revision. |
| Request redelivery delay | Per failed request | Engine NAK and broker | 100 ms | `REQUEST_REDELIVERY_DELAY` in code | A state load or commit failure is retried after the delay without a caller reply. The message remains in the ack-pending set during the delay. |
| CAS retry limit | Per request execution | Engine | 16 attempts with jittered backoff | `MAX_CAS_RETRIES` and `cas_backoff` in code | NATS: the request is NAKed for redelivery. Connect: `Unavailable` with `CAS retry limit exceeded`. Neither response carries a retry hint. |
| Task lease TTL | Per task acquisition | Engine, using the TTL supplied by the worker | 30 s in the SDKs | Worker TTL configuration, or `ttl` in `task.acquire` | The task returns to `pending`, its pid and TTL are cleared, and execute is queued after `retry_ttl`. Heartbeats for the old lease are skipped. |
| Heartbeat cadence | Per admitted task per worker | SDK | TTL divided by 2; Rust floors at 500 ms, Elixir floors at 1000 ms | SDK configuration or TTL | `task.heartbeat` returns 200 with an empty object whether it renewed or skipped an item. There is no per-item confirmation; survival past the old deadline is the observable proof. |
| Retry timer (`retry_ttl`) | Per engine, applied to each task | Engine | 5000 ms | `--retry-ttl` | A release or lease expiry makes the task pending and schedules execute after the interval. Each retry adds timer, acquire, and release or fulfill requests. |
| Promise deadline (`timeoutAt`) | Per promise | Engine timer and request handlers | Caller supplied, required on create | Set `timeoutAt` on create | After the deadline the promise is no longer live. Acquire and heartbeat are rejected or skipped, and a non-live task is observed as fulfilled. |
| Handler concurrency | Per worker process | SDK admission semaphore or equivalent | Unlimited for Rust, Python, TypeScript, and Elixir unless configured | Rust `max_concurrency`, Python `max_concurrency`, TypeScript `maxConcurrency`, Elixir `max_concurrency` | Extra deliveries wait for a handler slot. Admitted handlers keep heartbeating. This does not slow the engine's request consumer by itself. |
| Origin state payload budget | Per origin | Engine and broker payload checks | Derived from broker `max_payload` and state encoding overhead | Broker payload limit; the engine chunks large state | The write fails with `StateTooLarge`. NATS returns 400 and terminates the request; Connect returns `InvalidArgument`. Retrying the same request does not help. Large state also raises the cost of every later request. |
| Outbox lease and recovery | Per origin outbox entry | Engine | 5 s lease, 60 s sweep, exponential publish retry | Constants in code | A stalled publisher's lease expires and recovery republishes. Message deduplication absorbs confirmed duplicate sends. |
| Caller reply timeout | Per caller request | SDK or application | 30 s in the first-party SDK network clients | SDK request-timeout configuration | The caller sees a timeout. The request may still be queued and may still commit; there is no overload reply or retry-after signal on NATS. |
| Stream and KV retention | Per stream or bucket | Broker, using the resource configuration | Limits retention, no engine-set age or byte cap, KV history of one | Broker or resource configuration; the engine preserves existing settings except the request transform | Storage pressure can discard old stream messages. KV history of one overwrites prior revisions. Neither is an admission-control signal. |

## Workload

One in-process engine subscribes to two partitions on a disposable NATS 2.14.6
JetStream broker. The request consumers keep the engine defaults:
`max_ack_pending: 2`, unlimited delivery, and 30 s observed `ack_wait`. The
engine uses `--retry-ttl 500`.

Four protocol-level workers each have fixed concurrency. A healthy worker runs
20 promises per repetition. A slow worker runs 30 promises with a 1500 ms lease
and 1600 to 2400 ms of work. A flaky worker runs 30 promises that acquire and
release immediately, producing a retry every 500 ms. A probe worker holds one
admitted task for 6 s with a 2000 ms lease and checks that `task.get` still
shows its lease after every heartbeat.

Each scenario runs twice with fresh origins and a fresh broker. The healthy
batch is measured for start latency, completion latency, and completion rate
within 10 s. Consumer depth is sampled every 250 ms. Noisy throughput is counted
as flaky acquisitions and slow completions in the same window. The seed is
`20261209`.

## Measured results

Two complete runs were recorded. Run 2 is the `results.json` in this
repository. The tables below include both runs so the movement is visible.
Latencies are milliseconds.

### Healthy origin

| Scenario | Metric | Run 1 | Run 2 |
| --- | --- | ---: | ---: |
| baseline | start p50 | 36.4 | 28.7 |
| baseline | start p95 | 132.2 | 50.5 |
| baseline | completion p50 | 195.8 | 121.4 |
| baseline | completion p95 | 500.6 | 163.5 |
| baseline | completion rate within 10 s | 1.0 | 1.0 |
| noisy, different partition | start p50 | 47.8 | 40.2 |
| noisy, different partition | start p95 | 85.0 | 72.9 |
| noisy, different partition | completion p50 | 190.8 | 193.9 |
| noisy, different partition | completion p95 | 273.5 | 289.0 |
| noisy, different partition | completion rate within 10 s | 1.0 | 1.0 |
| noisy, same partition | start p50 | 185.6 | 49.3 |
| noisy, same partition | start p95 | 277.1 | 72.5 |
| noisy, same partition | completion p50 | 741.1 | 315.2 |
| noisy, same partition | completion p95 | 1440.7 | 682.7 |
| noisy, same partition | completion rate within 10 s | 1.0 | 1.0 |

The same-partition batch still completed in both runs, but it was slower than
the baseline in both. The ratio is more useful than the absolute number: the
same-partition completion p50 was 3.78 times baseline in run 1 and 2.60 times
baseline in run 2. The different-partition completion p50 was 0.97 and 1.60
times baseline. Start latency was 5.09 and 1.72 times baseline on the same
partition, and 1.31 and 1.40 times baseline on the other partition.

### Noisy origin and consumer depth

| Scenario | Metric | Run 1 | Run 2 |
| --- | --- | ---: | ---: |
| different partition | flaky acquisitions | 702 | 822 |
| different partition | slow completions | 24 | 24 |
| different partition | max `pending` on noisy partition | 27 | 31 |
| different partition | max `ack_pending` on noisy partition | 1 | 2 |
| different partition | max `pending` on healthy partition | 3 | 3 |
| same partition | flaky acquisitions | 494 | 793 |
| same partition | slow completions | 17 | 24 |
| same partition | max `pending` | 43 | 27 |
| same partition | max `ack_pending` | 1 | 2 |
| baseline | max `pending` | 3 | 0 |
| baseline | max `ack_pending` | 1 | 0 |

Task-level retry traffic mostly appeared as `pending`, not `ack_pending`. The
consumer was usually processing one request at a time and acknowledging it.
Flaky acquisitions moved by 60 percent between runs on the same partition
(494 to 793), which is why throughput should be read as a range rather than a
capacity claim.

### Admitted work under task-level noise

In both runs and both noisy layouts, the probe acquired its task, renewed its
lease, and settled:

| Scenario | Heartbeat timeouts | Lease lost | Settle status |
| --- | ---: | --- | ---: |
| baseline | 0 | no | 200 |
| noisy, different partition | 0 | no | 200 |
| noisy, same partition | 0 | no | 200 |

Slow tasks also settled in every noisy run. Their heartbeat latency on the same
partition had p50 133.3 ms and p95 261.8 ms in run 1, and p50 44.9 ms and p95
163.0 ms in run 2. The maximum was 296.8 ms and 237.7 ms. There were no slow
settle failures. Task-level slow and retry traffic therefore delayed healthy
work without preventing admitted work from renewing and settling in these
runs.

### Admitted work under request-failure saturation

The request-failure case is different. A separate origin with unreadable state
and 64 retained requests drove `ack_pending` to 2 and `pending` to 67 on the
shared partition. A healthy batch of five had zero starts and zero completions
within 5 s in both runs.

An already acquired probe task on that partition could not get any request
through:

| Observation | Run 1 | Run 2 |
| --- | ---: | ---: |
| Heartbeat replies | 0 | 0 |
| Heartbeat timeouts | 3 | 3 |
| `task.get` timeouts | 3 | 3 |
| Settle reply within 2 s | no | no |
| Timed-out settle committed after the failure load drained | yes | yes |

This is the important failure. The caller's timeout does not cancel a request
that is already in the stream. After the noisy origin was restored to valid
state and the queue drained, the probe task was observed as `fulfilled`, so the
timed-out settle had committed. A client must reconcile state before retrying a
timed-out mutation.

## What an overloaded caller sees

The overload test uses `connect-serve`, corrupts one origin on one partition,
and keeps publishing failing requests. It then sends callers through NATS and
Connect.

| Caller | Captured result |
| --- | --- |
| NATS `promise.create`, healthy origin on the saturated partition | No reply. The test records `timed out waiting for promise.create reply` after 3 s. |
| NATS `promise.create`, healthy origin on the other partition | `head.status: 200` with the created promise. 11.8 ms in run 1 and 4.1 ms in run 2. |
| Connect `PromiseService/Create`, healthy origin on the saturated partition | HTTP 200 with the created promise. 9.3 ms in run 1 and 2.7 ms in run 2. |
| 64 concurrent Connect creates to one origin | Run 1: 60 HTTP 200 and 4 HTTP 503. Run 2: 63 HTTP 200 and 1 HTTP 503. |
| Connect 503 body | `{"code":"unavailable","message":"CAS retry limit exceeded"}` |
| Retry hint headers | None. `retry_after` was null for every captured reply. |

There is no NATS overload reply. The caller sees only its own timeout. Connect
does not pass through the request consumer, so a NATS request backlog does not
by itself stop Connect creates. Under direct concurrent Connect writes to one
origin, the engine can return `unavailable` after CAS retries. That is a real
error response, but it has no retry-after or backoff guidance.

## Choices for reserving progress

These are owner choices. None is selected here.

1. **Partition isolation.** Reserve partitions for healthy or latency-sensitive
   origins and put noisy origins on separate partitions or engines. The cost is
   more partitions and engines, and the routing layout is fixed at bootstrap.
2. **Delivery cap plus repair.** Set `--max-deliver` so persistent request
   failures reach the advisory and free their ack slots. The options are a low
   cap with fast automated repair, a higher cap that tolerates transient
   failures, or unlimited delivery with monitoring only. Callers still get no
   reply.
3. **Separate control traffic.** Give heartbeats and settles their own subject
   and consumer, or reserve an ack slot for them. This protects admitted work,
   but it adds a second admission path and ordering questions between control
   and data requests.
4. **Per-origin fairness.** Add per-origin queues or weighted scheduling in the
   engine so one origin cannot fill a partition's pending window. The options
   are strict round-robin, weighted shares, or a per-origin concurrency cap.
   This is a design change, not a configuration change.
5. **Explicit overload replies.** Reject or defer requests with a reply that
   says when retry is useful, such as a retry-after hint or an idempotency
   token. The current NATS behavior is a silent timeout, and Connect only
   reports CAS exhaustion after the fact.
6. **Lease and retry sizing.** Increase lease TTL and heartbeat margin for
   workloads that must survive queueing, or reduce the number of retrying
   tasks. Longer leases delay failure detection, and lower retry rates reduce
   throughput.
7. **Worker isolation.** Put noisy functions in separate worker groups with
   bounded concurrency so their handlers do not consume healthy worker
   capacity. This does not fix request-consumer saturation by itself.
8. **Operational containment.** Alert on `ack_pending`, `pending`, and
   max-delivery advisories, and repair corrupt origin state quickly. This is
   the only option available entirely with current configuration, and it does
   not prevent a burst from blocking healthy work first.

## Trustworthiness

The machine was running other work. Absolute latency moved substantially:
baseline completion p50 changed by 38 percent between runs, same-partition
completion p50 changed by 57 percent, and flaky throughput changed by 60
percent. The same-partition and different-partition comparisons are the useful
part, because each scenario ran against its own baseline in the same run.

Treat completion rate, the presence or absence of lease loss, the ack-pending
ceiling, and the overload reply shapes as the robust results. Treat the
absolute latency, throughput, and the exact number of Connect 503 responses as
run-specific. The per-scenario p99 values pool only 40 healthy samples and
should not be read as stable tail estimates.
