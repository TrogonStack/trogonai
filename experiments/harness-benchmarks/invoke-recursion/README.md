# Invoke recursion

[ADR#0105](../../../docs/adr/0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md)
proposes that a code-mode program can call the model through `invoke` and keep
values for its Session, the idea in *Harness as a Language* (JAZ). Its
Decision 0 says nothing is built until a measurement shows it pays. This is
that measurement.

The prototype runs outside the shipped harness: `trial.py` drives the model
directly over Chat Completions, and programs run in `sandbox.js` (Node `vm`).
Nothing here is a shipped host function.

## Workload

`workload.py` generates a shipping logbook from a seed: one day per turn,
two to four crates a day, then one question. The context budget (`--budget`,
in estimated tokens) is small, so early days are summarized away long before
the question arrives. There are three kinds of question, each with one exact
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

Compaction is the same in both arms. Once the context passes the budget, the
oldest turns are replaced by a summary the model writes, keeping a tail of
about half the budget. The summary call counts toward the task's tokens.

## Run it

Check the plumbing first. A scripted model plays both arms the intended way,
and no provider is called:

```bash
python3 -m unittest test_trial
```

```bash
python3 trial.py --control --tasks 3 --output /tmp/invoke-control.jsonl
```

A live run needs an OpenAI-compatible HTTPS endpoint with tool calling. The
bearer token comes from `--key-file` or the `INVOKE_TRIAL_API_KEY` variable:

```bash
python3 trial.py --endpoint https://gateway.example/v1/chat/completions --model qwen3.6-35b-a3b \
  --key-file ~/.config/invoke-trial.key --tasks 6 --output /path/outside/the/repo/invoke.jsonl
```

```bash
python3 score.py /path/outside/the/repo/invoke.jsonl
```

`--days` (default 40), `--budget` (default 4000) and `--seed` (default 105)
shape the workload, and `--arms` runs one arm. The output file must not exist
yet. Each line is one run, with its answer, billed tokens (prompt and
completion, the agent's, its children's and compaction's), model calls,
compactions, scripts, invokes, delegations and refused calls.

At the defaults a task costs on the order of 150k tokens per arm, because
every one of the 40 turns sends a context near the budget.

## Reading the scorecard

`score.py` pairs the arms by task and prints one table per model, budget and
logbook length. The verdict applies ADR#0105's bar: the invoke arm's pass
rate is no lower than the baseline's, and it uses at least 30% fewer billed
tokens in total. When the provider returns no usage, tokens are estimated
from characters and the scorecard says so. An estimate does not settle the
bar.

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
  named in the ADR with its results.

## Results

None yet.
