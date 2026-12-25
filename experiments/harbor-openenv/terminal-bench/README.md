# Terminal-Bench as a suite

`bench.py` can run the same agents on a Harbor registry dataset instead of the
local real-repo tasks. The first one wired is `terminal-bench/terminal-bench@5`
(66 tasks). Nothing from it is committed. Only run results will live here, in
`terminal-bench/results/<name>/`, and none exist yet.

## Get the tasks

The reference must pin a revision number or a sha256 digest, so the tasks
cannot change behind the name. The first use downloads them into
`.cache/suites/`, which git ignores:

```sh
uv run python realrepo/suites.py fetch terminal-bench/terminal-bench@5
uv run python realrepo/suites.py manifest terminal-bench/terminal-bench@5
```

The manifest lists each task's name, version and digest, and the registry's
hash for the whole dataset. Task files are third-party content. Do not commit
them or add anything to this directory on their behalf.

## Run it

Check the wiring first. `oracle` runs the task's reference solution and `nop`
does nothing, so neither needs a model, key or artifact. Expect `oracle` to
score 1 and `nop` to score 0:

```sh
uv run python realrepo/bench.py --suite terminal-bench/terminal-bench@5 \
  --harness oracle nop --limit 3 --out runs/tb-wiring
```

The native agent needs what it needs on the real-repo suite. You supply the
address the sandbox reaches the capture proxy on, an OpenAI-compatible base
URL and model, the upstream key in `OPENENV_LLM_API_KEY`, and the release
archive:

```sh
OPENENV_LLM_API_KEY=... uv run python realrepo/bench.py \
  --suite terminal-bench/terminal-bench@5 \
  --host-ip <address the sandbox reaches> \
  --llm-url <OpenAI-compatible base URL> --model <model> \
  --artifact <trogonai-linux-*.tar.gz> \
  --harness trogonai-agent pi opencode --attempts 3 --out runs/tb-<name>
```

`--only task-a task-b` picks tasks by name. `--limit N` keeps the first N in
name order after that. A name the suite lacks is an error.

## Settings that differ from the real-repo suite

- Network: the capture proxy host is still the only host `bench.py`
  allowlists. Terminal-Bench tasks leave the network mode unset, so the
  network is open and Harbor ignores the allowlist with a notice. The real-repo
  tasks give the agent no network. Each task keeps its own setting.
- Resources: the tasks keep their own limits, at least 2 CPUs and 4 GiB of
  memory. `bench.py` does not apply the 3 CPU and 6 GiB tier. Harbor's CPU
  limit is enforced for this suite; `--ignore-cpu-limit` turns that off.
- Agent timeout: 2400 seconds on every suite, as on the real-repo tasks, set
  with `--agent-timeout`. The task files allow 28800 seconds, so this caps
  them. Change it only on purpose, and say so in `run.json`.
- Verifier: Terminal-Bench grades in a separate container, as the current
  real-repo tasks do.
- Images: the tasks use prebuilt images pinned by digest. The first run pulls
  them.

Each run writes `<out>/suite.json` with the manifest and the flags that shaped
it. A rerun of the same `--out` must use the same suite and settings, such as
`--agent-timeout`, or it stops; start a new `--out` to change them.

## Export

```sh
uv run python realrepo/export.py export runs/tb-<name> \
  terminal-bench/results/<name> --suite terminal-bench/terminal-bench@5
EXPORT_FORBIDDEN=... uv run python realrepo/export.py check \
  realrepo/results terminal-bench/results
```

Write `run.json` first, in the real-repo format. Export checks that the run
used the suite `--suite` names, from `<out>/suite.json`, and adds the suite's
manifest to `run.json` as a `dataset` block:

```json
"dataset": {
  "ref": "terminal-bench/terminal-bench@5",
  "content_hash": "sha256:...",
  "tasks": [{"name": "...", "version": "...", "digest": "sha256:..."}]
}
```

A `run.json` that already has a `dataset` block keeps it, and that block must
equal the manifest. If the checks refuse `run.json`, export leaves it as it
was.

Export checks every row's task against that suite and applies the same three
checks as for the real-repo suite. The digests in `dataset` are the only hash
strings `run.json` may hold, and only when they match the manifest. `check`
reads the suite from each `run.json` and downloads it if the cache lacks it.
The trial name keeps the task name cut to 28 characters, as OpenEnv writes it.

`summarize.py results/<name>` works on these rows as it does on the real-repo
ones, including the old-pass/new-fail regression list for every arm pair. The
real-repo exclusion list does not apply to Terminal-Bench tasks.

## Compare runs

See [Benchmark database](../README.md#benchmark-database). A number from this
suite compares with another only when the task versions, agent timeout,
resource limits, network, attempts and capture level match.
