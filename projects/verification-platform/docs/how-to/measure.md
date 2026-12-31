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

Create a private manifest from the exact checkout that will be measured.

```sh
python3 -B projects/verification-platform/baseline.py init \
  --output .trogonai/verification/baseline.manifest.json
```

The manifest pins the full Git revision, host information, four workloads and
the four phase slots. A producer may expose only one combined build-and-solver
command. Keep that limitation as an `unavailable` phase reason instead of
copying a guessed split into the record.

Capture one or more attempts into a new private file.

```sh
python3 -B projects/verification-platform/baseline.py run \
  --manifest .trogonai/verification/baseline.manifest.json \
  --output .trogonai/verification/baseline.run.json \
  --repeats 3
```

The runner refuses a checkout whose revision differs from the manifest. Each
phase records a monotonic duration, exit status and output digest when it has a
command. An unavailable phase retains its reason. The runner never stores
producer output in the baseline record and creates the output with owner-only
permissions. A complete TODO-001 acceptance still requires a reviewer to fill
the producer-specific commands, expected inventories, controls and exclusions,
then reproduce the resulting settings and samples.
