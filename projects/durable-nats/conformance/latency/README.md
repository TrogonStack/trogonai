# Latency baseline

This directory records serialized request counts, payload bytes, and latency
for one fixed workflow shape on the NATS request transport and the Connect
HTTP request transport. It records a baseline only. It has no pass/fail
latency budget.

## Reproduce

Run from the repository root:

```sh
mise exec -- uv run --directory sdks/python python ../../conformance/latency/run_latency.py --seed 20261209 --delay-ms 0 --control-delay-ms 2 --repetitions 7 --history-lengths 1 10 50 200 --fanout-width 4 --timer-timeout-ms 500 --output conformance/latency/results.json
```

The command builds the engine, starts a disposable `nats:2.14.6` container on
random loopback ports, starts `connect-serve`, runs all cells and delay
controls, writes `conformance/latency/results.json`, and removes the broker
and engine. Docker, `mise`, and `uv` are required.

## Recorded run

- Engine commit: `c840deaddc6835637be413e2ce9b4ba5ff3762f7`.
- Engine protocol: `2026-04-01`; task retry TTL: 5000 ms.
- Engine binary SHA-256:
  `0836e03da4bc78dbf7cf64a1a0736df85e9c0c31d67b7998207607744381dfc7`.
  The start and end hashes match.
- Python SDK: version `0.1.0`, loaded source tree SHA-256
  `a010381c9d7af4b591477c25c0b4c43d855d177fa0fd8bdb8a08a049405e4c7d`.
  The start and end SDK hashes match.
- Python runtime: `3.12.14`.
- Seed: `20261209`; histories: 1, 10, 50, and 200 ordinary LFI steps;
  repetitions: 7 per cell; fan-out width: 4; timer timeout: 500 ms.
- Broker: `nats:2.14.6`, JetStream enabled, loopback-only ports, 1,048,576
  byte maximum payload, 67,108,864 byte maximum pending, 9,449,899,008 byte
  JetStream memory limit, and 5,094,774,432,768 byte JetStream store limit.
- Main matrix delay: 0 ms. Isolated controls: 2 ms per coalesced batch in each
  direction, a 4 ms nominal round trip. See the delay section below.
- Overall working-tree digest changed during the run, from
  `793da5d76a01e551010cf44f69993ca8c03ad8bb8ec1defcf2a61567f6cbcfac`
  to
  `f4413dd700a11bb173eddb81bfe9fd96b4ec078f5419c48648090e5df92946f1`.
  The engine binary and Python SDK tree hashes stayed constant, so the
  recorded binary and SDK are the ones used for every sample.

`results.json` also contains the per-sample request kinds, TCP-link bytes,
connection counters, seed plan, artifact hashes, delay fits, and full
percentile inputs.

## Method

### Topology

Each link passes through its own loopback TCP proxy. The proxies count bytes
and can add delay independently.

| Link | Path | Traffic |
|---|---|---|
| `client_nats` | Python client to broker | NATS requests and push delivery |
| `worker_nats` | Python worker to broker | NATS requests and execute delivery |
| `client_http` | Python client to engine | Connect JSON HTTP requests |
| `worker_http` | Python worker to engine | Connect JSON HTTP requests |
| `engine_nats` | Engine to broker | JetStream operations, timers, and worker dispatch |

The main matrix uses zero injected delay. The delay controls set exactly one
link to 2 ms while all other links stay at zero. The proxy coalesces bytes
that arrive together and delays each forwarded batch once in each direction.
The 4 ms control RTT is therefore a nominal value, not a claim that every
application request takes exactly 4 ms.

### Isolation and counting

Every repetition uses a fresh origin, client, worker, and set of root IDs.
Repetitions do not share retained roots with earlier samples. The recorded
history length is the only workflow history in that origin.

Requests are counted at the Python SDK `Network.send` boundary. Heartbeats
are excluded. Worker execute messages and client push notifications are
receives, not requests. Engine-internal broker requests are not counted as
requests; their TCP bytes are measured on `engine_nats`.

Payload bytes are measured at the SDK boundary. NATS counts publish payloads
and message data. Connect counts HTTP request and response bodies. NATS
headers, NATS protocol bytes, HTTP headers, and TCP framing are excluded from
payload bytes and included in the separate TCP-byte counters.

Latency percentiles use the nearest-rank method over the seven repetition
latencies. Request counts and byte totals in the table are medians over the
same seven samples. Per-request latency percentiles are in `results.json`.

### Phases

Let `H` be the ordinary LFI history length. Each LFI step creates and settles
one child promise.

