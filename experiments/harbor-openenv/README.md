# trogonai-agent on Harbor/OpenEnv

This experiment wires the native `trogonai-agent` into Harbor as an installed
agent and into OpenEnv's capture proxy. The agent stays the native CLI. The
adapter only installs it, writes an isolated profile, forwards the capture
session credential, and records the agent's own outcome.

It is a local integration, not a training result. The smoke uses a scripted
upstream at OpenEnv's `text` capture level, so it proves the agent/tool loop
and verifier path without claiming engine token ids, logprobs, loss masks, or
training.

## Pins

| Piece | Pin |
| --- | --- |
| Python | 3.12 |
| OpenEnv | `openenv[harbor]==0.15.0` |
| Harbor | `harbor==0.25.0` |
| TRL recipe | `examples/async_grpo_harbor` on `main`, read 2026-12-04 |
| Native agent | this checkout, crate version `0.0.1` |

OpenEnv 0.15.0 is the release named by the TRL recipe. Harbor 0.25.0 is the
version OpenEnv's validation profile pins. The two are mutually compatible.

## What is wired

- `trogonai_harbor.agent.TrogonAIAgent` is a Harbor `BaseInstalledAgent`.
  It consumes a release archive, verifies its checksum when one is supplied,
  and runs the embedded-tool binary from that archive.
- `trogonai_harbor.seam` registers a `trogonai-agent` entry in
  `openenv.harbor.seams.SEAMS` in-process. OpenEnv's `custom(import_path)`
  refuses an arbitrary installed agent without such an entry.
- The capture URL goes into the profile's `openai-chat-completions` provider.
  The bearer credential is the capture session id, passed through
  `Seam.agent_env`, which Harbor scopes to the agent phase. It is not in
  `Seam.env`, so it cannot reach the verifier.
- `TROGONAI_AGENT_HOME` is a per-rollout directory whose name is generated
  independently of the capture session id. The profile uses `--provider`,
  `--model`, `TROGONAI_AGENT_MAX_AGENT_STEPS`, and `--max-duration`; the
  outcome records the model alias and both limits without recording the
  bearer credential. The profile directory is mode `0700` and its files are
  `0600`, because the native profile store ignores a group- or
  world-writable settings file.
- The agent runs with the task workdir as its working directory. Its
  `ask --json` output, exit code, and outcome are written under the agent log
  directory as `trogonai-ask.jsonl`, `trogonai-exit-code`, and
  `trogonai-outcome.json`. `AgentContext.metadata["trogonai_agent"]` carries
  the same outcome. Harbor grades the workspace after a normal exit or a
  step or time budget stop. Provider and other execution failures abort the
  trial with the native outcome still available for diagnosis.
- Session collection is opt-in: pass `keep_sessions: true` as an agent option,
  set `TROGONAI_AGENT_KEEP_SESSIONS=1`, or use `bench.py --keep-sessions`.
  Only then does the adapter omit `--no-save`.
  It snapshots `<profile>/sessions` into `<logs>/sessions` every 20 seconds
  and once at exit or timeout, so a killed trial keeps its tool calls and
  refusals. Only the sessions directory is copied, never the profile's
  settings or credentials, and the capture credential is redacted from copied
  text files. Without the option the adapter passes `--no-save` and keeps
  today's logs only.

## Setup

From the repository root:

```sh
cd experiments/harbor-openenv
uv sync --frozen
```

Build a Linux release archive from this checkout. The archive carries the
embedded tool components, so nothing else has to be installed beside the
binary. Choose the target for the Docker host:

```sh
# Apple Silicon Docker host
TARGET=aarch64-unknown-linux-gnu mise run harness:release
VERSION=0.0.1 TARGET=aarch64-unknown-linux-gnu \
  mise run github:workflows:release-artifacts:package-agent-archive

# x86_64 Linux Docker host
TARGET=x86_64-unknown-linux-gnu mise run harness:release
VERSION=0.0.1 TARGET=x86_64-unknown-linux-gnu \
  mise run github:workflows:release-artifacts:package-agent-archive
```

The archive is `dist/trogonai-linux-<arch>.tar.gz` at the repository root.
No published GitHub release exists for this checkout yet, so the smoke uses
the locally built archive. The adapter also accepts `artifact_url` and
`artifact_sha256` for a published release once one exists.

## Fixture checks

The focused repository check runs the tests, Ruff lint, and formatting:

```sh
mise run check:harbor-openenv
```

To include the native round trip, point it at a built CLI:

```sh
TROGONAI_AGENT_BINARY=/path/to/trogonai-agent mise run check:harbor-openenv
```

The same checks can run directly:

```sh
uv run pytest
```

The seam, profile, and outcome checks need no binary. The native round-trip
check needs a built CLI with its embedded tool components:

```sh
TROGONAI_AGENT_BINARY=/path/to/trogonai-agent uv run pytest tests/test_entrypoint.py
```

It runs the real CLI against a scripted OpenAI-compatible server. The first
model request receives a `write_file` tool call, the agent executes it, and the
second request is asserted to carry the tool result. The test also checks the
bearer credential, profile URL, model alias, step/time limits, exit code, and
the file the verifier would grade.

## Smoke

The smoke needs Docker, `openssl`, and the Linux archive built above:

```sh
uv run python -m trogonai_harbor.smoke \
  --artifact ../../dist/trogonai-linux-aarch64.tar.gz
```

