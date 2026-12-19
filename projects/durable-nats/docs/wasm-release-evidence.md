# Local Wasm release rehearsal, 18 December 2026

This rehearsal used a macOS arm64 host, Docker NATS 2.14.6 with JetStream,
a local engine, temporary files and a simulated HTTP provider. Use the
[release gate](release-gate.md#verify-opt-in-wasm-support) again for a
different deployment, provider, engine or guest.

## Recovery and replay

The [routing fixture](../runtimes/wasm-worker/tests/artifact_routing_test.rs)
suspended three runs over each of NATS and Connect. The registry lost
the older guest and served wrong bytes for the newer digest. All stayed
pending. Atomic restoration let broker redelivery finish the three runs
with results 1, 2 and 1, task versions at least 3 and zero charged retries.
Only the local worker registry selected files by digest.

The [process fixture](../runtimes/wasm-worker/tests/process_recovery_test.rs)
killed the worker after provider acceptance. For both confirmed and expired
receipts the replacement performed one lookup, with one total write per
case. Expiry left the provider result unknown. The Rust WIT guest had SHA-256
`54f8125845c6ab91c8bee2bdcaf1f297507953c493e1d9924dde787e77560a88`.

At source `efa96565f0`, the Wasmtime 47.0.4 test worker and a separately
built 47.0.3 debugger agreed on 15 reports. Only the replay engine version
and `engine_changed` differed. The original captures and budgets were
identical for each pair. This tests an alternate patch release, without
assuming either version is deployed.

| Input | Observations on both engines |
| --- | --- |
| Two rollback guests on both transports | Four pending frontiers at `gate`, four matching completions using 17 fuel each |
| Four provider recoveries | Matching completions, 21,848 fuel for confirmed receipts and 19,992 for expired receipts |
| Finite loop from input -42 | Exhaustion at 329, first success at 330 using 330 fuel |
| Two-page initial memory with one page allowed | Reproduced memory rejection |

The initial provider comparison diverged at the first HTTP child. Enabling
ordered JSON maps in the test build changed request bytes. Sorting the keys
before encoding fixed the comparison. The worker also checks the old field
order using the current request. A changed URL must still diverge.
Both debuggers in this comparison read both encodings. A debugger that
only understands declaration order can report divergence on a sorted
HTTP record before the engine comparison reaches the guest's next step.

To repeat, [build the guest](wasm-runtime.md#build-and-test-the-rust-component)
and engine. In a separate source checkout of the same revision, enter
`projects/durable-nats/runtimes/wasm-worker`, run
`cargo update -p wasmtime --precise 47.0.3` and
`cargo build --locked --bin wasm-replay`. Set `DURABLE_NATS_COMPARE_REPLAY`
to the absolute path of that trusted executable. In the original worker
directory verify the resolved Wasmtime version and run the following.
The comparison requires two distinct versions. Without the variable the
tests exercise the local runtime alone.

```sh
cargo test --test component_test --test guest_rollback_test --test process_recovery_test \
  -- --include-ignored --test-threads=1 --nocapture
```

## Cache and history cost

Keep the compiled component cache. Defer checkpoints until measurements on
representative release workloads show that resuming a long journal exceeds
the application's latency budget. The cost of replaying 520 events warrants
tracking. A checkpoint would also need to preserve the pin, recorded values
and position of every pending effect.

The [32 observations](wasm-measurements.jsonl) identify the debug test binary,
times, settings and component hashes. This measurement preceded the HTTP
ordering fix and used only clock reads. Four rounds reversed and rotated
eight conditions, with one fresh process per trial, concurrency one and
an in-memory SDK transport. Both paths warmed the compiler with a component.
A miss warmed a different digest. A hit warmed the target. The larger guest
adds an initialized data segment. Each guest returns its memory page count.
The SDK task includes instantiation, execution and journaling. The offline
debugger uses a fresh engine and excludes capture parsing. Neither timing
isolates instantiation alone.

Times below are medians in milliseconds. Parentheses give the observed
minimum and maximum for load and replay.

| Component bytes | Reads | Cache | Worker load | SDK task | Offline replay |
| ---: | ---: | --- | ---: | ---: | ---: |
| 365 | 8 | Miss | 9.69 (7.07 to 14.37) | 1.57 | 8.38 (7.70 to 8.95) |
| 365 | 8 | Hit | 0.04 (0.04 to 0.04) | 1.80 | 8.44 (7.83 to 30.95) |
| 365 | 520 | Miss | 7.28 (6.98 to 8.67) | 12.40 | 128.66 (127.65 to 139.22) |
| 365 | 520 | Hit | 0.04 (0.04 to 0.09) | 13.92 | 129.07 (127.59 to 140.60) |
| 33,130 | 8 | Miss | 9.09 (9.05 to 10.87) | 1.69 | 11.08 (9.93 to 15.47) |
| 33,130 | 8 | Hit | 1.32 (1.23 to 1.68) | 1.51 | 10.19 (9.98 to 14.62) |
| 33,130 | 520 | Miss | 8.41 (8.09 to 9.56) | 13.23 | 133.74 (130.15 to 135.68) |
| 33,130 | 520 | Hit | 1.40 (1.23 to 2.06) | 12.74 | 134.89 (131.07 to 151.40) |

Cache hits reduced load time beyond the observed variation in every pair.
Longer journals increased replay time in every pair. Journal headers grew
from 241 to 15,603 bytes, with two flush children at 520 reads. Guest
linear memory stayed at 65,536 bytes. Whole-process RSS after replay ranged
from 29,968 to 31,104 KiB. These point samples include the allocator and
compiled code and cannot establish peak usage. Host load was uncontrolled.

From the worker directory, repeat with the same debug profile and limits.

```sh
DURABLE_NATS_WASM_MEASURE=1 cargo test --test guest_measurement_test \
  -- --ignored --nocapture --test-threads=1
```
