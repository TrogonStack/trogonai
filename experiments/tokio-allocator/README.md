# Tokio allocator contention

Checks the claim in
[If you use Tokio, you should override the default allocator](https://dial9-rs.github.io/blog/allocator-contention-in-a-tokio-service/)
against a workload shaped like ours: `serde_json` (with `preserve_order`, as in
`rsworkspace`) round-tripping a chat session (tools, messages, tool calls) of
40 kB or 400 kB.

One binary per allocator (`system` = glibc on Linux, `jemalloc`, `mimalloc`), plus
glibc with `GLIBC_TUNABLES=glibc.malloc.tcache_count=1024` (the article's
untried fallback). Modes (`src/main.rs`):

| mode | what it does |
|---|---|
| `same` | N threads, each deserializes, serializes and drops its own value |
| `cross` | N producers deserialize, N consumers serialize and drop (the article's synthetic test) |
| `tokio` | multi-thread runtime, N workers, 4N request tasks hand values to consumer tasks over mpsc |
| `local` | the `tokio` pipeline on N current-thread runtimes (thread-per-core, as Actix Web does) |

```bash
./run.sh                          # full matrix, REPEAT=3, rotating allocator order
python3 summarize.py results-*.tsv
```

## Results: a shared 16-thread Linux box, 2026-12-06

16 threads, glibc 2.44. The box was shared and loaded (load average 15 to 94), so
absolute numbers are low and noisy. Each repeat runs all allocators back to back,
so ratios are fairer than absolutes. Medians of 3 runs, 10 s each after 2 s warmup.
Raw rows are in `results/`.

| mode | threads | kB | allocator | ops/s | vs system | p99 µs | max RSS MB | runs |
|---|---:|---:|---|---:|---:|---:|---:|---:|
| same | 4 | 40 | system | 7,564 | 1.00x | 2,507 | 5 | 3 |
| same | 4 | 40 | jemalloc | 14,858 | 1.96x | 1,178 | 26 | 3 |
| same | 8 | 40 | system | 10,735 | 1.00x | 4,575 | 6 | 3 |
| same | 8 | 40 | jemalloc | 15,439 | 1.44x | 4,119 | 42 | 3 |
| cross | 4 | 40 | system | 5,729 | 1.00x | 11,791 | 10 | 3 |
| cross | 4 | 40 | jemalloc | 7,979 | 1.39x | 4,907 | 43 | 3 |
| cross | 8 | 40 | system | 10,247 | 1.00x | 10,655 | 15 | 3 |
| cross | 8 | 40 | jemalloc | 16,526 | 1.61x | 7,427 | 76 | 3 |
| tokio | 4 | 40 | system | 6,739 | 1.00x | 15,575 | 8 | 3 |
| tokio | 4 | 40 | jemalloc | 10,111 | 1.50x | 10,815 | 26 | 3 |
| tokio | 8 | 40 | system | 10,592 | 1.00x | 24,127 | 14 | 3 |
| tokio | 8 | 40 | jemalloc | 14,974 | 1.41x | 17,119 | 31 | 3 |
| local | 4 | 40 | system | 6,546 | 1.00x | 9,727 | 9 | 3 |
| local | 4 | 40 | jemalloc | 9,350 | 1.43x | 6,939 | 28 | 3 |
| local | 8 | 40 | system | 10,325 | 1.00x | 15,191 | 15 | 3 |
| local | 8 | 40 | jemalloc | 11,885 | 1.15x | 14,767 | 45 | 3 |
| same | 4 | 400 | system | 961 | 1.00x | 16,991 | 11 | 3 |
| same | 4 | 400 | jemalloc | 1,310 | 1.36x | 12,967 | 28 | 3 |
| same | 8 | 400 | system | 1,345 | 1.00x | 26,927 | 17 | 3 |
| same | 8 | 400 | jemalloc | 1,962 | 1.46x | 20,719 | 30 | 3 |
| cross | 4 | 400 | system | 832 | 1.00x | 53,855 | 37 | 3 |
| cross | 4 | 400 | jemalloc | 1,116 | 1.34x | 27,519 | 65 | 3 |
| cross | 8 | 400 | system | 1,218 | 1.00x | 72,639 | 70 | 3 |
| cross | 8 | 400 | jemalloc | 1,497 | 1.23x | 48,223 | 75 | 3 |
| tokio | 4 | 400 | system | 810 | 1.00x | 115,583 | 28 | 3 |
| tokio | 4 | 400 | jemalloc | 1,209 | 1.49x | 74,111 | 45 | 3 |
| tokio | 8 | 400 | system | 1,314 | 1.00x | 150,783 | 53 | 3 |
| tokio | 8 | 400 | jemalloc | 2,086 | 1.59x | 104,191 | 75 | 3 |
| local | 4 | 400 | system | 880 | 1.00x | 61,343 | 30 | 3 |
| local | 4 | 400 | jemalloc | 1,092 | 1.24x | 56,639 | 57 | 3 |
| local | 8 | 400 | system | 1,254 | 1.00x | 96,063 | 55 | 3 |
| local | 8 | 400 | jemalloc | 1,716 | 1.37x | 91,391 | 105 | 3 |

`threads` is per side in `cross`, so 8 means 16 threads. `local` ran as a second
job, under a lighter load (31 to 47).

### Findings

- jemalloc beat glibc in every mode and size, by 1.15x to 2.0x throughput, with a
  lower p99. In `tokio` mode it won all 12 load-matched repeat pairs.
- Unlike the article, glibc's deficit here is not mainly cross-thread: `same` and
  `local` (no cross-thread frees) gain about as much as `cross` and `tokio`. On
  this payload, with its many small `String`s and `IndexMap`s, glibc is simply
  slower. The article saw a 2.5x cross-thread gap. We saw at most 1.6x, possibly
  blurred by the load.
- Thread-per-core alone does not fix it: `local` with glibc ran no faster than
  `tokio` with glibc.
- `tcache_count=1024` is not a fallback. It helps small same-thread work but drops
  `cross` to 0.54x and multiplies RSS (up to 340 MB).
- Cost: jemalloc's peak RSS was about 1.5x to 5x glibc's at these small sizes
  (5 to 105 MB). mimalloc was about as fast as jemalloc, with the highest RSS
  (up to 187 MB).

This benchmark does nothing but serde, so it is an upper bound. In a service the
gain applies only to the share of time spent in the allocator. The next step is
to swap the allocator in one real binary and load-test it.

## Real service: trogon-gateway, 2026-12-06

`gateway/run.sh` builds `trogon-gateway` twice: with `--no-default-features` (glibc) and
with its default `jemalloc` feature. These runs used an earlier opt-in version of the
same feature. It load-tests the Linear webhook route on
the same box: HMAC check, full `serde_json::Value` parse, JetStream publish and ack,
`info` logs, and OTel exported to a discard sink (`gateway/otlp_sink.py`).
`gateway/loadgen` sends 64 closed-loop connections. Each request gets a unique
`webhookId` (so JetStream dedup never short-circuits it), the current
`webhookTimestamp` and a fresh signature. The gateway is pinned to 4 cores with 4
Tokio workers; NATS (store in `/dev/shm`, fresh per run) and the load generator get
other cores. Each run has a 3 s warmup, then 15 s measured. 5 repeats with alternating
order; load average 14 to 30. Raw rows: `results/linux16-20261206-gateway.tsv`.

| body | allocator | req/s | p50 ms | p99 ms | gateway CPU ms per 1k req | peak RSS MB |
|---|---|---:|---:|---:|---:|---:|
| 6 kB | glibc | 5,794 | 7.5 | 47.4 | 604 | 36 |
| 6 kB | jemalloc | 8,240 (1.42x) | 5.2 | 47.4 | 398 (−34%) | 77 |
| 100 kB | glibc | 591 | 74.2 | 456.7 | 3,941 | 113 |
| 100 kB | jemalloc | 1,255 (2.1x) | 32.4 | 204.3 | 2,718 (−31%) | 145 |

jemalloc used less CPU per request in 10 of 10 paired runs, and had higher
throughput in 9 of 10. The gateway was CPU-bound on its 4 cores, so the CPU
saving shows up as throughput. Peak RSS rose by 31 to 41 MB. The OTel span queue
overflowed at these rates in both builds (the SDK drops spans by default).

### Rerun with the final load generator

Same setup, after the load generator began sampling gateway CPU exactly at the
measured window's edges and draining response bodies. This run used the default
`jemalloc` feature and `--no-default-features`, under heavier load (load average
about 40). Raw rows: `results/linux16-20261206-gateway-final.tsv`.

| body | allocator | req/s | p50 ms | p99 ms | gateway CPU ms per 1k req | peak RSS MB |
|---|---|---:|---:|---:|---:|---:|
| 6 kB | glibc | 2,442 | 17.6 | 126.9 | 645 | 37 |
| 6 kB | jemalloc | 3,714 (1.52x) | 11.6 | 83.2 | 487 (−25%) | 78 |
| 100 kB | glibc | 451 | 95.5 | 587.8 | 3,929 | 119 |
| 100 kB | jemalloc | 726 (1.61x) | 57.0 | 439.6 | 2,688 (−32%) | 147 |

jemalloc had higher throughput and lower CPU per request in 10 of 10 paired runs.

## Real service: trogon-egress-proxy, 2026-12-06

`egress/run.sh` builds `trogon-egress-proxy` with glibc and, with
`egress/jemalloc-feature.patch` applied for that one build, with jemalloc. It runs the
proxy with a static policy file, cert files and audit records on a local JetStream
(`egress/loadgen` creates fresh certificates and the `AUDIT` streams per run), in
front of an echo upstream on a non-TLS port. 64 closed-loop workers:

- `connect 1 KiB`: a fresh mTLS connection per operation (full handshake, no
  resumption), CONNECT, policy check, permit audit record, 1 KiB echoed, close.
- `stream 1 KiB` / `stream 16 KiB`: one tunnel per worker, timing echo round trips.

Proxy pinned to 4 cores with 4 Tokio workers, as for the gateway. 5 repeats with
alternating order; load average 8 to 17. Medians; raw rows:
`results/linux16-20261206-egress.tsv`.

| case | allocator | ops/s | p50 ms | p99 ms | proxy CPU ms per 1k ops | peak RSS MB |
|---|---|---:|---:|---:|---:|---:|
| connect 1 KiB | glibc | 3,344 | 16.1 | 70.4 | 862 | 22 |
| connect 1 KiB | jemalloc | 3,246 (0.97x) | 15.8 | 79.7 | 813 (−6%) | 47 |
| stream 1 KiB | glibc | 78,966 | 0.61 | 3.6 | 24.7 | 19 |
| stream 1 KiB | jemalloc | 91,014 (1.15x) | 0.51 | 3.1 | 23.5 (−5%) | 32 |
| stream 16 KiB | glibc | 42,096 | 1.21 | 6.7 | 67.5 | 21 |
| stream 16 KiB | jemalloc | 38,805 (0.92x) | 1.27 | 7.4 | 76.1 (+13%) | 27 |

No consistent win: paired wins on throughput were 3/5, 4/5 and 1/5, and on CPU
3/5, 3/5 and 0/5. Connection setup is dominated by the TLS handshake and the audit
publish, and a tunnel copies through fixed buffers, so the proxy allocates little
per operation. jemalloc stays off for this crate.

The first smoke run found something bigger than the allocator: the proxy set no
`TCP_NODELAY`, so a 16 KiB round trip waited about 40 ms for a delayed ACK (1,557
round trips/s at p50 41 ms; about 45,000/s at p50 1.2 ms with it set). The table
above was measured with that fix (`fix/egress-proxy-nodelay`).
