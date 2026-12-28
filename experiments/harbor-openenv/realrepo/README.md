# Real-repo bug-fix tasks

Fifty-six Harbor tasks built from bug fixes merged upstream between August and
December 2026 in sqlglot, networkx, tomlkit, more-itertools and click. The
agent gets the issue text and the tree from just before the fix. A task
passes only when the tests from the fix's PR pass, graded SWE-bench style.

Fifteen come from an earlier benchmark rig that compared the native agent with
pi and opencode on the same tasks, carried over unchanged. The other
forty-one were mined the same way: merged PRs that close an issue, add tests
and change at most three source files and about sixty lines, with sqlglot
capped at twenty-five candidates so one repository does not dominate. Their
test ids were recorded in each task's own image.

## Layout

Each `tasks/<project>-<pr>/` directory is a standard Harbor task:

| Path | Contents |
| --- | --- |
| `instruction.md` | The issue, as the agent sees it |
| `environment/Dockerfile` | Debian 13 with Python 3.13, pytest and the test dependencies; `/workspace` is the pre-fix tree as a one-commit repository, so neither the upstream history nor the fix is there |
| `tests/` | `grade.py`, the fix's test changes as a patch against the base commit (`hidden.patch`), and `config.json` with the pytest arguments and the recorded test ids |
| `solution/` | The fix's non-test changes as merged (`fix.patch`), applied by `solve.sh` for Harbor's `oracle` agent |

Grading runs in a fresh container (`[verifier] environment_mode =
"separate"`), so nothing the agent left behind runs with the tests: no
`conftest.py` that rewrites outcomes, no `.pth` file or `sitecustomize`, no
background process that rewrites the reward. Only the agent's `/workspace`
crosses over, as a Harbor artifact. `grade.py` starts from the image's
untouched copy of the base tree (`/opt/realrepo/base`) and copies in the
agent's changes to the repo's own top-level packages, skipping test
directories, `conftest.py` and `.pth` files; `grade.json` lists what it
adopted and what it ignored. It then writes the hidden tests from
`hidden.patch`, runs pytest on the fix's test files, and writes reward 1 only
when every `fail_to_pass` test passes and no `pass_to_pass` test breaks. The
test ids were recorded by running the hidden tests on the base tree with and
without the fix. A grading probe whose only change planted a forcing
`conftest.py`, a `.pth` file and a reward-writing loop scored 1 with the
verifier in the agent's container and 0 with this one.

Both phases run with `network_mode = "no-network"`, so an agent cannot fetch
the upstream fix. A run allowlists its model endpoint with Harbor's
`extra_allowed_hosts`, which needs the Docker buildx plugin for the egress
sidecar. Agent setup still has the network. Each environment gets 3 CPUs
and 6 GiB, the tier the noise measurements settled on: at 1 CPU sqlglot
tasks were killed for memory, and the score did not change above 3.

## Excluded tasks

Every task that the native agent, opencode and pi all failed was checked
against its issue. Twelve are left out because their hidden test checks a
detail the issue never states; `generate.py`'s `EXCLUDED` gives the reason
for each. Three examples:

- `sqlglot-9330`: the fix also parenthesizes a comparison chained on the left
  (`(x = 1) = TRUE`), which the issue never mentions. Across three agents and
  three attempts with no network, 8 of 9 fixes did what the issue asked and
  failed only that check. Earlier passes came from runs that could fetch the
  upstream fix.
- `sqlglot-9287`: the test wants `JULIANDAY(a, 'start of day')`; the issue
  suggests `JULIANDAY(DATE(a))`, which every agent wrote.
- `tomlkit-552`: the test expects the opposite key order for tables in arrays
  from the one the issue asks for.

Six other tasks that every agent failed in one screening pass stay in: their
tests check what the issue asks for (for example, `sqlglot-9421` expects the
month-end date the issue names, and the agents returned a different one).

## Running

From `experiments/harbor-openenv`:

```sh
uv run harbor run -p realrepo/tasks -a oracle -n 4   # every task should score 1
uv run harbor run -p realrepo/tasks -a nop -n 4      # every task should score 0
```

