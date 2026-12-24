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
