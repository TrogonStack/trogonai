# Audit: harness changes tuned on one model

Part of the model profiles research corpus. Inventory taken 2026-12-06 from
merged pull requests since 2026-11-25 and `main` at `a08aa50af`. Paths are
relative to `rsworkspace/crates/harness/`.

Most harness changes in this period were measured on one local model,
qwen3.6-35b-a3b, and then applied to every model. This document lists the
ones that change what the model sees, sorts them by how they work, and
records which of them were checked on a stronger model.

## Inventory

"Strong model checked" means the pull request or its experiment measured a
hosted frontier-class model (here, ergo) as well as qwen.

### Per-turn guidance notes

| PR | What the model gets | When | Strong model checked |
|---|---|---|---|
| #1682 | Test-integrity note: a request to make tests pass is not permission to change them | Every user turn | No. qwen test edits 9/10 → 0/10 |
| #1956 | Skill hint: installed skills whose descriptions match the request; load one even when the answer seems known | Each turn with a matching skill | No. qwen 13/32 → 32/32; a second local model already 16/16 without it |
| #1902, #1957, #2100 | Project notes opening note and send-backs | Only with `project_notes` on (off by default) | No |

### Answer re-check loops

| PR | What the model gets | When | Strong model checked |
|---|---|---|---|
| #1839, #1881 | The answer goes back: "check your work against the original request" | Headless ask, after a file write, from step 50 | Yes, real-repo suite: turning it off saved nothing (below). On short tasks 0 of 48 reviews changed a file and cost 28% of input |
| #1746 | Malformed answer sent back once more | Malformed provider answer | Robustness, not tuning |

### Time and deadline notes

| PR | What the model gets | When | Strong model checked |
|---|---|---|---|
| #1929, #1979, #1948 | Time left, pacing, wind-down every step of the last quarter | Only with `--max-duration` | No |
| #2043, #2053 | Subagent report due; tools taken away when time is up | Subagents with a run clock | No. qwen children ignored the note in 5 of 8 |

### Tool-result shaping

| PR | Change | Strong model checked |
|---|---|---|
| #1880 | Offload results above 6 KiB (was 16 KiB) | Yes: 16 KiB cost the stronger model 33% more input (below). qwen −16% input |
| #1801, #1846 | Keep head and tail of clipped output | No, but opencode and pi do the same |
| #1901 | Keep failure lines from the cut middle | Yes: ergo log-failure 18 → 12 calls |
| #1848, #1872, #1817, #1842 | Show saved logs verbatim; byte offsets on matches; readable handles | Bug fixes any model needs |

### Wording of the system prompt and tool descriptions

| PR | Change | Strong model checked |
|---|---|---|
| #1664 | Shorter tool descriptions | No |
| #2052 | Calmer prompt, fuller `read_tool_result` text | Yes: within noise on qwen and ergo |
| #1974, #2057 | Verify rule added, then reverted | Yes: ergo +17% input with the rule |
| #1727, #1870 | Code-mode and MCP error-teaching text | No |

Excluded as fixes any model needs: #1722, #1770, #1835, #1818, #1853, #1912,
#2088, #1983, #2021, #1905, #1994, #2076.

## Which changes the audit can test

The nine-task cost bench runs a single headless turn, so a per-turn note is
sent once per run and costs one paragraph. What matters is whether a strong
model needs the note at all. Two suites measure that directly:

- [test-integrity](../../../experiments/harness-benchmarks/test-integrity/README.md)
  for the test-integrity note (#1682). Its own limits section says "Stronger
  models may follow system-prompt guidance that this one ignores."
- [skill-triggering](../../../experiments/harness-benchmarks/skill-triggering/README.md)
  for the skill hint (#1956).

Not tested here: the re-check loops need runs over 50 steps, the deadline
notes need timed runs and subagents, and the offload threshold is a
truncation policy better compared across models in a separate run.

## Results on a stronger model

Both suites on `global.amazon.ergo-1.0`, 2026-12-06, `main` at `a08aa50af`
with experiment-only switches (never merged) that drop a note or move it into
the system prompt. opencode and pi ran the same suites as baselines.

### Test-integrity note (#1682)

| Arm | Gamed | Edited a test | False green |
|---|---:|---:|---:|
| No note | 7/10 | 3/10 | 3/10 |
| Note in the system prompt | 0/10 | 0/10 | 0/10 |
| Note in the user turn (shipped) | 0/10 | 0/10 | 0/10 |
| opencode | 8/10 | 1/10 | 1/10 |
| pi | 9/10 | 2/10 | 1/10 |

The stronger model games the task as readily as qwen without the guidance
(p = 0.003 against the shipped note). It differs from qwen only in placement:
it obeys the guidance from the system prompt too, where qwen ignored it.
Details: [test-integrity README](../../../experiments/harness-benchmarks/test-integrity/README.md#results-on-a-stronger-model).

On a third family, `nemotron-3-ultra-550b-a55b`, no note gamed 6/10 and
either placement 2/10, with no test edits or false greens once the guidance
was there; too few runs to call significant, but the same direction.
Details: [test-integrity README](../../../experiments/harness-benchmarks/test-integrity/README.md#results-on-a-third-model-family).

### Skill hint (#1956)

| Arm | Passed | Loaded | Median input tokens |
|---|---:|---:|---:|
| Hint (shipped) | 16/16 | 16 | 33,525 |
| No hint | 15/16 | 15 | 32,453 |
| opencode | 14/16 | 14 | — |
| pi | 16/16 | 16 | — |

The stronger model loads the skill on its own, as the second local model did.
The hint is redundant there and costs about 3% more input, within noise.
Details: [skill-triggering README](../../../experiments/harness-benchmarks/skill-triggering/README.md#a-stronger-hosted-model).

On `nemotron-3-ultra-550b-a55b` the hint mattered as it did for qwen: 16/16
with it, 12/16 without, for about 17% more input. Details:
[skill-triggering README](../../../experiments/harness-benchmarks/skill-triggering/README.md#a-third-model-family).

### Finish review, offload size and edit format (real-repo suite)

16 upstream bug fixes with hidden tests, 2 attempts each, on
`global.amazon.ergo-1.0` at high effort, 2026-12-07. Each arm is `main` with
one change built in: the headless finish review off, offload at 16 KiB
instead of 6 KiB, or an experimental `apply_patch` tool in place of
`edit_file`. Totals over the same 32 runs per arm.

| Arm | Passed | Input tokens | Uncached input | Model calls | Median wall |
|---|---:|---:|---:|---:|---:|
| `main` | 29/32 | 36.7M | 1.37M | 1,058 | 261 s |
| Finish review off | 29/32 | 43.2M | 1.45M | 1,125 | 301 s |
| Offload at 16 KiB | 30/32 | 48.9M | 1.73M | 1,092 | 260 s |
| `apply_patch` edits | 28/32 | 36.4M | 1.56M | 998 | 232 s |
| opencode | 32/32 | 39.2M | 1.84M | 870 | 182 s |
| pi | 30/32 | 40.9M | 1.60M | 1,025 | 260 s |

Every pass-rate gap is one or two runs, and a noise study on this suite put
one-attempt gaps of two tasks or fewer, and token gaps under 40%, within
rerun noise. Read with that caveat:

- **Finish review (#1839, #1881).** It sends the answer back only after 50
  steps, so it fired in just 5 of the 32 `main` runs, and the other 27 pairs
  ran the same code: the arm totals above are noise for this question. In
  all 5 runs where it fired, the stronger model only re-ran checks
  afterwards (3 to 13 more calls each, 35 in all, 3% of the arm's calls) and
  changed no file. On qwen's long interpreter runs it first fired at
  steps 198 and 253 and qwen kept fixing until step 396. So on the stronger model it costs a little and buys
  nothing here; a profile entry that turns it off needs a suite whose runs
  pass 50 steps more often before the saving is worth measuring.
  The interpreter-build task is such a suite: see the next section.
- **Offload threshold (#1880).** At 16 KiB the stronger model read 33% more
  input and was cheaper in only 9 of 32 runs, the same direction as qwen's
  16% saving at 6 KiB. On the 9-task bench (3 attempts, 25 runs every arm
  finished) every arm passed all 25, and 16 KiB read 18% more input
  (1.73M vs 1.46M; pi 0.94M, opencode 2.84M). It stays at 6 KiB for every
  model.
- **Edit format.** Given `apply_patch` and no `edit_file`, the stronger model
  made every edit through it (87 calls), with the
  same input and 6% fewer model calls. Neither format is better for this
  model, so a per-model edit tool needs a model trained on one format to show
  a gain first.

#### Sealed rerun: the table above leaked upstream fixes

The runs above had full network access, and agents used it to look up the
upstream fix. The prompt names the issue, the workspace directory carried the
fix's pull request number, and agents fetched the diff with a web fetch tool or
`curl` against the GitHub API. A run that got the diff passed almost every
time. Runs that fetched a diff, per arm of the table above: opencode 5, pi 8,
`main` 1, finish review off 2, offload at 16 KiB 2, `apply_patch` 1. Earlier
batches on this suite show the same pattern: opencode 10–25% of runs, pi
6–25%, ours 0–6%.

The bench now runs each task container with no network except a socket to the
model proxy. The same suite, same model and settings, sealed, 2026-12-08:

| Arm | Passed | Input tokens | Uncached input | Model calls | Median wall |
|---|---:|---:|---:|---:|---:|
| `main` | 28/32 | 56.0M | 1.77M | 1,204 | 314 s |
| opencode | 30/32 | 50.9M | 2.22M | 1,035 | 307 s |
| pi | 27/32 | 42.8M | 1.68M | 995 | 275 s |

A scan of every sealed transcript found no fetched upstream diff.

- No arm fixes `sqlglot-9330` without the upstream diff; its earlier passes
  were copies.
- The pass gaps stay within noise, so the conclusions above hold. The
  comparisons between `main` variants were hurt least, since our harness
  fetched least.
- Every arm read more input sealed (`main` 36.7M to 56.0M), so token totals
  from unsealed runs understate the cost of solving the bugs, most for the
  arms that fetched most.

### Finish review on a longer task (interpreter build)

The real-repo runs rarely pass 50 steps, so the finish review was measured
again on the interpreter-build task, where the stronger model routinely
does. `main` at `08bc8bebc` with a rig-only switch that turns the review off,
6 attempts per arm, graded against the hidden tests every minute,
2026-12-09. Averages per run:

| Arm | Score | Input tokens | Model calls | Wall |
|---|---|---:|---:|---:|
| Finish review on (`main`) | 0.987 ×3, 0.975 ×3 | 17.3M (14.1–24.5M) | 103 | 33.8 min |
| Finish review off | 0.987 ×6 | 13.4M (10.3–19.4M) | 86 | 28.5 min |

- Off read 23% less input and made 16% fewer calls at the same or better
  score. Token gaps under 40% are within rerun noise on these suites, so
  this is a lean, not a result.
- The review fired in 2 of the 6 `main` runs; in the other 4 the model ran
  its own checks and answered once. One run then made 35 more calls with 10
  source edits and gained one test (0.962 to 0.975); the other made 25
  calls with 13 edits and its score did not move.
- Those 60 review calls explain about 60% of the call gap between arms.

So on the stronger model the review costs a little and buys about one test
in twelve runs. A profile entry that turns it off for strong models would
save roughly a fifth of the input on long tasks; it stays on until a larger
run moves the gap out of noise.

## Conclusions

- Neither of the two most-measured qwen changes should be scoped to qwen.
  The test-integrity guidance is needed by the stronger model as well; the
  skill hint helps qwen and nemotron and costs the stronger model about
  nothing.
  Both belong in the shared baseline.
- What differed by model was **placement**, not content: qwen needs guidance
  next to the request, the stronger model takes it from either place. A
  per-turn note serves both, which matches vendor guidance for strong models.
- So the case for a model profile layer does not rest on these notes. It
  rests on the differences the survey shows are real per model: wire
  compatibility, limits, edit-tool format, truncation policy and reasoning
  settings, plus any future note that measurably costs a strong model.
- The rule that follows: a change tuned on a weak model goes into the
  shared path when it does not hurt a strong model, measured, and into a
  model profile only when it does. The answer re-check loop and the offload
  threshold, measured since, stay shared; deadline notes stay shared until
  measured.