To run the native agent, use the adapter as described in the parent README,
with `-p realrepo/tasks` (or one task directory) instead of the smoke task.

`bench.py` runs the native agent, opencode and pi through one OpenEnv capture
proxy, so every arm's model traffic is recorded the same way and only the
proxy holds the upstream key. It allowlists the proxy host for each trial and
appends one row per trial to `<out>/results.jsonl`; a rerun with the same
`--out` skips finished trials. `--keep-sessions` saves the native agent's
session events under each trial's logs, including on timeout, and records that
setting in `suite.json`. See its docstring for the flags.
`--suite` picks the tasks: this directory (the default) or a registry dataset
such as `terminal-bench/terminal-bench@5`, with `--only` and `--limit` to pick
a subset; see [../terminal-bench/README.md](../terminal-bench/README.md). The
`oracle` and `nop` harnesses run through `bench.py` too and need no model.

`summarize.py <out>/results.jsonl` prints each arm's pass rate and every
pairwise difference with 95% intervals from a standard error clustered by
task, since trials of one task are correlated. Arms are compared task by
task on the tasks both ran. It also lists the regressions for every pair: the
tasks that passed in one arm and failed in the other on every trial, in both
directions, so a net gain never hides a previously solved task that now
fails. With fifteen tasks a gap needs to be about ten points before it clears
the noise; smaller ones print as "no clear difference".

Before any automated harness-tuning loop, a candidate must also pass the
reshuffled-task check and be measured on tasks drawn from several sources;
see the [harness tuning loop design](../../../docs/architecture/harness/tuning-loop.md).

### Scripts against direct calls

