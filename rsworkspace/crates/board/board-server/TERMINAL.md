# Resume a sandbox terminal from a Board task

## Configure the deployment

1. Enable `BOARD_SUPERVISION_WRITES=true` and `BOARD_LIVE_RUN_DETAILS=true`
   on Board. The latter retains detailed worker metadata in task history.
   Check the channel audience before opting in.
1. Serve the Console, whose **Channels** view holds the inspector, over HTTPS.
   Route same-origin `/v1/ws` through your authenticated edge proxy to the sandbox WebSocket gateway that owns the
   terminal. With multiple replicas, route both devices to that instance.
   If it stops, follow the [gateway recovery procedure](../../../../docs/how-to/sandbox/open-an-interactive-terminal.md#recover-after-a-gateway-restart)
   before resuming on another replica.
   Plain HTTP works only on loopback. Board does not install this proxy.
1. Validate the exact browser `Origin` and authenticate the user's HttpOnly,
   SameSite session cookie at the edge. Independently authorize access to the
   sandbox account. The gateway session grants that account's sandbox
   permissions, so never authorize it solely because a user can read a task.
1. Strip cookies, incoming `Authorization` and `Sec-WebSocket-Protocol` from
   the upstream request. Mint a short-lived sandbox session server-side via
   `POST /v1/sessions` for the authorized account and inject its bearer
   authorization only on the upstream WebSocket upgrade. Keep credentials
   out of the browser, URLs and logs. Limit socket lifetime to the shorter
   of the user and sandbox sessions. Close connections on revocation.
   The gateway checks tenant, service account, lease, terminal and input
   ownership when attaching.
1. Connect Board and `board-acp-worker` to the same NATS account. Board
   offers a terminal only after the worker process running the task
   answers a live probe on `trogonai.board.live_run.v1.probe.>`. Let only
   Board publish there and only workers subscribe, since any process that
   can answer probes can make Board offer a terminal.
   With no worker answering, the inspector never offers one.

## Publish the terminal

Open the shell with `sandbox.terminal({persistent: true})` using the
[sandbox client](../../../../tsworkspace/packages/sandbox-ws-client/README.md).
Keep the lease alive. Detach the writer before transferring control.

Report `sandbox-terminal:<lease_id>:<terminal_id>` in the claimed task's
`recordLiveRun.liveRun.terminal` alongside the current epoch and recorded
agent session. A host ACP adapter can send this reference as the terminal
ID of a tool call. Under `board-acp-worker --sandbox`, send
`sandbox-terminal:<terminal_id>` instead. The worker supplies the lease
it acquired for this task. Ordinary ACP IDs remain display-only.
Never include a token, key or session grant in the reference.

## Verify the live run

The recorded live run and lease only show what a worker last wrote. A
crashed worker leaves both behind until the lease expires. Before it offers
the terminal, and again on each attachment and input, the inspector asks
`GET /v1alpha1/boards/{board}/threads/{thread}/live-run`. Board then probes the
worker, and the worker asks its agent for the session's `session/status`.
The worker replies only when the agent answers `open` within a second. Board
accepts one reply, from one process, that matches the recorded lease epoch
and holder, session, machine, agent and terminal. It reads the record again
once the replies are in, and the run must still match under an unexpired
lease. Anything else hides the terminal: `not_running`, `unavailable`,
`mismatch` or `conflict` for two processes answering for one run.
The inspector probes again every 15 seconds. It detaches and clears the
display if verification fails or a different worker process answers.
Attach again manually after a worker change.

## Switch devices

Open the claimed task in the inspector. **View terminal** displays plain
text. **Resume with input** requests exclusive control and lets you send
lines. Verify the lease and terminal before sending input. **Detach**
releases this browser's attachment without ending the shell. A disconnected
writer has a limited window to reattach before the gateway cleans up.

A new page reads retained output. The same page resumes after the last
sequence it received. An incomplete-output warning means some history is
missing or the display was truncated. Full-screen editors may need a redraw.
The inspector clears its local transcript when the task binding changes
or the Board lease expires. An expired sandbox session requires a fresh
attachment. A failed attachment never starts a replacement shell.

## Test a live agent through Board locally

Use a Unix host with Docker, Node, and a local model server that supports
streaming OpenAI chat completions without authentication. Set
`BOARD_REAL_MODEL_PORT` to its loopback port and `BOARD_REAL_MODEL` to the
model name it serves. For example, with Ollama serving Qwen3 locally,
run from the repository root.

```sh
cd rsworkspace
mise exec -- cargo build -p board-acp-worker -p acp-host -p trogonai-harness-cli \
  --bin board-acp-worker --bin acp-host --bin trogonai-agent
BOARD_REAL_BIN_DIR="$PWD/target/debug" BOARD_REAL_MODEL_PORT=11434 \
  BOARD_REAL_MODEL=qwen3:0.6b mise exec -- cargo test -p board-server \
  --test sdk real_agent_through_board -- --ignored --nocapture
```

The test starts an isolated JetStream server, a Board gateway with a test
identity, a worker and an ACP host. It holds the agent's model request
while checking the live session. It pauses the agent process, verifies
that the worker's current claim alone cannot pass the probe, then resumes
that process. It forwards the request to the local model and compares the
streamed answer with the reply on the completed task.

This exercises task supervision. Browser sign-in, PTY handoff and
physical-device access require separate checks.
