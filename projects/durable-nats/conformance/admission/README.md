# Admission measurements

This directory contains the recorded fair-admission run for the live tests in
`tests/admission_live_test.rs`. The harness uses protocol-level workers over
NATS. It does not import any SDK, so the measurements describe the engine,
the broker, and the request path rather than an SDK queue.

## Question

Can healthy origins still start and finish while one origin runs slow work and
failing-then-retrying work? The tests measure the healthy origin, the noisy
origin, and the request consumer in three layouts:

- `baseline`: no noisy origin.
- `noisy_different_partition`: the noisy origin and the healthy origin map to
  different request partitions.
- `noisy_same_partition`: both origins map to the same request partition.

Two additional tests isolate the two failure modes that the main scenarios do
not combine:

- `request_failure_starvation`: an origin with unreadable state and unlimited
  request redelivery occupies both ack-pending slots on its partition.
- `admitted_work_under_request_failures`: a task is acquired before that
  saturation starts, then the test tries to heartbeat and settle it.

`overload_replies` records what NATS and Connect callers receive while the
engine is overloaded.

## Workload

The workload is fixed for every scenario unless the scenario says otherwise.

| Setting | Value |
| --- | --- |
| Engine processes | 1, in process, subscribing to both partitions |
| Broker | NATS 2.14.6 with JetStream, one replica, ephemeral container storage |
| Stream | `WORKFLOW`, limits retention, `max_age: 0`, `max_bytes: -1`, `duplicate_window: 120s` |
| Partitions | 2, `workflow.requests.*` to `workflow.requests.{{partition(2,1)}}` |
| Request consumers | one durable pull consumer per partition, `max_ack_pending: 2`, `max_deliver: -1`, observed `ack_wait: 30s` |
| Engine retry interval | `--retry-ttl 500` |
| Delivery cap | unset, so unlimited request redelivery |
| Seed | `20261209`, used for slow-operation duration jitter |
| Repetitions | 2 per scenario, each with fresh origins and a fresh broker |
| Healthy batch | 20 promises per repetition, created back to back |
| Completion window | 10 seconds from the first healthy create |
| Eventual bound | 30 seconds |
| Consumer sampling | every 250 ms, both partitions |

Worker processes are protocol-level Tokio tasks. Each one subscribes to one
worker subject and uses a semaphore for handler concurrency.

| Worker | Count | Concurrency | Work |
| --- | --- | --- | --- |
| healthy | 1 | 4 | acquire and fulfill immediately |
| slow | 1 | 4 | 30 promises, acquire with a 1500 ms lease, heartbeat every 750 ms, sleep 1600 to 2400 ms, then fulfill |
| flaky | 1 | 4 | 30 promises, acquire then release immediately, so the engine retries after 500 ms |
| probe | 1 | 1 | one 6 s admitted task with a 2000 ms lease, heartbeat every 500 ms, verify with `task.get`, then fulfill |

Every promise carries `workflow:fn` and `workflow:target`. The engine creates a
task, publishes `execute` to the target worker subject, and the worker performs
`task.acquire`, `task.heartbeat`, `task.release`, and `task.fulfill` as needed.
The healthy and probe workers share the healthy origin. The slow and flaky
workers share the noisy origin.

The same-partition and different-partition origins are chosen with the broker's
partition rule: FNV-1a 32-bit over the request subject token, modulo 2. The test
also publishes a probe message, reads the stored stream subject, and asserts the
partition before starting the engine.

## Running

The tests are ignored by default because they need Docker.

```sh
mise exec -- cargo test --locked --test admission_live_test -- --ignored --test-threads=1 --nocapture
```

Set `DURABLE_ADMISSION_RESULTS=1` to write `conformance/admission/results.json`.
Any other value is treated as a path relative to the repository root. Without
the variable, the tests do not write the file.

Set `DURABLE_ADMISSION_NATS_URL` to use an isolated external broker instead of
starting a container.

## Reading `results.json`

The top level records `seed`, the fixed `parameters`, and `scenarios`. Each
scenario contains two repetition records and a `summary` that pools the
healthy-origin samples.

- `healthyStartLatencyMs`: create time to the first `execute` delivery for
  each healthy promise.
- `healthyCompletionLatencyMs`: create time to the worker's successful
  `task.fulfill` response for each healthy promise.
- `completionRateWithinWindow`: healthy promises fulfilled within 10 seconds,
  divided by 40 across the two repetitions.
- `flakyAttempts` and `slowCompleted`: noisy-origin throughput during the
  measured window. Flaky attempts count acquisitions; each one is followed by a
  release and a later retry.
- `consumer.<partition>.pending` and `ackPending`: consumer depth sampled every
  250 ms. `pending` is waiting for first delivery, `ackPending` is delivered
  but unacknowledged. Partition numbers are reported for both partitions
  because the origin hash can place the healthy origin on either one.
- `probe`: heartbeat attempts, heartbeat timeouts, `task.get` checks that still
  showed the caller's lease, lease loss, and the final settle status.
- `workerErrors`: protocol failures seen by the workers.
- `overload_replies`: the exact reply or timeout seen on each transport.

## Caveats

- These are single-machine loopback measurements. The machine runs other work,
  so absolute milliseconds move between runs. Treat ratios between scenarios
  from the same run as the useful signal, not the absolute latency.
- Each scenario uses a fresh broker and fresh origins. Retained state does not
  grow across repetitions, but it does grow within a noisy scenario as slow
  promises resolve and flaky tasks retry.
- Task-level retries are acknowledged requests. They raise `pending` while
  `ackPending` usually stays near one. Request-level failures are different:
  a NAK with redelivery delay leaves a message in the ack-pending set, and two
  such messages fill the partition's budget.
- A caller timeout does not prove that the engine did not accept the request.
  The admitted-work test sends a settle that times out, then observes the same
  request commit after the failure load drains.
- The overload test's Connect concurrency phase sends 64 simultaneous creates
  to one origin. That is a CAS contention test, not a sustained production
  load model.
- Percentiles pool 40 healthy promises per scenario. The p99 is therefore the
  largest or second-largest sample, not a stable tail estimate.
