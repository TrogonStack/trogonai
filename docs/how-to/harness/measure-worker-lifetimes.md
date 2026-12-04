# Measure worker lifetimes offline

Use the `worker_capacity` example to measure the native Rust worker path with a
scripted model and an in-memory acknowledged journal. It exercises
`WorkerInbox`, `WorkerSession`, the production ACP prompt handler, and
`WasmSessionBackend` with an in-memory compare-and-swap store. The backend is
the Rust session implementation; no WebAssembly component is instantiated.

Run from `rsworkspace/`:

```sh
mise exec -- cargo run --release -j 2 -p trogonai-harness-acp \
  --example worker_capacity -- --sessions 16 --turns 2 --input-bytes 1024
```

The example emits JSON Lines to standard output and exits nonzero on a failed
runtime invariant or workload refusal. Capture standard output, standard error,
and the actual exit code separately. Use an optimized build for performance
decisions; debug builds are useful for smoke verification only.

## Workload and controls

Each session accepts the configured number of identified prompts before a
worker exists. A recreated inbox loads those pending inputs. Freshly opened
workers claim the journal and run the real prompt path against an immediate
scripted provider, then drop their execution resources. Later, a pending
scripted provider stream is retained per worker to measure active execution
separately from completed history. Explicit engine stop and drop must release
every provider stream.

The scripted provider returns fixed text. It never executes a tool, starts a
build, accesses a credential, or contacts a model service. The transport refuses
network operations; search, MCP, and native tools are disabled. The host
authority clock is fixed, while elapsed measurements use the process's real
monotonic clock. Host deadline waiting is parked so a synthetic timer cannot
advance the measurement into an artificial cutoff.

The example checks that queue intake and observation replay do not invoke the
model, that each completed prompt produces its expected request and settlement,
and that live stream counts return to zero after release. These are workload
controls, not a proof of external-effect idempotency.

Arguments are bounded: sessions from 1 through 128, turns from 1 through 32,
and input bytes from 1 through 65,536. Total configured initial input text is
limited to 64 MiB. Product journal limits can refuse workloads within those
runner safety bounds; record the refusal rather than increasing the limits.

## Output

The configuration record identifies the workload, clock, scope, and unsupported
categories. Optional `TROGONAI_AGENT_MEASURE_SOURCE_REVISION` and
`TROGONAI_AGENT_MEASURE_SOURCE_CONTENT_SHA256` values are included for an external runner
that records exact source identity. Do not put credentials or private content
in those variables.

| Record | Fields and meaning |
| --- | --- |
| `latency` | Stage, sample index, and actual elapsed nanoseconds for enqueue, inbox reopen, runtime open, claim/restore, run/settlement, or first observed text |
| `snapshot` | Stage, session/input/history/open-turn counts, serialized journal snapshot-and-tail bytes, input text bytes, retained worker handles, successful claims, provider requests, live provider streams, and process RSS |

RSS uses `ps` on macOS and Linux and converts its KiB result to bytes. A missing
or unsupported probe produces `null`. RSS includes shared mappings, allocator
retention, caches, and measurement overhead. Dropping workers does not imply
RSS must immediately return to the initial baseline.

Serialized journal bytes measure the opaque snapshot and event tail, not Rust
heap size, claim tables, temporary reconstruction allocations, session-backend
copies, or all retained host data. Input text bytes are a subset of journal
data and must not be added to journal bytes as though they were separate
allocations. Successful claims are cumulative; retained worker handles and
live streams describe the current stage.

`first-output` starts when the observer is constructed after claim/restore and
ends at the first text observation. It excludes runtime opening and claim
latency. Add measured phases only when the intended user journey includes them;
do not call this a component cold-start or network callback latency.

## Compare equivalent runs

Vary session count, retained text/history size, and active fraction separately.
Start with small workloads, repeat each configuration, and retain raw points
before calculating percentiles or slopes. Run configurations in fresh
processes to distinguish cumulative allocator/cache effects from workload
scaling. Keep compiler profile, hardware, operating system, source, and
executable identity with each sample.

The completed-history snapshot and held-provider snapshot describe different
lifetimes. Compare the same category across implementations. Do not divide one
RSS value by session count and claim a general per-agent cost; fixed process
overhead and shared code make that misleading.

This harness does not measure disk persistence, process-crash recovery,
WebAssembly linear memory or instantiation, subscriptions, MCP owners, tool
processes, scheduler fairness, or hosted cost. Those need their own fixtures
and resource accounting. An in-memory inbox reconstructed in one process is
not a process restart or a durable disk proof.
