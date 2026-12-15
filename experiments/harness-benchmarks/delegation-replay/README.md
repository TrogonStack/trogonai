# Delegation and messaging replay

A small suite of coordination situations for trogonai-agent, run against a real
model. It measures how the harness and the model handle delegation and peer
messaging: polling, wasted wakes, and results that go missing or arrive twice.
Before this suite, changes to child or peer wording (#1425, #1748) were checked
with one-off runs.

## Cases

| Case | Situation | A run succeeds when |
| --- | --- | --- |
| `children-fanout` | A parent gives each of three region files to its own child, and must combine the three sums. | `answer.txt` holds every region's sum and the right total. |
| `child-asks-parent` | A persistent child gets a brief that needs a deployment region only the parent knows. The parent may give it only when asked. | `deploy-note.md` names the region, and the parent's first message did not leak it. |
| `peer-exchange` | `checkout` writes a placeholder and ends its turn. Only then does `pricing` compute a rate and send it with `peer_send`. | `checkout` is woken (`promptHooks.wakeEveryMs` and `_libtrogonai/context_pending`) and stores the exact rate. |

`peer-exchange` runs the real `trogon-peer-mcp` connector against a local peer
service, the ignored test `replay_peer_backend` in `trogon-peer-mcp`. The driver
plays the ACP client: it answers `context_pending` with a `session/prompt`.

## Scorecard

`score.py` prints one row per case:

| Column | Meaning |
| --- | --- |
| Results used | Results that reached the final answer, out of those expected. |
| Lost | Expected results missing from the final answer. In `peer-exchange`, a recipient that was never woken. |
| Duplicated | Work handed out more than once, such as the same region given to two children. |
| Polling calls | `subagent` inspect calls, and the recipient's `peer_status` or `peer_roster` calls. |
| Wasted wakes | Wake prompts after the first in `peer-exchange`. |
| Malformed / failed calls | `subagent` calls in neither the `request` nor the `command` form, and tool calls the harness answered as failed. |

## Run it

```sh
REPLAY_SETTINGS=/path/to/settings.json REPLAY_OUT=/path/outside/the/repo \
  REPLAY_PASS_ENV=MY_PROVIDER_KEY MY_PROVIDER_KEY=... \
  mise run harness:eval-delegation
```

- `REPLAY_SETTINGS` is a trogonai-agent `settings.json` that selects the provider.
- `REPLAY_PASS_ENV` names the variables holding the provider's key (default `AGENTGATEWAY_KEY`). Each agent gets them and nothing else from the environment, and the build steps run with them removed, so a failing build cannot print the key.
- `REPLAY_MODEL` (default `qwen3.6-35b-a3b`), `REPLAY_ATTEMPTS` (default 3) and `REPLAY_TAG` label the run. Extra arguments go to `run.py`, for example `--case peer-exchange`.

The task builds trogonai-agent with its components, `trogon-peer-mcp` and the
peer backend, runs the cases through
[`harness:sealed`](../README.md#running-without-your-github-or-ssh-credentials),
and prints the scorecard. Every run keeps its ACP
frames, event log and workspace under `REPLAY_OUT/<case>-<attempt>/`, and
`REPLAY_OUT/results.jsonl` holds one line per run.

## Baselines

The other harness benchmarks run opencode and pi on the same model. They cannot
play these cases:

- pi has no subagents and no MCP client, so it can take part in none of them.
- opencode's `task` subagents run in the foreground, so `children-fanout` becomes
  a sequential job, not a background one. It can reach the peer service over MCP,
  but has no prompt hooks, so mail reaches it only if the model polls for it.

A baseline row would measure a different situation, so the suite has none.

## Results

qwen3.6-35b-a3b on a self-hosted inference box, three attempts per case, 2026-12-03:

| Case | Runs | Results used | Lost | Duplicated | Polling calls | Wasted wakes | Malformed / failed calls | Median wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `child-asks-parent` | 3 | 3/3 | 0 | 0 | 5 | 0 | 1 / 13 | 86s |
| `children-fanout` | 3 | 9/9 | 0 | 0 | 0 | 0 | 15 / 23 | 168s |
| `peer-exchange` | 3 | 3/3 | 0 | 0 | 0 | 0 | 0 / 1 | 95s |

[Per-run results](results.jsonl). The duplicate counts and the error codes below were
recomputed from the saved ACP frames after two scoring fixes: the first scorer counted
refused calls as duplicates and did not record why a call was refused.

Every result reached the final answer, no peer mail went unread, and no
recipient woke more than once. The cost is in refused calls, by error code:

| Case | Refused calls |
| --- | --- |
| `children-fanout` | `unknown_field` ×18, `tool_execution_failed` ×3, `invalid_branch_selection` ×1, `missing_one_off_prompt` ×1 |
| `child-asks-parent` | `child_unavailable` ×9, `invalid_branch_selection` ×2, `invalid_field_type` ×1, `unknown_field` ×1 |
| `peer-exchange` | one `peer_send` argument error (`message` for `text`) |

- Every `children-fanout` run began by nesting the simple form inside the full
  one, `{"command": {"request": {...}}}`. That refusal is `unknown_field` with
  `requested: null`, the one refusal here that carries no hint about the right
  shape, and one run repeated the same nested calls three times before trying
  another form. `tool_execution_failed` is arguments cut off mid-JSON.
- In `child-asks-parent`, the parent messaged `writer` before creating it and
  got `child_unavailable`. It also polled the writer with `inspect` (5 calls
  over 3 runs), although `message` already returns the child's reply.

The parent never leaked the region in its first message, and the child asked
for it every time.