| Phase | Measured boundary and workflow | Journal entries | Request formula |
|---|---|---|---:|
| `first_execution` | Fresh root. Starts before `promise.create` and ends when the root push is observed. | `H` | `2H + 6` |
| `resume_replay` | The root executes `H` LFI steps and one LFC gate, then suspends. Starts when the client settles the gate and ends when the resumed root push is observed. Includes the release request and replay. | `H + 1` | `H + 6` |
| `timer_wake` | The root executes `H` LFI steps, then creates an external wait with a 500 ms timeout and suspends. Starts at the whole-second JetStream scheduled firing instant and ends when the resumed root push is observed. | `H` | `H + 5` |
| `fanout` | Fresh root. After `H` LFI steps, it creates four detached children. Ends when the parent push and all four worker settle acknowledgements are observed. Child values are verified with reads outside the measured window. | `H + 4` | `2H + 14` |

The timer phase uses an external wait with `timeout_at` because the Python
`ctx.sleep` implementation uses `asyncio.sleep` and does not suspend the task.
The external wait exercises engine timer settlement, callback wake, replay,
and worker completion. JetStream schedules have whole-second precision, so
the measured boundary is the scheduled firing instant, not the original
request start.

The fan-out phase uses the SDK's detached effect. Those children run as
concurrent local asyncio tasks in the worker. The request count is the total
across concurrent children, not a serialized critical-path count.

## Results

All byte values are payload bytes. Requests are dependent SDK requests as
defined above.

| Transport | Phase | History | Requests | Bytes sent | Bytes received | p50 ms | p95 ms |
|---|---|---:|---:|---:|---:|---:|---:|
| nats | first_execution | 1 | 8 | 2550 | 4337 | 22.3 | 24.6 |
| nats | first_execution | 10 | 26 | 8908 | 12877 | 98.9 | 107.3 |
| nats | first_execution | 50 | 106 | 37228 | 50917 | 575.9 | 617.3 |
| nats | first_execution | 200 | 406 | 144644 | 194485 | 4292.4 | 4506.6 |
| nats | resume_replay | 1 | 7 | 2156 | 4144 | 20.6 | 22.1 |
| nats | resume_replay | 10 | 16 | 4163 | 8591 | 52.2 | 60.0 |
| nats | resume_replay | 50 | 56 | 13003 | 28307 | 272.1 | 277.7 |
| nats | resume_replay | 200 | 206 | 46678 | 102791 | 5015.9 | 7178.8 |
| nats | timer_wake | 1 | 6 | 1505 | 3497 | 20.3 | 28.4 |
| nats | timer_wake | 10 | 15 | 3465 | 7918 | 46.4 | 52.0 |
| nats | timer_wake | 50 | 55 | 12145 | 27606 | 273.7 | 300.1 |
| nats | timer_wake | 200 | 205 | 45209 | 101925 | 2819.6 | 2845.8 |
| nats | fanout | 1 | 16 | 5533 | 8726 | 186.2 | 275.3 |
| nats | fanout | 10 | 34 | 11783 | 17322 | 130.4 | 145.7 |
| nats | fanout | 50 | 114 | 39463 | 55442 | 689.6 | 2917.6 |
| nats | fanout | 200 | 414 | 144514 | 199348 | 4792.9 | 4965.5 |
| connect | first_execution | 1 | 8 | 1594 | 3476 | 29.4 | 40.7 |
| connect | first_execution | 10 | 26 | 5934 | 10198 | 528.3 | 620.3 |
| connect | first_execution | 50 | 106 | 25294 | 40158 | 742.2 | 860.1 |
| connect | first_execution | 200 | 406 | 99111 | 153432 | 5495.6 | 5551.2 |
| connect | resume_replay | 1 | 7 | 1147 | 3317 | 21.5 | 23.3 |
| connect | resume_replay | 10 | 16 | 2170 | 6770 | 51.6 | 56.0 |
| connect | resume_replay | 50 | 56 | 6650 | 22090 | 255.3 | 334.1 |
| connect | resume_replay | 200 | 206 | 23972 | 80070 | 1949.8 | 2026.7 |
| connect | timer_wake | 1 | 6 | 787 | 2853 | 29.0 | 39.1 |
| connect | timer_wake | 10 | 15 | 1765 | 6296 | 48.4 | 52.7 |
| connect | timer_wake | 50 | 55 | 6085 | 21576 | 256.1 | 269.5 |
| connect | timer_wake | 200 | 205 | 22798 | 79399 | 2016.6 | 2266.1 |
| connect | fanout | 1 | 16 | 3697 | 7089 | 71.3 | 80.9 |
| connect | fanout | 10 | 34 | 7928 | 13861 | 184.3 | 198.1 |
| connect | fanout | 50 | 114 | 26647 | 43901 | 765.0 | 788.9 |
| connect | fanout | 200 | 414 | 98102 | 157525 | 6826.9 | 10962.9 |

## Delay proof

