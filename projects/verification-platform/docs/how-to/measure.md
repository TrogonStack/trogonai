# Measure whether verification gets faster

[Documentation](../README.md) · Proposed evaluation · [Repository measurement rules](../../../../experiments/README.md#measurements)

The main question is how long it takes a contributor to get a **correct, actionable answer** for a fixed change. Measure the time to the first useful result separately from the time to finish all required checks. A filtered run that omits required evidence cannot win a full-run comparison.

## Fix the workload and grading

| Workload | Ground truth to preserve |
| --- | --- |
| Journal guard mutation | Guarded configuration passes, refresh mutation violates the named property. |
| Store theorem or scheduler proof change | Exact theorem inventory, approved axiom policy, source correspondence where applicable, positive case and required negative controls. |
| Scheduler removal, duplicate creation and missing schedule | Same command inputs, assertions, named tests and complete finite exploration for each scenario. |
| Dependency-only change | A full independent run identifies affected results. An unrelated edit cannot silently suppress a required check. |
| Incomplete result | Missing receipt, changed source, interrupted checker or zero tests never produces an admissible verdict. |

Pin each fixture's revision, tool versions and expected inventory before trials. Label a focused diagnostic and a full producer run separately. Include a no-change repeat, a single relevant edit and an unrelated edit.

## Change one factor at a time

| Question | Baseline | Treatment | Measure |
| --- | --- | --- | --- |
| Can someone find the correct check sooner? | Existing repository guides | Same guides plus catalog | Time from prompt to correct command and scope explanation, wrong choices and help requests. |
| Can someone author a useful new check sooner? | Copy an existing example manually | Reviewed starter template | Time to a passing case plus the intended failing control, reviewer corrections and omitted assumptions. |
| Can we reduce startup cost? | Bypass one eligible build cache | Enable only that cache | Setup, compile and checker time separately, input identity and output equivalence. |
| Can we avoid irrelevant reruns? | Full required set | Conservative resolver with fixed cache state | Wall time, executed work, missed obligations and reason for every reuse. |
| Can we shorten the critical path? | Serial execution | Bounded parallelism over identical selected work | Wall time, peak memory, CPU time, tool failures and the same verdict inventory. |

## Run and interpret trials

1. Use the same hardware allocation, toolchain, source, fixtures, access, logging and timing boundaries. Record host contention. For discovery trials, rotate comparable tasks and counterbalance order to reduce learning effects.
1. Measure cold and warm runs as different cohorts. Restore the same starting state for each pair using isolated fixtures. Never clear another user's shared build cache. Preserve project toolchain and build-directory policies.
1. Repeat both conditions and alternate their order. Capture setup, waiting, execution, import and reporting durations with a monotonic clock. Include failures, cancellations and superseded runs.
1. Keep a row per trial with workload ID, revision, input digest, settings, cache state, concurrency, tool versions, execution order, elapsed times, verdicts, coverage, artifact references and reason for any exclusion.
1. Compare paired differences and their spread. Report raw samples, median, variation, resources and uncertainty. Separate faster startup from less work. If workload or coverage changes alongside a treatment, rerun with that factor controlled.
1. Compare selected results against the full reference inventory and deliberately altered fixtures. Reject an optimization that misses a required change, accepts stale evidence, weakens a witness or bypasses a local restriction.

No performance improvement is claimed yet. Set performance targets after the [baseline work](../../_TODO.md#baseline-and-authoring) identifies the dominant delay.

## Record a baseline

Use a clean checkout with [Scheduler extraction tools](../../../scheduler-proof/SETUP.md),
Docker, and [local Hydro prerequisites](../../../hydro-verification/README.md).
Run the following commands from the repository root. Choose a new output
path for each capture. The runner creates private files and refuses to
overwrite them.

```sh
mise exec -- python3 -B projects/verification-platform/baseline.py init \
  --output .trogonai/verification/manifest.json
mise exec -- python3 -B projects/verification-platform/baseline.py run \
  --manifest .trogonai/verification/manifest.json \
  --output .trogonai/verification/samples.json --cache mixed --repeats 2
```

The manifest fixes the commit, host platform, Python version, prerequisites,
commands, controls and exclusions. The runner rejects duplicate fields,
changes to the manifest and dirty checkouts. Each process has a 30-minute
deadline and an 8 MiB output limit. A failed or unexecuted workload leaves a
row and makes the command exit unsuccessfully. The runner keeps a digest
of successful process output and checks its inventory before reporting success.

Choose `--cache cold` only for a fresh workload cache and `--cache warm`
only for a previously populated one. Use `mixed` when the state varies or
is unknown. This labels the first pass. Later passes use `repeat` because a
failed first attempt might leave incomplete caches. Keep separate capture
files for independently prepared conditions. No command clears shared caches.

### Interpret elapsed nanoseconds

Discovery resolves the catalog and producer inputs. Reporting validates the
output and constructs the observation. The final JSON write is outside the
timing window. Add the elapsed fields within a row for the measured total.

| Workload | Timing boundary | Required observation |
| --- | --- | --- |
| Journal TLC | Combined launcher, pinned jar setup, container startup and exploration | Guarded passes and RefreshGuard violates AtMostOnce, each with a positive state count |
| Store Lean | Solver includes pinned Lean startup and checking the hand translation | Every store law has an axiom-free report |
| Scheduler source | Build covers Rust extraction, solver covers projection and proof including mutations, overhead covers remaining launcher and receipt work | Fresh extraction, complete theorem inventory and all mutation witnesses |
| Hydro | Build compiles the locked decisions test without running it. Combined covers the owner launcher, incremental build checks, generated code and exploration | Complete named scenarios and exact exhaustive counts |

Combined times cannot establish solver-only performance. A capture carries
no release authority. Hydro stays local, including its build step.

## Reproduce the local baseline

Start with a clean, new checkout of `ad61ceb4f022fdb030df1360d59b32f4cabb445e`.
Prepare the pinned toolchains and Docker image without building Hydro.
Check that Cargo configuration and any build manager will give Hydro an
empty target directory once `CARGO_TARGET_DIR` is unset. If the target is
populated or you cannot verify its state, use the [mixed capture](#record-a-baseline)
instead. Never clear a shared cache.

Run this from the repository root. The ignored `.trogonai/` directory keeps
the checkout clean. Both passes share the manifest and caches. A failed
cold pass stops the trial before the warm pass.

```sh
(
  set -e
  unset CARGO_TARGET_DIR
  mkdir -p .trogonai/verification
  trial=$(mktemp -d "$PWD/.trogonai/verification/trial.XXXXXXXX")
  export XDG_CACHE_HOME="$trial/cache"
  mkdir "$XDG_CACHE_HOME"
  printf 'Trial directory: %s\n' "$trial"
  runner=projects/verification-platform/baseline.py
  mise exec -- python3 -B "$runner" init --output "$trial/manifest.json"
  for state in cold warm; do
    mise exec -- python3 -B "$runner" run --manifest "$trial/manifest.json" \
      --cache "$state" --repeats 1 --output "$trial/$state.json"
  done
)
```

The sample manifest records macOS on arm64 and Python 3.14.5. The TLC
launcher used `-workers auto`. The CPU allocation and actual worker count
were not recorded. For new trials, record both alongside the manifest.

Cold refers to the checkout's Hydro build and TLC jar cache. The system
toolchains, Docker image and shared compiler cache were available for both
passes. The Scheduler extracts into a new directory every time. Other
compilations shared the host, so these samples demonstrate the timing
boundaries and coverage only. They cannot establish a speedup.

Times are milliseconds rounded to three decimal places. A blank cell means
that the producer did not expose that stage independently.

| Pass | Workload | Discovery | Build | Solver | Combined | Overhead | Reporting |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| cold | journal-tlc | 23.404 |  |  | 4172.218 |  | 0.497 |
| cold | store-lean | 30.257 |  | 3311.330 |  |  | 0.664 |
| cold | scheduler-proof | 22.121 | 68781.142 | 44452.014 |  | 2579.678 | 80.448 |
| cold | hydro | 184.033 | 65185.208 |  | 31949.372 |  | 1.185 |
| warm | journal-tlc | 31.454 |  |  | 4066.522 |  | 0.492 |
| warm | store-lean | 34.220 |  | 3609.107 |  |  | 0.451 |
| warm | scheduler-proof | 27.952 | 78987.094 | 39734.773 |  | 3096.322 | 30.952 |
| warm | hydro | 152.408 | 1798.979 |  | 10534.171 |  | 0.737 |

Both passes succeeded. Guarded visited 41,264 distinct states. RefreshGuard
violated `AtMostOnce` after 604 and 657 distinct states respectively.
Parallel exploration can find the counterexample in a different order.
Both passes reported nine axiom-free store laws, 14 Scheduler theorems and
four rejected Scheduler mutations. Hydro explored 70 removal, 20 duplicate
creation and 10 missing schedule orderings. No selected scenario was skipped.
