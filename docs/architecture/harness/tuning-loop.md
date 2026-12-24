# Harness tuning loop

This is the design for an automated loop that improves the harness from
measurements instead of model training. It is not implemented yet; no
automated tuning loop runs today. The loop may only start once the checks
below are part of the procedure and the bench summarizer reports regressions.

The loop compares a frozen baseline harness with candidate changes. A
candidate is accepted only on evidence that survives task reshuffling,
multiple task sources and the regression list. See
[run controlled experiments](https://github.com/TrogonStack/trogonai/blob/main/.agents/skills/run-controlled-experiments/SKILL.md)
and [ADR#0103](../../adr/0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
for the measurement rules; [ADR#0104](../../adr/0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md)
and [ADR#0072](../../adr/0072-agents-improve-through-recorded-candidates.md)
cover recorded candidates and blind scoring on the platform.

## Loop outline

1. Freeze the baseline commit, binary, model, prompt and runtime settings.
2. Pick candidate edits before seeing evaluation results. Record the edit and
   the reason in a candidate record.
3. Run the baseline and candidate on the same task set, same model, same
   limits, same attempts and same grading. Interleave or randomize arm order
   and record the order seed, concurrency and run settings.
4. Run `realrepo/summarize.py` on the results. For every arm pair it prints
   the tasks that passed before and failed now, not only the net pass rate.
5. Run the reshuffled-task check and the multi-source check below.
6. Reject the candidate if any check fails. Keep failed and superseded runs
   visible with the reason; promote only an accepted candidate, and record the
   evidence that supported it.

## Regression gate

Every bench A/B report lists old-pass/new-fail regressions per arm pair.
`summarize.py` reports the tasks one arm passed and the other failed on every
trial, over the tasks both ran, in both directions. A task counts as passed
when any trial passed and as failed when no trial passed.

A net pass-rate gain never cancels a regression. If the candidate loses a
task the baseline solved, the candidate is rejected unless the loss is
separately explained and accepted as a deliberate tradeoff before promotion;
the regression still appears in the report. Gains on a single suite or a
single task set are not enough.

## Reshuffled-task check

Before accepting a candidate, rerun the comparison on a reshuffled task set
and require the improvement to survive:

- **Order reshuffle.** With a recorded seed, shuffle task order and attempt
  order identically for both arms, then rerun. This detects position, caching,
  concurrency or ordering effects that make a fixed order look better. The
  shuffled run must keep the paired gain and must still list regressions.
- **Split reshuffle.** With a recorded seed, re-partition tasks into
  development and held-out folds so tasks previously used to choose the
  candidate are held out. Repeat across folds that cover every task at least
  once. Require the gain on held-out tasks, not only on the fixed development
  split, and report each fold's old-pass/new-fail regressions.
- **Record the check.** Store the seed, fold assignment, task manifests and
  per-task outcomes with the run. A candidate that wins only on one fixed
  order or split, or whose gain disappears when tasks are reshuffled, is
  rejected as overfit to the benchmark.

## Tasks drawn from several sources

A tuning run draws tasks from several independent sources, not one suite:

- Include at least two sources with different task origins and failure
  shapes, for example the local real-repo bug-fix suite and a pinned
  registry suite such as `terminal-bench/terminal-bench@5`. Add further
  sources when available.
- Pin each source's manifest (ref, versions, digests) with the run, as
  `bench.py` and `export.py` already do. Keep task names namespaced by
  source when combining them.
- Keep development tasks and held-out tasks from every source. Do not let one
  source supply all tuning tasks or all held-out tasks.
- Report pass rate, paired difference and the old-pass/new-fail regression
  list per source as well as pooled. A pooled gain driven by one source while
  another source regresses is not accepted.
- If only one source is available, the loop is paused rather than treating
  one suite as sufficient evidence. The same source cannot be both the only
  tuning set and the only validation set.

## Wiring and records

`bench.py` runs arms through one capture proxy and records settings and the
suite manifest in `suite.json`; `export.py` writes the clean `results.jsonl`
and `run.json`; `benchdb.py` keeps runs comparable only when settings match.
The tuning loop must use those records, not ad-hoc local scores, so every
accepted change points back to the runs, seeds, task sources and regression
lists that supported it.