Each control first measures with all proxies at zero delay, then delays one
link by 2 ms per batch in each direction and repeats the same operation. A
fresh origin and worker are used for every worker-control sample. The table
shows added latency and the slope of a linear fit of latency against
dependent requests.

| Isolated link | Request transport | Added latency with 2 ms delay | Zero-delay slope ms/request | Delayed slope ms/request |
|---|---|---|---:|---:|
| `client_nats` | nats | 1 request: +5.3 ms; 5: +27.7 ms; 20: +110.2 ms | 1.41 | 6.93 |
| `client_http` | connect | 1 request: +5.0 ms; 5: +26.9 ms; 20: +112.5 ms | 1.48 | 7.15 |
| `engine_nats` | connect | 1 request: +4.9 ms; 5: +26.9 ms; 20: +108.0 ms | 1.49 | 6.91 |
| `worker_nats` | nats | history 1, 8 requests: +29.0 ms; history 10, 26 requests: +135.4 ms; history 50, 106 requests: +582.0 ms | 5.09 | 10.72 |
| `worker_http` | connect | history 1, 8 requests: +22.2 ms; history 10, 26 requests: +113.9 ms; history 50, 106 requests: +616.7 ms | 5.95 | 12.08 |

The delayed fits are linear with request count. The `engine_nats` control is
the direct engine-to-broker proof: a Connect client issues `promise.get`, the
HTTP path stays at zero delay, and only the engine's broker link is delayed.
The client and worker controls independently prove the SDK links. Added
latency can exceed the nominal 4 ms RTT because one SDK request causes
multiple proxied broker or engine messages.

## Connections

The run recorded `natsConnectionsReused: true` and
`httpConnectionsReused: true`. A client and worker were created for each
sample and reused for all requests in that sample. Across 224 samples and the
delay controls, the proxies accepted 480 NATS SDK connections and 436 HTTP
connections. The engine held one broker connection. At the end of the run,
active connections were 1 on `client_http`, 1 on `worker_http`, 1 on
`engine_nats`, and 2 on each NATS SDK link.

## Limits and unmeasured items

- The main matrix is a loopback zero-delay baseline, not a WAN or production
  latency claim. Use the delay controls to choose an RTT before setting a
  budget.
- Fan-out is local detached work, not server-dispatched remote-worker fan-out.
  No remote worker placement, queueing, or cross-host scheduling is measured.
- The timer phase measures an external wait expiring through the engine
  timer path. It does not measure the Python SDK's local `asyncio.sleep`
  implementation.
- Engine-internal request counts are not measured. Only SDK requests and
  proxy-side TCP bytes are recorded.
- No packet loss, jitter distribution, reconnect, broker failover, cluster
  behavior, or multi-host round trip is measured.
- Seven samples per cell make p95 sensitive to one slow sample. The table
  reports those samples without smoothing or outlier removal.
- Journal verification reads and fan-out child value checks run after the
  measured windows. Their requests are not included in the table.

A future budget should name the engine and SDK hashes, hardware or runner,
topology, injected RTT, sample count, and which table column it constrains.
The request formulas and delay slopes in this directory are the anchors for
that separate decision.

## Rust journal read timing

After the shared executor change, a separate local probe timed one
`promise.get` at a time. Native requests use a reply inbox and pass through
the JetStream request stream and its pull consumer. The server publishes
the reply before acknowledging the request. Connect posts directly to the
HTTP adapter. Both adapters call the same executor and load JetStream KV.

Each run used a new Docker NATS 2.14.6 broker, one partition, one engine
and a pending Wasm workflow with 200 settled child calls. The Rust client
warmed both connections with 20 reads each. It read each child over both
transports, alternating which went first, and verified each result. Across
three runs all 1,200 measured reads took one dispatch attempt.

| Median time per read (ms) | Native NATS | Connect |
|---|---:|---:|
| Client call | 7.39 | 5.17 |
| Before executor entry | 1.40 | 0.36 |
| Executor, including KV | 3.42 | 3.41 |
| KV load alone | 2.59 | 2.63 |
| After executor exit | 1.51 | 0.71 |
| Total outside executor | 3.41 | 1.35 |

Temporary release instrumentation recorded client and executor entry times
on the same host and monotonic durations around the client call, executor
and state load. Time outside the executor is the client duration minus
executor duration for each read. Medians are computed independently.
Native NATS spent longer outside the executor in 501 of 600 pairs. The
median paired difference was 1.67 ms outside and 0.02 ms inside.

These figures include SDK work, scheduling and instrumentation on a busy
macOS arm64 host. They do not isolate broker persistence, consumer polling
or inbox setup individually. They measure a single read and cannot predict
[full workflow recovery](../../docs/wasm-runtime.md#measure-recovery-locally).
