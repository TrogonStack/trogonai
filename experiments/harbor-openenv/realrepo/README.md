# Real-repo bug-fix tasks

Fifteen Harbor tasks built from bug fixes merged upstream between August and
December 2026 in sqlglot, networkx, tomlkit, more-itertools and click. The
agent gets the issue text and the tree from just before the fix. A task
passes only when the tests from the fix's PR pass, graded SWE-bench style.

The suite comes from an earlier benchmark rig that compared the native agent
with pi and opencode on the same tasks. This directory carries those tasks
over unchanged, so Harbor runs score the same work.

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

Three of the original eighteen are left out because their hidden test checks
a detail the issue never states, and every agent failed them:

- `more-itertools-1383`: the test expects a `deque` back.
- `networkx-8936`: the test matches an exact error message.
- `sqlglot-9330`: the fix also parenthesizes a comparison chained on the left
  (`(x = 1) = TRUE`), which the issue never mentions. Across three agents and
  three attempts with no network, 8 of 9 fixes did what the issue asked and
  failed only that check. Earlier passes came from runs that could fetch the
  upstream fix.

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
`--out` skips finished trials. See its docstring for the flags.

When comparing agents, one attempt per task cannot separate gaps of two
tasks or fewer: `click-3769` and `tomlkit-677` each passed about half the
time for the same agent. Token use between identical runs varied by up to
35%.

## Regenerating

`generate.py` rewrites `tasks/` from the original rig's task directories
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
