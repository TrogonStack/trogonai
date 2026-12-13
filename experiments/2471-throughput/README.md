# #2471: why tool-call throughput stops growing with concurrency

Question: after the per-call ticker fix (#2468, PR #2498), what serializes concurrent
`describe_and_call` read_file calls on the tool-role path?

## Setup

- Commit: main at 009ef9bdb (includes #2498), plus the driver in
  `rsworkspace/crates/harness/trogonai-harness-tool-roles/examples/throughput/`.
- Host: a shared Linux bench box, AMD EPYC 7302 (32 threads), Linux 6.8, run inside the
  remote-runner builder container. CPUs limited with `taskset` (4 or 16 cores).
- Release build, line tables, no LTO. Workload: each of `conc` tasks loops
  `ToolRoleState::new` + `admit` + `describe_and_call(read_file one-kib.txt)` on a
  multi-thread tokio runtime with one worker per core. 1 s warm-up, 4 s measured,
  3 interleaved reps; tables show medians.
- Counters: `/proc/self/stat` (user/sys CPU, minor faults), tokio `RuntimeMetrics`
  (worker busy time), pprof-rs flamegraphs at 997 Hz (on-CPU only; perf is not
  available to unprivileged users on the box).
- Build: `build.sh`; matrix: `run.sh OUT {baseline|suspects|scale|profile}`;
  medians: `summarize.py cores,conc < out/baseline-run1.txt`.

## Results

Baseline, on-demand allocator (`out/baseline-run1.txt`):

| cores | conc | calls/s | p50 ms | CPU cores used | kernel share |
|---|---|---|---|---|---|
| 4 | 1 | 3600 | 0.27 | 1.00 | 0.55 |
| 4 | 4 | 7630 | 0.51 | 3.08 | 0.63 |
| 4 | 16 | 7939 | 0.49 | 3.17 | 0.63 |
| 4 | 64 | 8126 | 0.48 | 3.20 | 0.63 |
| 16 | 1 | 3454 | 0.28 | 0.99 | 0.55 |
| 16 | 4 | 6988 | 0.56 | 3.12 | 0.64 |
| 16 | 16 | 6330 | 2.38 | 3.27 | 0.65 |
| 16 | 64 | 6648 | 2.44 | 3.41 | 0.64 |

On 16 cores at conc 16, all 16 tokio workers are busy (busy 16.7) but the process uses only
3.3 cores of CPU: the workers sleep inside syscalls. Throughput is lower on 16 cores than on 4.

Allocator, 16 cores (`out/scale.txt`, same run, interleaved):

| conc | on-demand calls/s | pooling calls/s | on-demand CPU | pooling CPU |
|---|---|---|---|---|
| 1 | 3380 | 4091 | 1.39 | 1.47 |
| 4 | 6954 | 12033 | 3.42 | 4.31 |
| 16 | 5850 | 15160 | 3.32 | 6.54 |
| 64 | 5873 | 14497 | 3.41 | 6.18 |

(The scale run also ran a /proc wchan sampler thread, which added about 0.4 cores of kernel
time to every arm; the sampler printed nothing usable and is not used for any claim.)

One factor at a time, 4 cores (`out/suspects.txt`):

| variant | conc 1 calls/s | conc 16 calls/s | conc 16 CPU used |
|---|---|---|---|
| full call (baseline) | 3404 | 6534 | 2.59 |
| `ToolRoleState::new` only | 445573 | 2075357 | 4.00 |
| `admit` only | 40846 | 137218 | 4.00 |
| describe only (instantiate + describe) | 7409 | 8473 | 1.99 |
| missing file | 4390 | 6799 | 2.26 |
| pooling allocator | 4205 | 11910 | 3.78 |
| jemalloc | 3501 | 5981 | 2.27 |
| 1 tokio worker | 3473 | 3515 | 1.12 |
| `join` instead of `spawn` | 3454 | 3396 | 1.15 |

Admission and state setup scale with cores (they use all 4). The instantiate path does not:
describe-only uses 2 of 4 cores at conc 16.

Flamegraphs, 4 cores conc 16 (`out/profile.txt` holds the matching rate lines), share of
on-CPU samples whose leaf is a syscall, by caller:

| caller | on-demand | pooling |
|---|---|---|
| drop of `LinearMemory` (munmap) | 10.8% | - |
| `instantiate_async` (mmap/mprotect) | 8.0% | 2.1% |
| `ToolRoleState`/store drop (fiber stack munmap; pooling: reset) | 4.8% | 6.3% |
| `make_fiber` (stack mmap) | 2.8% | - |
| `memory_grow` (mprotect) | 1.6% | 1.6% |

## Conclusion

The serializer is the process address-space lock. The default on-demand allocator maps and
unmaps a linear memory (4 GiB reservation) and a 2 MiB fiber stack for every call; munmap
and mprotect take `mmap_lock` for writing and send TLB shootdowns to every core running the
process, so concurrent calls queue in the kernel. Adding cores adds contention, which is why
16 cores are slower than 4. Admission, blocking file I/O, the allocator and the runtime are
not the limit.

The pooling allocator (#2469) reuses slots and removes most of those calls: 2.6x at conc 16
on 16 cores. It still uses only 6.5 of 16 cores, with the store reset (madvise) and
`memory_grow` left in the kernel; `linear_memory_keep_resident` /
`async_stack_keep_resident` are the next settings to try (not measured: the follow-up run
could not start a container).

## Failed or superseded runs

- Job 20261212-140651: no output, `target/` was collected between build and run.
- Job 20261212-140807: `state` and `admit` modes never yielded and hung at conc 16; killed.
  Its baseline is kept as `out/baseline-run1.txt`; its suspects were rerun.
- Job 20261212-163813 (keep-resident sizes): container start failed, no data.