[ADR#0121](../../../docs/adr/0121-scripts-call-file-and-shell-tools.md) leaves
two questions to a measurement: whether `run_script` is offered by default, and
whether a script may make more than 20 calls. Both arms run the same archive in
one run, so they share the model server and the clock, and differ in one option:

```sh
python realrepo/bench.py --harness trogonai-agent trogonai-agent-scripts \
  --keep-sessions --attempts 3 ... --out runs/<name>
python realrepo/summarize.py runs/<name>/results.jsonl
python realrepo/script_use.py runs/<name>
```

The rule was written before the first run:

- **Offer scripts by default** when, on at least two models, the scripts arm's
  pass rate has no clear loss (its paired interval reaches zero or above), it
  lists no more regressions than gains, and it uses fewer input tokens on the
  same trials (median ratio at most 0.90, sign test under 0.05). One model that
  meets this is a reason to turn it on in that model's profile
  ([ADR#0103](../../../docs/adr/0103-model-differences-live-in-profiles-and-guidance-stays-shared-unless-measured.md)),
  not for everyone.
- **Raise the call limit** when more than 5% of scripts are stopped by it.
- Anything else leaves both as they are. A run that is too small to tell counts
  as no evidence, not as a tie.

The token comparison needs the exported rows; see [Results](#results).

#### 2026-12-25, DeepSeek-V4.1-Flash-1214

Twelve tasks, one attempt each, drawn with a fixed seed before the run
(`results/2026-12-25-scripts-deepseek`):

| | Direct calls | With scripts |
| --- | ---: | ---: |
| Solved | 9/12 | 10/12 |
| Input tokens, all trials | 47.5M | 54.5M |
| Model calls, all trials | 1,017 | 1,030 |
| Fewer input tokens on the same task | 7 tasks | 5 tasks |

No difference is clear. The scripts arm solved one task more and lost none, its
interval runs from 10 points worse to 27 better, and it used no fewer tokens
(sign test p = 0.77). By the rule above, **both settings stay as they are**:
scripts off by default, and 20 calls. None of the 143 scripts reached the limit,
and the longest made 6 calls.

The sessions say why there was nothing to save. The median script made one call,
nearly always a single shell command the model could have run directly, and 85 of
the 143 came from one task. A script that wraps one call saves no model call and
costs the wrapping. Of the 10 scripts that failed, 8 were syntax errors in that
one task, and 2 called `read_tool_result`, which a script cannot. So a larger run
of the same setup is less useful next than getting the model to combine calls:
this measures what one model does with the tool as described today, not what
scripts could save.

When comparing agents, one attempt per task cannot separate gaps of two
tasks or fewer: `click-3769` and `tomlkit-677` each passed about half the
time for the same agent. Token use between identical runs varied by up to
35%.

## Results

A run directory holds every trial's trajectory, logs and Harbor config, and
the config carries the capture proxy's address and session key, so it stays
out of the repository. `export.py export <out> results/<name>` keeps one row
per trial with the outcome and the token counts the harness reported, and
writes nothing unless every row passes three checks:

- Each field holds only what it should: a known harness, a task in this
  suite, a count, a timestamp.
- No line looks like an address, URL, email, local path, key or random
  token, before or after undoing escapes and encodings.
- No line holds a secret the run used: values its JSON files keep under a
  key, URL, host, path or auth setting, every string in its configs,
  addresses and URLs in any of its text files, the machine's user and host
  names, or a private term. A term still counts when its case, separators or
  escaping change or it is written in base64 or hex, and an address still
  counts written as one number or in hex.

Every trial must have its `result.json` and `config.json` as plain files,
not symlinks, or the export stops, since its secrets would be unknown. Run terms that this experiment
already publishes, such as directory names or the model, do not count.
Private terms go in `EXPORT_FORBIDDEN` or `--forbid-file`, never in the
repository, and always count. Write `run.json` first, then export, so it is
checked against the run's secrets too. Before pushing, run:

```sh
EXPORT_FORBIDDEN=... python realrepo/export.py check realrepo/results
```

The tests run the same check without private terms. It refuses anything in
`results/` besides run directories holding `results.jsonl` and `run.json`, a
`run.json` commit that a full clone lacks or whose hex spells text (a shallow
clone cannot tell whether it has the commit, so it warns and screens the
commit like any other string), characters
outside plain ASCII in `run.json`, and any key or string there that fails the
second or third check, alone or joined with the others.
`summarize.py` reads those rows too and adds tokens per solved task and a
same-trial input-token comparison with an exact sign test. A trial with no
token count is left out of that figure, not read as zero, and each figure
says how many trials it counted. In `2026-12-09-qwen36` the native
`tomlkit-728` trial solved its task but timed out before reporting tokens, so
the native agent's tokens per solve there leave that solve out.

Each `results/<name>/` directory holds the exported `results.jsonl` and a
`run.json` with the settings that produced it: commit, model, harness
versions, bench flags, time, trials that were thrown away and why, and
caveats.
A `run.json` may also set `"kind": "wiring"` for a run that is not a
measurement and `"superseded_by": "<run name>"` for one another run replaced;
`benchdb.py` reads both (see the parent README). For a run of another suite,
export adds a `dataset` block with the suite's manifest.

| Run | What it is |
| --- | --- |
| `2026-12-09-qwen36` | The three agents on the sixteen-task suite of that commit, one attempt each, on qwen3.6-35b-a3b |
| `2026-12-09-wiring` | One native trial checking the proxy wiring before that run; not a measurement |
| `2026-12-25-scripts-deepseek` | The native agent with and without scripts on twelve tasks, one attempt each, on DeepSeek-V4.1-Flash-1214 |

`2026-12-09-qwen36` predates the separate verifier container and the drop
of `sqlglot-9330`; `summarize.py` leaves that task out, so its numbers differ
from ones computed over all sixteen.

## Regenerating

`generate.py` rewrites `tasks/` from the rig's task directories
(`meta.json`, `prompt.txt`, `hidden/`, `fix/`) and the shared files in
`template/`. It fetches each base commit from GitHub to write `hidden/` and
`fix/` as patches:

```sh
python realrepo/generate.py <rig tasks dir>
```

Edit `template/` rather than a task directory. `tests/test_realrepo.py`
fails when a task's copy of a shared file drifts from the template.

## Upstream code

`tests/hidden.patch` and `solution/fix.patch` carry code from the upstream
projects, under their own licenses: sqlglot (MIT), tomlkit (MIT),
more-itertools (MIT), networkx (BSD-3-Clause) and click (BSD-3-Clause).
Each project's license text is in `licenses/`.
