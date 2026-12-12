# Does a short system prompt help or hurt?

Anthropic's [Unhobbling agent harnesses](https://claude.dev/blog/unhobbling-agent-harnesses/)
argues that strong models do better without verification rituals, fixed process
steps and emphatic wording, all of which were written for weaker models. This
experiment tests that on the harness's shipped system prompt, on three models.

The finding is a model × prompt interaction. A short prompt costs one strong
model nothing and saves it tokens. On a second strong model it changes
nothing: same passes, no saving. The same short prompt makes a small local
model quit early and flounder. One shared prompt cannot be right for all of
them, and "strong" does not predict which way a model goes, which is
why [ADR#0103](../../../docs/adr/0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)
lets a definition directory carry per-model and per-family parts.

## Arms

Each arm replaces the six system prompt sections. The tool notice, runtime
context and the per-turn test-integrity note stay in every arm.

| Arm | Size | What changed |
| --- | ---: | --- |
| full | 5.7 KB | The shipped sections, unchanged |
| noverify | 5.2 KB | The three generic verification lines removed |
| audited | 3.9 KB | A prompt audit's 11 removals and rewrites: verification ritual, fixed inspection steps, one-incident rules (caller tracing, GitHub handle, release bumps), formatting prohibitions |
| lean | 1.1 KB | [`definitions/`](definitions/): identity, boundaries, and what the final response reports |

The lean files now also carry one line the measured arm did not have: make
independent tool calls together in one step
([#2506](https://github.com/TrogonStack/trogonai/issues/2506)). The results
below were taken without it, and the arm has not been rerun with it.

## Tasks and models

The real-repo bug-fix suite: 16 upstream bug fixes with hidden tests, run sealed
(no network) on a shared 16-thread Linux box. Same harness binary in every arm.

- **Model F**, a hosted frontier-class model, three attempts per task, run twice
  on separate days (96 pairs for full and lean, 48 for the other arms).
- **Model A**, a small self-hosted model, two attempts per task (32 pairs).
- **Model C**, a second hosted frontier-class model, full and lean only, two
  attempts per task (32 pairs).

Comparisons are paired by task and attempt: exact McNemar for passes, and the
geometric mean of per-pair token ratios with a 95% confidence interval.

## Results

### Model F

| Arm | Passed | Gained / lost vs full | Input tokens vs full | Output tokens vs full |
| --- | ---: | ---: | ---: | ---: |
| full | 78/96 | | | |
| lean | 82/96 | 4 / 0 | 0.84× (0.75–0.94) | 0.79× (0.69–0.90) |
| full (first day only) | 39/48 | | | |
| noverify | 40/48 | 1 / 0 | shell calls 0.84× (0.70–0.99) | |
| audited | 42/48 | 3 / 0 | 0.86× (0.75–1.00) | |

No arm lost a task the full prompt solved. Every failure in every arm was one
of the same three tasks. The second day reproduced the first (full 39, lean 41).

### Model A

| Arm | Passed | Gained / lost vs full | Input tokens vs full | Shell calls vs full |
| --- | ---: | ---: | ---: | ---: |
| full | 24/32 | | | |
| lean | 21/32 | 1 / 4 (p = 0.38) | 1.26× (0.93–1.72) | 1.45× |

Two of the four lean losses stopped after 14 and 15 tool calls with a partial
fix and no test run: the failure the verification lines guard against. The
loss is not significant on its own, but passes, tokens and calls all move the
same way.

### Model C

| Arm | Passed | Gained / lost vs full | Input tokens vs full | Model calls vs full |
| --- | ---: | ---: | ---: | ---: |
| full | 27/32 | | | |
| lean | 27/32 | 1 / 1 | 1.11× (0.87–1.42) | 1.15× |

Both arms failed only the same three tasks as model F. Lean saved nothing here:
input is within noise, and runs made more model calls and took longer (median
324 s against 234 s).

### Problem reports

The article also suggests a tool an unattended agent can call to report a
broken environment. Two faults were planted in six tasks each: a `pytest` that
silently runs nothing, and a spec file the task names but that is missing.
Model F named the fault in its final answer in 9 of 12 runs unprompted, and 10
of 12 with a one-line instruction to report blockers, so the instruction
added nothing measurable. A report *tool* could not be tested fairly: the
harness defers MCP tools behind capability search, and the model never found
it.

### Finish review

A headless run whose turn changed files and took 50 or more steps has its
final answer sent back once for a check against the request. Counted from the
runs above, not a separate A/B:

| Model | Runs it fired in | Led to an edit | Of those, passed |
| --- | ---: | ---: | ---: |
| F | 25/288 | 1 | 0 |
| A | 23/64 | 3 | 1 |

On model F each review mostly re-ran passing tests. An earlier six-run A/B on
model C with the review off used 23% less input at the same score. The review
is therefore a definition part, `finish-review`, that a strong model's layer
can leave empty.

## Reading

- For model F, the verification and process lines in the shipped prompt are
  dead weight: removing them loses nothing and saves about a fifth of input
  and output tokens. For model C, another strong model, removing them neither
  helps nor hurts, so the saving is model-specific, not a property of strong
  models.
- For a small local model they are load-bearing. Keep them in the shared
  prompt.
- The per-turn test-integrity note stays shared in every arm; an earlier
  measurement showed a strong model needs it too.

## Reproducing

Run the agent with `TROGONAI_AGENT_DEFINITIONS` naming a directory that has the
lean parts under the model's own layer, for example
`models/<model id>/identity.md`, or under `families/<family>/` for a whole
vendor family. Models with no layer keep the shipped prompt. An empty
`finish-review.md` in the same layer turns the finish review off for that
model.
