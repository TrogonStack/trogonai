# Resume a sandbox terminal from a Board task

## Configure the deployment

1. Enable `BOARD_SUPERVISION_WRITES=true` and `BOARD_LIVE_RUN_DETAILS=true`
   on Board. The latter retains detailed worker metadata in task history.
   Check the channel audience before opting in.
1. Serve the inspector over HTTPS. Route same-origin `/v1/ws` through your
   authenticated edge proxy to the sandbox WebSocket gateway that owns the
   terminal. With multiple replicas, route both devices to that instance.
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
