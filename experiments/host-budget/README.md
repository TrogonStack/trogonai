# Host budget benchmark

The benchmark rig and results behind
[ADR#0102](../../docs/adr/0102-one-host-budget-admits-builds-and-agent-commands.md).
The daemon itself graduated to
[`trogon-host-budget`](../../rsworkspace/crates/platform/trogon-host-budget/README.md).

Rounds 1–8 below ran the experiment's own build, before it graduated. Its modes map
onto the crate's lanes as follows: "16 slots" is `--lane all=slots`, "slots + small
pool N" is `--lane big=slots,min-cpu=4 --lane small=pool:N` (N = 4 is the default),
and "jobserver" is `--lane all=pool`. The crate no longer has the hybrid
(`--jobserver --max-large 2`) or backfill (`--max-bypass`), which the ADR rejected.

```sh
bash bench/linux-check.sh omarchy1-r9                  # Linux: crate tests on both backends, then the benchmarks
ARMS="slots split" SCENARIOS=mixed REPEAT=3 bash bench/linux-check.sh omarchy1-r9
SCENARIOS= bash bench/linux-check.sh check             # tests only
python3 -B bench/test_concurrent_builds.py
```

## Benchmark

`bench/concurrent_builds.py` starts cold `cargo build`s of `bench/fixture` (reqwest + rustls/ring, tokio, clap, syn), each with its own target dir, no compiler cache, asking for 8 CPUs. **quick**: 4 builds start, and 3 s later one agent rebuilds a single edited crate in a warm checkout (asking for 2 CPUs). **batch**: 8 builds at once. **mixed**: 6 builds start while 3 agents each loop touch-and-rebuild one crate in their own warm checkout, pausing 2 s between edits, until the cold builds finish. Arms: no daemon; 16 reserved slots; the same with `--max-bypass 4`; a 16-token jobserver. Peak RSS and running `rustc` are sampled every 0.2 s over the benchmark's process tree and the daemon's lease scopes. Two repetitions, the second in reverse arm order; cells show both.

omarchy1, 16 threads, 62 GB. The box was busy with other users' jobs (load average 15 and 28 before the two runs), so identical arms differ by up to ~20% between repetitions: compare effects larger than that.

| Scenario | Arm | Quick rebuild (s) | Mean build finish (s) | First build (s) | All builds (s) | Peak RSS (GiB) | Peak rustc |
| --- | --- | --- | --- | --- | --- | --- | --- |
| quick | no daemon | 1.3 / 2.0 | 36.8 / 53.4 | 36.4 / 53.1 | 37.2 / 53.7 | 7.7 / 7.4 | 33 |
| quick | 16 slots | 35.1 / 39.4 | 28.3 / 31.9 | 18.8 / 21.6 | 37.9 / 42.2 | 4.3 / 4.1 | 16 |
| quick | slots + backfill | 36.6 / 43.4 | 28.9 / 35.0 | 18.5 / 23.7 | 39.6 / 46.2 | 4.2 / 4.1 | 16 |
| quick | jobserver | **1.2 / 1.2** | 42.6 / 44.6 | 34.6 / 37.5 | 45.9 / 47.7 | 4.7 / 4.5 | 17 |
| batch 8 | no daemon | | 86.6 / 85.0 | 85.0 / 83.9 | 87.4 / 85.5 | 14.0 / 14.3 | 64 |
| batch 8 | 16 slots | | **52.6 / 59.5** | 21.0 / 20.4 | 84.3 / 98.9 | 4.1 / 4.1 | 16 |
| batch 8 | slots + backfill | | 71.1 / 53.7 | 37.9 / 22.6 | 103.4 / 85.0 | 4.0 / 4.4 | 16 |
| batch 8 | jobserver | | 71.8 / 87.6 | 31.8 / 51.3 | 80.8 / 95.5 | 4.8 / 4.8 | 16–17 |

- **Both modes cap the host.** Running `rustc` stays at 16–17 instead of 33 (4 builds) or 64 (8 builds), and peak memory at 4–5 GiB instead of 7.5–14 GiB.
- **The jobserver makes a quick job instant.** The one-crate rebuild took 1.2 s with the jobserver, the same as on an unmanaged host, versus 35–43 s queued behind cold builds with reserved slots.
- **Reserved slots finish big builds sooner on average.** Builds run in waves of two, so the mean finish is about 30% earlier than with the jobserver (27–34% across scenarios and repetitions), which shares tokens across every build and finishes them all late, like an unmanaged host but without the oversubscription.
- **Backfill did not help here**, as expected: with two 8-CPU builds holding all 16 slots, a 2-CPU job never fits. Slots + backfill behaves like slots, so its spread between repetitions (53.7–71.1 s mean) is a measure of the noise.
- Memory never got tight (48+ GB free throughout), so the free-memory and PSI gates are covered by the tests, not by this benchmark.

The natural next step is a hybrid: jobserver tokens for CPU, plus a cap on concurrently running large leases, so big builds run in waves while small jobs start at once.

### Round 4: the hybrid

`omarchy1-r4-*.json`: no daemon, 16 slots, 16-token jobserver, and jobserver + `--max-large 2`, three repetitions (order reversed on the second). The box was busier than in round 3 (load average 12–38 before the runs), so the unmanaged batch took twice as long as before and one arm's mean finish ranges 121–235 s across repetitions. Cells show the three repetitions.

| Scenario | Arm | Quick rebuild (s) | Mean build finish (s) | First build (s) | Peak RSS (GiB) |
| --- | --- | --- | --- | --- | --- |
| quick | no daemon | 2.8 / 3.7 / 2.4 | 65 / 75 / 71 | 64 / 74 / 70 | 7.6–8.2 |
| quick | 16 slots | 126 / 92 / 79 | 94 / 68 / 63 | 59 / 42 / 44 | 4.0–4.3 |
| quick | jobserver | 3.5 / 1.7 / 0.9 | 116 / 91 / 80 | 92 / 70 / 62 | 4.4–4.8 |
| quick | hybrid | **1.6 / 1.7 / 1.4** | 117 / 103 / 87 | 86 / 61 / 59 | **3.7** |
| batch 8 | no daemon | | 180 / 164 / 153 | 178 / 160 / 142 | 13.7–14.7 |
| batch 8 | 16 slots | | 167 / 121 / 235 | 80 / 44 / 83 | 4.0–4.3 |
| batch 8 | jobserver | | 214 / 157 / 223 | 137 / 63 / 116 | 4.8–5.1 |
| batch 8 | hybrid | | **184 / 136 / 122** | 77 / 74 / 47 | **3.6–3.8** |

- **The hybrid keeps the jobserver's quick job**: 1.4–1.7 s, against 79–126 s behind cold builds with reserved slots.
- **It runs big builds in waves** like slots (first build 47–77 s in batch, against 63–137 s with the jobserver), with the lowest memory of any arm.
- **Mean finish is not settled.** In batch the hybrid's median (136 s) beat slots (167 s) and the jobserver (214 s); in the quick scenario slots won (68 s against 103 s). Spreads within one arm are as large as the gaps between arms.
- **On a host shared with unmanaged work, capping only our builds cedes CPU.** With 4 builds the unmanaged arm (32 jobs) finished sooner on average than every managed arm (16): the cap does not count other users' load. A real deployment either manages everything on the host or sizes `--cpu` from what is actually idle.
- A build cache pruned the daemon's own target dir mid-run and deleted the running binary. The daemon now re-executes itself through `/proc/<pid>/exe`, which survives that, and the benchmark runs a copy.

### Round 5: a quieter start

`omarchy1-r5-quiet-*.json`, same arms. The run started after the box had no other jobs and a load under 3 for several minutes, but other jobs arrived about 7 minutes in and filled every run slot from 09:53 (load up to 161 later). Only the quick scenario's first two repetitions (load average 4 before each) ran near quiet; the rest is as noisy as round 4.

| Scenario | Arm | Quick rebuild (s) | Mean build finish (s) | First build (s) | Peak RSS (GiB) |
| --- | --- | --- | --- | --- | --- |
| quick, near quiet | no daemon | 3.2 / 2.4 | 43.9 / 55.7 | 43.5 / 55.3 | 7.8–7.9 |
| quick, near quiet | 16 slots | 41.3 / 48.8 | 32.8 / 39.4 | 21.4 / 26.6 | 4.2 |
| quick, near quiet | jobserver | 1.2 / 1.2 | 38.3 / 38.0 | 31.8 / 30.7 | 4.8 |
| quick, near quiet | hybrid | **0.7 / 1.1** | **30.8 / 33.6** | **20.4 / 22.1** | **3.5–3.7** |
| batch 8, busy | no daemon | | 126 / 124 / 210 | 124 / 121 / 204 | 13.0–13.9 |
| batch 8, busy | 16 slots | | 96 / 90 / 244 | 43 / 28 / 110 | 4.0–4.1 |
| batch 8, busy | jobserver | | 105 / 95 / 145 | 48 / 43 / 81 | 4.7–4.9 |
| batch 8, busy | hybrid | | 75 / 108 / 181 | 25 / 40 / 64 | 3.5–3.7 |

- **In the near-quiet runs the hybrid was best or tied on every measure**: the quick job in about 1 s, the earliest mean and first finish (5–15% ahead of slots), and the least memory.
- Batch 8 ran on a saturated box and does not separate the managed arms; all three beat the unmanaged host on mean finish in two of three repetitions.

### Round 6: batch 8 on a quiet box

`omarchy1-r6-batch-n8.json`. The run started after two checks with no other jobs and a load under 3, and no other job took a run slot until it ended (11:37–11:58). Load figures during the run are the benchmark's own builds. Each arm got slower over the three repetitions (no daemon 88 → 108 s) for a reason the run does not show; the arm order alternates, so compare within a repetition as well.

| Arm | Mean build finish (s) | First build (s) | All builds (s) | Peak RSS (GiB) |
| --- | --- | --- | --- | --- |
| no daemon | 88 / 108 / 109 | 87 / 107 / 108 | 89 / 110 / 109 | 13.8–14.5 |
| 16 slots | **54 / 64 / 76** | **21 / 26 / 28** | 90 / 100 / 124 | 4.0–4.1 |
| jobserver | 74 / 88 / 94 | 36 / 45 / 42 | **84 / 98 / 107** | 4.5–4.7 |
| hybrid | 68 / 68 / 73 | 22 / 23 / 25 | 112 / 112 / 117 | **3.4–3.6** |

- **Reserved slots finish identical big builds earliest on average** (median 64 s against 68 s for the hybrid and 88 s for the jobserver). Within a repetition the hybrid lost by 14 s, won by 3 s when it ran after slots, and lost by 4 s when it ran before them.
- **The jobserver finishes the whole batch first** and every build last-but-together; the hybrid finishes the batch last.
- **Each hybrid wave takes about 27–30 s against 21–23 s for slots**, with the same 16 CPUs and two builds running: two builds sharing one pool are slower than two builds with 8 private slots each. The likely cause is that the shared pool lets one build's many short jobs take tokens the other build's big crates would use; the run does not show it directly.
- Every managed arm used under a third of the unmanaged memory; the hybrid least.

### Round 7: slots plus a small pool

`omarchy1-r7-*.json`: no daemon, 16 slots, slots + `--small-pool 4` (the split), and the hybrid, three repetitions. The run started on a quiet box (load 0.9, no other jobs), but another job took a run slot six minutes in and all three were busy from 13:49, with load 20–85. Only the quick repetition 0 and batch repetition 0 ran under moderate load; read later repetitions as ordering only.

| Scenario | Arm | Quick job (s) | Mean build finish (s) | First build (s) | All builds (s) | Peak RSS (GiB) |
| --- | --- | --- | --- | --- | --- | --- |
| quick 4 | no daemon | 1.4 / 3.4 / 2.4 | 39 / 55 / 50 | 39 / 54 / 50 | 39 / 55 / 51 | 7.4–7.6 |
| quick 4 | 16 slots | 36 / 38 / 53 | 29 / 30 / 41 | 19 / 20 / 27 | 39 / 40 / 55 | 4.0–4.1 |
| quick 4 | split | **1.1 / 1.2 / 1.2** | **28** / 30 / 44 | **19** / 20 / 30 | **38** / 41 / 58 | 3.9–4.3 |
| quick 4 | hybrid | 1.1 / 1.1 / 1.6 | 29 / 29 / **38** | 19 / 19 / **25** | 39 / 39 / **51** | **3.4–3.6** |
| batch 8 | no daemon | | 85 / 114 / 128 | 84 / 111 / 121 | 85 / 116 / 132 | 13.5–14.0 |
| batch 8 | 16 slots | | 76 / 79 / 76 | 33 / 31 / 35 | 115 / 127 / 117 | 4.0–4.2 |
| batch 8 | split | | **63** / 71 / 82 | **23** / 30 / 27 | **100** / 114 / 136 | 3.9–4.1 |
| batch 8 | hybrid | | 66 / **70** / **66** | 24 / **27** / **26** | 106 / **110** / **105** | **3.6** |

- **The split fixes the slots arm's one weakness**: the quick job starts in about 1 s instead of waiting 36–53 s for a free slot, with no change to how big builds share the CPUs and no extra memory.
- **The split and the hybrid tie on the quick job** and are within noise of each other on build times; on the busiest repetitions the hybrid held up better (batch mean 66–70 s against 63–82 s).
- The hybrid still uses about 0.5 GiB less peak memory.
- Round 6's quiet-box lead for slots on mean finish should carry over to the split, since the split runs big builds exactly as slots does; this round was too loaded to confirm it.

### Round 8: agents editing while builds run

`omarchy1-r8-*.json`: no daemon, 16 slots, slots + small pool 4 and 8, and the hybrid, three repetitions. The run started on a quiet box (load 1.7, no other jobs). The mixed scenario ran alone (15:23–15:43); another job took a second run slot at 15:44, so the batch-8 cells are noisy, the third repetition most of all, and are left out here.

| Arm | Mean build finish (s) | First build (s) | All builds (s) | Small jobs run | Small job p50 / p90 / max (s) | Peak RSS (GiB) |
| --- | --- | --- | --- | --- | --- | --- |
| no daemon | 73 / 74 / 70 | 72 / 71 / 70 | 74 / 75 / 70 | 42–44 | 3.1–3.3 / 4.2–4.7 / 5.2–6.2 | 10.7–11.9 |
| 16 slots | **42 / 47 / 44** | **22 / 23 / 22** | **62 / 70 / 66** | 3 | 63–71 (each) | 4.2 |
| small pool 4 | 46 / 53 / 48 | 22 / 27 / 24 | 70 / 79 / 73 | 67–73 | **1.1–1.2** / 1.3–2.4 / 1.4–2.8 | 4.6–5.0 |
| small pool 8 | 49 / 52 / 47 | 24 / 26 / 24 | 73 / 77 / 71 | 67–73 | 1.1–1.3 / 1.4–2.5 / 1.8–2.7 | 4.6–4.9 |
| hybrid | 46 / 54 / 47 | 23 / 27 / 23 | 71 / 79 / 70 | 67–71 | 0.9–1.3 / 1.9–2.5 / 2.6–3.2 | **4.1–4.3** |

- **Slots alone starve the agents.** Each agent's first rebuild waited for every cold build to finish (63–71 s), so three agents ran three edits in the time the others ran about 70.
- **With a small pool, edits take about a second throughout**, faster than on an unmanaged host (3 s median), and the agents get through as many edits as with the hybrid.
- **That work costs the big builds about 10%**: mean finish 46–53 s against 42–47 s with slots, because small work runs on top of the 16 slots.
- **A pool of 8 bought nothing over 4.** The split and the hybrid are within noise of each other; the hybrid used about 0.5 GiB less memory.

### Round 9: the shim's kind defaults

`omarchy1-r9-*.json`: no daemon, the default lanes with the benchmark's hand-given sizes (`run --cpu 8 --mem-mb 3000` for cold builds, `--cpu 2 --mem-mb 1000` for edits), and the same lanes reached through the shim, three repetitions. In the shim arm every command is a plain `cargo build` with the shim first on `PATH`, sized by the kind table in the crate. The question is whether "a target dir already holds a build" sorts real work into the right lane. No other remote job ran, but the box was busy from outside (load before an arm 17–61), so the batch cells are noisy, the third repetition most of all.

**Every lease got its intended size**: all 42 cold builds were `cold 8cpu/3000MB`, and all 194 agent edits were `rebuild 2cpu/1000MB`, the hand-given numbers.

| Scenario | Arm | Mean build finish (s) | All builds (s) | Small jobs run | Small job p50 / p90 / max (s) | Peak RSS (GiB) |
| --- | --- | --- | --- | --- | --- | --- |
| mixed, 6 builds + 3 agents | no daemon | 75 / 77 / 75 | 75 / 78 / 77 | 43–49 | 3.1–3.4 / 3.9–4.9 / 4.8–5.7 | 11.1–11.6 |
| | hand-sized | 49 / 47 / 48 | 75 / 73 / 73 | 64–72 | 1.0–1.4 / 1.6–2.5 / 2.0–2.7 | 4.4–4.7 |
| | shim | 42 / 42 / 48 | 63 / 63 / 72 | 63–66 | 1.0–1.1 / 1.2–2.6 / 1.4–2.8 | 4.4–4.9 |
| batch, 8 builds | no daemon | 89 / 98 / 94 | 90 / 100 / 94 | | | 14.0–14.6 |
| | hand-sized | 57 / 61 / 67 | 93 / 99 / 114 | | | 3.9–4.2 |
| | shim | 57 / 57 / 90 | 91 / 94 / 143 | | | 3.9–4.0 |

- **The shim matches hand sizing.** Same lanes, same lease sizes, and results within the run-to-run spread; its third batch repetition started under the heaviest outside load.
- **Going through the shim costs nothing measurable**: edits took about a second, as with hand-given sizes.

Earlier results (`omarchy1-corrected-*.json`, `omarchy1-n*.jsonl`) came from the supervisor backend in a PID namespace; the `.jsonl` files used launch-order waits and overstate first and mean finish times.

## References

- GNU make jobserver, `fifo:` form. [POSIX Jobserver](https://www.gnu.org/software/make/manual/html_node/POSIX-Jobserver.html)
- cgroup v2 `cgroup.kill`, `cgroup.events`, `memory.high`, `memory.peak`, PSI. [Control Group v2](https://www.kernel.org/doc/Documentation/admin-guide/cgroup-v2.rst)
- Buck2 runs each action in its own cgroup and can freeze actions under memory pressure. [Buck settings: resource_control](https://buck2.build/docs/concepts/buck_settings_reference/)
- The repository's held launch and cleanup receipt. [Supervisor control protocol](../../rsworkspace/crates/platform/sandbox-command-supervisor/README.md)
- Shared and exclusive advisory locks; stdio handles passed over a Unix socket. [flock(2)](https://man7.org/linux/man-pages/man2/flock.2.html) · [unix(7)](https://man7.org/linux/man-pages/man7/unix.7.html)