The smoke calls OpenEnv's `run_rollout` against a scripted upstream behind
`CaptureServer`. A local HTTPS forwarder with a per-run CA connects the
Docker sandbox to the proxy. Harbor runs `trogonai-agent ask --json` and
grades the task in `smoke/task`. The result is written to
`smoke-output/smoke-result.json`, with Harbor trial artifacts under
`smoke-output/trials/`.

The smoke asserts:

- the verifier reward is `1.0`;
- the agent exited `0` and the trial recorded no exception;
- exactly two agent model requests reached the scripted upstream;
- the second request carried the `write_file` tool result;
- the outcome records the model alias, step cap, time cap, and credential
  environment variable name, but not the credential value;
- the full capture session ID is absent from the outcome and Harbor's saved
  configuration and result.

## Real-repo bug-fix tasks

`realrepo/tasks` holds fifty-six Harbor tasks built from upstream bug fixes in
sqlglot, networkx, tomlkit, more-itertools and click, each graded by the fix's
hidden tests. See [realrepo/README.md](realrepo/README.md).

## Terminal-Bench

`bench.py --suite terminal-bench/terminal-bench@5` runs the same agents on a
pinned Harbor registry dataset, downloaded into a git-ignored cache. See
[terminal-bench/README.md](terminal-bench/README.md).

## Benchmark database

`realrepo/benchdb.py` builds a SQLite file from every committed
`results/<name>/` directory (`run.json` and `results.jsonl`) and reads it back.
It uses only the standard library and starts no server. The file is
`.cache/benchmarks.sqlite`, which git ignores; the committed results stay the
source of truth, and `build` makes the same file from them every time.

```sh
uv run python realrepo/benchdb.py build
uv run python realrepo/benchdb.py leaderboard
uv run python realrepo/benchdb.py tasks --suite terminal-bench/terminal-bench@5
uv run python realrepo/benchdb.py runs --format md
uv run python realrepo/benchdb.py report --out report.html
```

- `leaderboard`: one row per suite, model and harness with tasks run,
  attempts, pass rate with a 95% interval clustered by task, and tokens per
  solved task with the number of trials behind it.
- `tasks`: passes over attempts for each task, for one suite.
- `runs`: every run with its settings.
- `--format table` (default), `md` or `json`. `report` writes one static HTML
  page.
- A run is a wiring check when its `run.json` has `"kind": "wiring"` or its
  status says it is not a measurement. A run another run replaced has
  `"superseded_by": "<run name>"`. Both stay in the database and in `runs`.
  The leaderboard leaves them out unless you pass `--include-wiring` or
  `--include-superseded`.
- A suite is the `dataset` block's full reference, org included, from the
  run's `run.json`, or `realrepo` when it has none. Two runs of one suite that record different task manifests stop
  the build.

Numbers compare only when the run settings match: task versions, agent
timeout, native limits, harness, Harbor and OpenEnv versions, resource limits,
network, attempts and capture level. Every output
shows the settings of the runs behind each number, and the leaderboard says
when one suite's runs differ. The database holds only runs from this
repository; it does not import any other leaderboard.

## Using the normal OpenEnv entry point

The bootstrap registers the seam before delegating to OpenEnv's CLI:

```sh
uv run python -m trogonai_harbor harbor rollout \
  --llm-url http://127.0.0.1:8000/v1 \
  --dataset /path/to/harbor/tasks \
  --task-index 0 \
  --harness trogonai-agent \
  --sandbox docker \
  --expose gradio
```

Set `TROGONAI_AGENT_ARTIFACT` to the local archive. Direct Harbor callers
can pass `artifact_url` and `artifact_sha256` as installed-agent options.
`gradio` and `cloudflare`
provide the HTTPS URL a sandboxed Trogon agent needs. `--expose direct`
defaults to the host's loopback, which is not the container's loopback; use it
only when the sandbox can route to the advertised URL and the native provider
accepts it. For a TLS-inspecting path, set `TROGONAI_HARBOR_EXTRA_CA_FILE` to
the CA bundle.

Programmatic callers can use `trogonai_harbor.bootstrap.run_rollout`, which
registers the seam and then calls `openenv.harbor.rollout.run_rollout`.

## Check an inference endpoint for training capture

For vLLM, start a dedicated endpoint with `--return-tokens-as-token-ids`
and `--logprobs-mode processed_logprobs`. From this directory, point
OpenEnv at the endpoint URL and the exact served model ID.

```sh
uv run python -m trogonai_harbor harbor info \
  --llm-url "$LLM_URL" --model "$LLM_MODEL" --harness trogonai-agent --json
```

Check that OpenEnv reports `llm.capture_level` as `tokens`. Then run a
graded tool task through `harbor rollout` with that endpoint and model.
Check that the result is usable, has a verifier reward, and contains
engine token IDs, sampled logprobs, and loss masks for the captured turns.

## Boundaries

- The seam is `untested`, not `validated`. No live OpenEnv/vLLM training run
  has been done here.
- Engine token ids, sampled logprobs, and loss masks require a token-capable
  engine and OpenEnv's `tokens` capture level. The smoke forces `text` and
  makes no such claim.
- No ATIF trajectory converter is implemented. OpenEnv reconciles against
  capture only for this harness.
- No release was published, no hosted job was started, and no external
  service was used.
