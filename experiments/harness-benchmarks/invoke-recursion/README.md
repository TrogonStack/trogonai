# Invoke recursion

[ADR#0105](../../../docs/adr/0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md)
proposes that a code-mode program can call the model through `invoke` and keep
values for its Session, the idea in *Harness as a Language* (JAZ). Its
Decision 0 says nothing is built until a measurement shows it pays. This is
that measurement.

The prototype runs outside the shipped harness: `trial.py` drives the model
directly over Chat Completions, and programs run in `sandbox.mjs` (Node `vm`).
Nothing here is a shipped host function.

## Workload

`workload.py` generates a shipping logbook from a seed: one day per turn,
two to four crates a day, then one question. The context budget (`--budget`,
in estimated tokens) is small, so early days are summarized away long before
the question arrives. At the defaults (60 days, a budget of 2000) that holds
even for a model that replies "noted" and uses no tool: the logbook alone is
larger than the budget. There are three kinds of question, each with one exact
answer:

| Kind | Question |
| --- | --- |
| `total_to` | Total weight shipped to a city across the whole logbook. |
| `crate_on` | Which crate went to a city on a day from the first quarter. |
| `heaviest` | Which city received the greatest total weight. |

## Arms

Both arms run the same tasks, with the same prompt, compaction, limits and
tools: `run_script`, `read_file`, `append_file`, `delegate` and `answer`. They
differ only in what a `run_script` program can do.

| | baseline | invoke |
| --- | --- | --- |
| A program keeps values between runs | No | `store`, a JSON object kept for the Session, capped at 256 KiB |
| A program reads the conversation | No | `history`, read-only, including turns compaction removed |
| A program calls the model | No | `invoke(prompt, inputs)`, which runs a child agent |

The baseline is today's setup: `mcp_run_script` beside the subagent tool,
with workspace files. The invoke arm follows the ADR. A child starts with an
empty store and only its own history (the ADR leaves this open). Children can
invoke one level deeper, to depth 2, and a program can invoke at most 16
times. `delegate` children cannot delegate.

A program's synchronous code is cut off after 2 s by `vm`, and so is turning
its result or the store into JSON. Code that resumes after an `await` is out
of `vm`'s reach, so the driver stops a program that keeps running for 30 s
without handing control back, that is, without its code stopping to wait on an
answer. Time spent waiting on a child is not counted; a program that keeps
running while its child works is still timed. A store that cannot be serialized, or is over the cap, is refused and
the previous store kept; the program's result still comes back.

Compaction is the same in both arms. Once the context passes the budget, the
oldest turns are replaced by a summary the model writes, keeping a tail of
about half the budget. The summary call counts toward the task's tokens.

## Run it

Check the plumbing first. A scripted model plays both arms the intended way,
keeping its reads small however long the logbook is (the baseline writes a
file per city and day and a running-totals file per day; the invoke arm keeps
rows in the store and returns only what the answer needs), and no provider is
called:

```bash
python3 -m unittest test_trial
```

```bash
python3 trial.py --control --tasks 3 --output /tmp/invoke-control.jsonl
```

A live run needs an OpenAI-compatible HTTPS endpoint with tool calling. The
bearer token comes from `--key-file` or the `INVOKE_TRIAL_API_KEY` variable:

```bash
python3 trial.py --endpoint https://gateway.example/v1/chat/completions --model <model> \
  --key-file ~/.config/invoke-trial.key --tasks 6 --output /path/outside/the/repo/invoke.jsonl
```

```bash
python3 score.py /path/outside/the/repo/invoke.jsonl
```

`--days` (default 60), `--budget` (default 2000) and `--seed` (default 105)
shape the workload, and `--arms` runs one arm. `--temperature` (default 0) sets
sampling; `--temperature none` leaves it out, for reasoning models that accept
only their own default. A model call that times out, is rate limited (429) or gets a
5xx is retried three times with backoff; any other 4xx stops the run and records the provider's reason.
The output file must not exist yet. Each line is one run, with its answer, billed tokens (prompt and
completion, the agent's, its children's and compaction's), model calls,
compactions, scripts, invokes, delegations, refused calls, and
`beyond_window`: whether any day the question depends on had left the
context when the question arrived.

At the defaults a task costs at least 120k tokens per arm, because every one
of the 60 turns sends a context near the budget, and each tool call adds a
model call. The scripted control model uses about 190k (invoke) and 555k
(baseline); those numbers come from a script and say nothing about the bar.

## Reading the scorecard

`score.py` pairs the arms by task and prints one table per model, budget and
logbook length. The verdict applies [ADR#0105](../../../docs/adr/0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md)'s bar to the pairs where both
questions were `beyond_window`: the invoke arm's pass rate is no lower than
the baseline's, and it uses at least 30% fewer billed tokens in total. Pairs
whose source days were still in context test nothing about recall; they are
left out, and the scorecard says how many. A run that failed stays in as a
failure, with its tokens. When the provider returns no
usage, tokens are estimated from characters, and the verdict is
inconclusive: an estimate does not settle the bar.

A task ran twice in one arm is an error, not a silent overwrite. Run repeats
with another `--seed`, which gives them their own task ids.

## Limits

- The baseline can also keep notes, in workspace files, as a real
  trogonai-agent session can. The experiment measures whether the invoke arm
  is cheaper or better than what the model does with files, not whether it
  beats an agent with no memory at all.
- A program's `invoke` calls run one after another, even under `Promise.all`.
  Wall time favors the baseline here; tokens are unaffected.
- Compaction here is a stand-in for trogonai's, not the same code.
- Programs run in Node `vm`, which is not a security boundary. Only run it on
  this synthetic workload.
- One workload is not the "named workload" Decision 0 asks for until it is
  named in the ADR with its results. The logbook workload is now named there,
  and does not meet the bar.

## Results

### 2026-12-09: logbook workload, one hosted reasoning model

Three seeds (105, 205, 305) × 6 tasks × both arms, `--days 60 --budget 2000`,
`--temperature none` (the provider accepts only its default). Every one of the
18 pairs was `beyond_window`. Four runs were lost to the provider (rate limits
and stalled reads) before the driver retried those; each was run again with
the same task id and that run replaced the lost row. No row in the final set
has an error.

| Arm | Correct | Median tokens | Total tokens | Median model calls | Scripts | Invokes | Delegates |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| baseline | 15/18 | 369,597 | 6,728,866 | 141 | 71 | 0 | 6 |
| invoke | 17/18 | 395,782 | 7,096,412 | 146 | 646 | 0 | 4 |

The invoke arm used 5% more tokens, not 30% fewer, so this workload does not
meet the [ADR#0105](../../../docs/adr/0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md) bar. By question kind:

| Kind | Baseline | Invoke |
| --- | ---: | ---: |
| `crate_on` | 6/6 | 6/6 |
| `total_to` | 6/6 | 6/6 |
| `heaviest` | 3/6 | 5/6 |

What the runs show:

- The model never called `invoke`, in any run. The whole difference between
  the arms is `store`: in 10 of 18 invoke runs the model ran a program on
  almost every day to file its rows there, and the `heaviest` questions are
  where that paid off.
- Tokens are set by the turns, not by the question. About 90% of the tokens
  are prompt tokens, each model call costs about 2.6k in both arms, and both
  arms make about 140 calls for 60 days. Filing rows with a program costs a
  call per day, as appending to a file does, so the store cannot be much
  cheaper here, and an `invoke` the model does not make saves nothing.
- A workload that could meet the bar needs question-time work that is large
  next to the per-turn cost, and some reason for the model to hand work to a
  child, such as an answer that needs many reads.
