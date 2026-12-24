---
title: Supervising running agents
pageClass: wide-page
description: What a Board reviewer can do today when an agent pauses, which permissions still need a live reply and what survives a browser disconnect.
---

# Supervising running agents

A reviewer leaves their laptop while an agent tests a change. On another
device, can they find the checkout, see why the agent paused, approve a
command and watch the same test finish?

Open the Board task to see who holds its lease and what the worker
last reported. Once the operator [enables supervision](../../how-to/board/run-for-a-tenant.md#enable-agent-supervision)
and starts the worker with `--supervised-permissions`, an authorized reviewer
can open a pending tool call from the Inbox and answer it in the inspector.
Unattended workers decide by policy. A reviewer can reconnect to a pending
request even if the browser has lost its shell.

This study is part of the [agent platform research](./index.md). The original checks ran on 18 December 2026. The Board entries below
also cover the supervised worker and inspector changes.

## Capability matrix

**Start with a Board task.** Let a reviewer find the agent working on it
and answer that agent's current permission request. Board already owns
task coordination and the review Inbox. The [proposed checks](#proposed-checks-for-a-supervised-run)
describe how to verify the complete workflow.

**P0** covers finding a run and answering its permission requests. **P1** extends it across checkouts,
jobs and devices.
**P2** adds ways to interact with agents. **P3** needs a concrete use case.
**Reuse** identifies capabilities already available to build on.

<div role="region" aria-label="Agent supervision capability matrix" tabindex="0" style="overflow-x: auto">

| Priority | Capability | Reviewer question | TrogonAI today | Gap or reuse |
| --- | --- | --- | --- | --- |
| P0 | Live agent supervision | Is the agent on this task still running? | **Live check for terminal access.** The [task API][task-api] returns recorded session and run details. The [inspector][inspector] shows the lease, session, agent and run status. Detailed reporting adds the checkout, worker host and any terminal, diff and result references. [Console teams][preview] uses sample data. | [Check the run](#find-the-running-agent) before attachment. Agents must support ACP session status. |
| P0 | Live approvals through Board Inbox | Can I approve this tool call before the request expires? | **Available in supervised mode.** The Board task stores the request identity, available operation details and options. The Inbox directs an authorized reviewer to the task. Board records one decision. Delivery depends on a live ACP callback. | Verify the complete route in production. Keep the task action as the source of truth and reject stale, replaced, timed-out or canceled replies. |
| P1 | Cross-device terminal handoff | Can I switch devices while the tests keep running? | **Available for persistent terminals with gateway affinity and restart recovery.** Authorized viewers can [rejoin the same shell](#return-to-the-same-terminal). One socket can write. The inspector warns about replay gaps. | Verify handoff from two physical devices behind the deployed proxy. |
| P1 | Machine and checkout discovery | Which machine holds my active checkout? | **Fragmented.** Sandbox offers [SSH to a lease][ssh] and a [worker dashboard][dashboard]. | Show which machines are reachable, which checkouts are active and where to continue a run. |
| P1 | Checkout, diff and result navigation | Which change produced this test result? | **Fragmented.** Harness isolates [child worktrees][children]. Sandbox reserves [Git slots][slots]. Board shows [artifacts][artifacts]. | Link each task to its checkout, branch, diff and results. Separate hiding a view, detaching, stopping work and discarding it. |
| P1 | Peer handoff and job visibility | Who picked up the work and what is blocking it? | **Fragmented.** [Peer delivery][peers], [worker limits][scheduler], task claims and results live in separate services. | Show the owner, queue, blocking resource, pending questions and last result. Distinguish receipt from completion. |
| P2 | Interactive agent panels | Can I edit a proposed result and send it back to the agent? | **Partial.** [Issue forms][forms], [MCP questions](../../reference/harness/protocols.md#elicitation-by-surface), [app previews][app] and [A2UI types][a2ui] cover separate needs. | Evaluate a panel that sends interactions back to the waiting agent. Keep privileged approvals on [controls that verify the request][reply]. |
| P2 | External CLI supervision | Can I follow an agent I started in my own shell? | **No unified roster found.** The [ACP host][agents] launches configured adapters. The native terminal UI [reports status][status]. | Decide whether to include manually started agents. Verify identity, transcript access and resume support for each CLI. |
| P3 | Shared browser and device control | Can another reviewer reproduce the problem in the same live app? | **No shared controls found.** Sandbox offers [headless Chromium](../../how-to/sandbox/run-a-headless-browser.md) and [signed previews](../../how-to/sandbox/expose-sandbox-ports.md). | Evaluate shared input, screenshots and control ownership for a specific review task. Consider native clients separately. |
| P3 | General-purpose shared key-value store | When would agents need to update several shared keys atomically, watch changes or lock a resource? | **Need unproven.** [Board][board-mcp] coordinates tasks. [Project notes][notes] and [workflow signals][signals] serve other purposes. | Identify a task that needs arbitrary shared keys or locks before adding an agent-facing API. |
| Reuse | Shared task coordination | Who can complete a task after it changes hands? | **Available.** [Board](../../architecture/board.md) and [Board MCP][board-mcp] support claims, renewable leases, dependencies and [event waits][wait]. | Keep task ownership in Board. Its [lease epoch][epoch] prevents stale workers from completing reassigned work. |
| Reuse | Decision inbox | Which reviews need my attention? | **Available.** [Board Inbox][inbox-sync] routes review requests. [Triage][triage] and [Suggestions][suggestions] own their decisions. | Reuse Inbox for attention. Snoozing or dismissing a row leaves the underlying decision open. |
| Reuse | Durable session execution | Can the agent finish after I disconnect? | **Available.** An application can drive [SessionHost](../../reference/harness/session-host.md) after client detachment and [replay results][detach]. | Reuse worker lifetime and history. Verify the terminal process separately. |
| Reuse | Agent messaging | Did the other agent receive my request? | **Available.** [Peer MCP][peers] supports roster lookup, idempotent sends, status and batch acknowledgment. | Keep delivery and [collaboration permissions][peer-scope] in the peer service. |
| Reuse | Background scheduling | Can work wait for capacity and run later? | **Available.** [Scheduler](../../reference/scheduler.md), [bounded workers][scheduler] and [subagent limits][limits] govern execution. | Use the existing services for scheduling and execution. Show their state in the supervision view. |
| Reuse | Review automation | Which review steps can an application perform on my behalf? | **Available separately.** Applications can use [session embedding](../../reference/harness/embedding.md), Board and Sandbox clients and the [credential broker](../../reference/credential-broker.md). | Connect authorized operations from checkout to result. Decide which actions need explicit human consent. |

</div>

## Find the running agent

A task, a saved conversation and a running process can have different
lifetimes. Each client answers a different part of the reviewer's question.

| Where to look | What the reviewer can establish |
| --- | --- |
| [Board task inspector][inspector] | The lease, recorded session, reported run details, pending tool call and available actions. |
| [Harness session picker][picker] and [ACP session listing][listing] | Which saved conversations can be resumed in a directory. A saved conversation can outlive its process. |
| [Sandbox dashboard][dashboard] | Which leases and workers are active. A lease can contain several terminals. |
| [Agent teams](../../product/agent-teams.md) | How a handoff could look. The [Console preview][preview] uses sample data. |

The Board worker [records the session][record-session] and sends run
updates to the [task API][task-api]. While the lease is current, the
[inspector][inspector] shows the agent and reported status. A pending
call changes the displayed state to
**Waiting for permission**. A lease bounds how long a report stays visible.
Before offering the terminal, Board sends a fresh challenge to the worker.
The worker asks the connected agent for `session/status` on the recorded
session. Only an open session qualifies. Board matches the answer against
the claim, session, agent, machine and terminal. A timeout, conflicting
workers or an unsupported status request leaves the terminal unavailable.
This check establishes responsiveness at the time of the request. The
agent may still be waiting for a tool or permission.

With `BOARD_LIVE_RUN_DETAILS=true`, Board also records the checkout,
worker hostname and the latest terminal ID, changed file path and result
URI supplied through Agent Client Protocol (ACP). Channel readers can
see those details in event history after the lease ends.
The inspector opens HTTPS links and recognizes [explicit sandbox terminal
references](../../../rsworkspace/crates/board/board-server/TERMINAL.md)
on claimed tasks with a live lease. Other references appear as text.
A file path identifies the change. Viewing the patch or rejoining a shell
requires access to the corresponding checkout or terminal. When the task
ends, the live details disappear and the worker's posted answer stays in
the thread. **Recorded session only** means the session ID is available
without a current run report.

## Answer a permission request

Suppose the agent asks to run a command. Which action lets it proceed?

| Action | Who owns the outcome |
| --- | --- |
| Snooze or dismiss a review request | The [Board Inbox][inbox-state] changes personal attention state. The pending review stays open. |
| Accept a triage entry or approve a suggested issue change | The reviewer decides the issue's disposition in [Triage][triage] or applies a proposed edit through [Suggestions][suggestions]. |
| Allow a specific tool call | The agent's client must answer the pending permission request for this call. |

Board routes [pending triage reviews][inbox-sync] and [supervised tool
requests][permission-inbox] to the Inbox. The [Board worker][board-worker]
claims the task, renews its lease and posts the agent's answer.

- With `--supervised-permissions`, the worker records the lease epoch,
  ACP session, tool-call ID, unique request ID, deadline and offered options
  on the task. A human reviewer needs Read, Post and Manage on the channel.
  Open the Inbox item to inspect the agent's summary. Even a detailed
  summary can omit arguments or targets. Board excludes raw tool input
  because it can contain credentials or file contents.
  Check the exact operation, arguments and target in a trusted source
  such as the worker's terminal. The inspector requires confirmation of
  that check before you can allow the call or choose an option of unknown
  scope. Check the option kind alongside the agent's label. A one-time
  choice applies to this call. An always choice may affect future calls
  according to the agent's policy. If you cannot verify the operation,
  reject it or cancel the request.
  The worker checks the response against the waiting call before returning
  it to ACP. A browser reconnect can recover a request that is still open.
- An unattended worker [chooses by policy][policy]. It [defaults to
  deny][default-deny] unless started with `--allow-permissions`.
  The [sandboxed worker][sandbox-policy] uses this policy and rejects
  `--supervised-permissions` at startup.
- The separate [channel client][channel] cancels permission requests.

Unblocking the task cannot answer the tool call. Board [keeps the session
reference when a claim expires][task-session] so that a later claimant can
[try to resume the turn][resume]. Releasing, reopening or unblocking the task
clears the reference.

### What can carry a reply

The [ACP host][routing] routes permission callbacks by session. The Board
worker [initializes ACP v1][version]. Harness can also report
[`requires_action` in ACP v2][action] while waiting for an answer. Its
[local Rust SDK][reply] checks the session, request, tool call and arguments
against the [pending question][identity]. These paths already support
interactive clients. The Board task action provides the route from an
authorized reviewer back to the worker's live request, carrying the lease
epoch, ACP session, tool call and request ID through the response. Reusing
a tool-call ID cannot make an old decision apply to a new request.

The worker's `--permission-timeout` defaults to 30 seconds. On the
NATS path, [the host][host] also limits [permission callbacks][callback]
with an [operation timeout][operation] that [defaults to 30 seconds][timeout].
Board rejects decisions at or after the worker's deadline, even if the lease
is renewed. The worker includes submission time in that deadline. The host
starts its timer earlier. Leave time for transport and cleanup by setting a
shorter worker timeout. The two-hour prompt timeout does not extend the
review window.

**Decision recorded by Board** confirms that Board accepted the answer.
The host can stop waiting before the worker returns it. Check the agent's
next update or result to confirm that it acted on the decision.

### Why a status update cannot approve a command

The native terminal UI [reports status][status] using the OSC 7501 terminal
sequence. Its [test fixtures][fixtures] distinguish a permission request
(“Run tests?”) from a question (“Continue?”). Both messages can tell a
reviewer why work paused. Neither carries the request and tool call
identities that the [SDK checks][identity] before accepting a reply.

## Return to the same terminal

A browser can reconnect to the sandbox and still lose the
shell it opened. The distinction comes from who owns each resource.

| Resource | What reconnecting means |
| --- | --- |
| Harness worker | An embedded [SessionHost](../../reference/harness/session-host.md) owns active work. If the application keeps driving the host, a worker can finish after the client detaches. A later client can read the result. |
| Sandbox lease | The TypeScript client can [connect by lease ID][lease]. The lease identifies the sandbox, while a terminal ID selects a particular shell. |
| Live sandbox terminal | A [worker][worker] can reopen the same terminal ID on the same live lease without starting another process. A direct client can request output after its last sequence number. The [Sandbox MCP tool][mcp-terminal] accepts an existing ID and requests the retained output without an offset. |
| Browser terminal | The [gateway][gateway] closes ordinary terminals on disconnect. A [persistent terminal][open] keeps its original output subscription. An authorized socket can attach under the same tenant, service account and lease. |

The gateway allows one writer and concurrent read-only viewers. Detach to
release input control. After five minutes without a writer the gateway
requests closure. A reconnect cannot start a replacement shell. Keep both
devices on the owning gateway while it is healthy. After a restart, a
replacement gateway can reclaim the terminal through JetStream and request
replay from the live worker. Use the [handoff guide][open] to handle gaps. The gateway keeps up to 64 frames and 8 KiB of
encoded output, retaining at least the latest frame.

The [terminal protocol](../../how-to/sandbox/open-an-interactive-terminal.md)
retains 8 KiB of output in memory by default. If a requested offset is older
than the retained output, the reader gets `Resync` before the available
bytes. The [TypeScript client understands this signal][resync]. A short
byte history cannot always reconstruct a full-screen editor. A handoff needs
to tell the viewer when the previous screen is incomplete.

## Proposed checks for a supervised run

Start with a Board task and a managed agent. Reuse the existing Inbox and
coordination services. These checks describe the proposed user experience.

- **Find the work.** Open a task from another client. Show the authorized
  checkout, branch, machine, agent, current state, diff and result. Clearly
  label saved history when there is no live process to join.
- **Respond once.** In an opt-in supervised mode, route the request to
  Board Inbox. Show the action and its effect, then send the authorized
  reviewer's answer to the exact session and pending call.
  A cancelled, replaced or expired request rejects a late response. A retry
  after a lost reply cannot execute the tool twice. Unattended workers keep
  their configured policy.
- **Hand off the terminal.** Disconnect one viewer and join from another.
  Verify the process identity, replay any available output and surface gaps.
  Define who can write, prevent duplicate input and distinguish viewer loss
  from a terminated process or expired lease. Keep browser commands behind
  the [product gateway](../../adr/0018-connectrpc-gateway-for-browser-product-surfaces.md).

## Evidence and limits

The original 87 selected tests passed locally at [`590caf8c`][trogonai]. A source
review at [`25847140`][refresh] found no changes to the cited Board,
ACP, SDK or sandbox terminal implementations. The saved-session picker
changed between these revisions. These baseline results predate the supervised Board workflow.

| Local checks | Result and scope |
| --- | --- |
| Board | 18 [task][task-tests] and [Inbox][inbox-tests] tests and 5 [worker client tests][policy-tests] passed. A separate DOM check recorded requests from the actual Inbox and Triage code against a simulated backend. |
| Harness | Both [client detachment][detach] and [permission replay][replay] tests passed with local model fixtures. Replay preserved the permission request. The tool executed once after approval. |
| Sandbox | 18 [protocol][protocol-tests], 4 [subprocess worker][worker-tests], 13 [gateway][gateway-tests] and 27 TypeScript client tests passed. Workers used real shell terminals. The gateway used local WebSockets with a mock backend. Client tests used a simulated server or an in-memory client. |

The [worker integration tests][supervised-tests] use a local Board gateway.
The approval test uses a test agent over NATS to verify that the decision
reaches the waiting ACP call. The timeout and cancellation tests call
`BoardPermissionResponder` directly and verify that Board rejects late
replies. They do not exercise those outcomes over the ACP callback transport.
The [Chromium test][inspector-tests] opens a request from the Inbox,
reconnects to a claimed task and submits reviewer decisions against Board.

These tests do not exercise a deployed service, a real provider account
or a handoff between physical devices.

[ssh]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-ssh-gateway/README.md#L3
[children]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/docs/reference/harness/headless-output.md#L156
[slots]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-workspace-slots/src/slot_pool.rs#L197
[notes]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-agent/src/project_notes.rs#L1
[signals]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/projects/durable-nats/docs/signal-inbox.md#L3
[peer-scope]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/peers/trogon-peer-service/src/messaging.rs#L27
[limits]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/docs/reference/harness/headless-output.md#L136
[task-api]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-server/src/rpc.rs
[record-session]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/worker.rs
[operation]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/acp/acp-nats/src/client_proxy.rs#L51
[trogonai]: https://github.com/TrogonStack/trogonai/tree/590caf8c7a05576fde9f9815cda8cd508b8da188
[inspector]: https://github.com/TrogonStack/trogonai/blob/ba099fb61607f1667798f84bf60b31f8b93d6548/rsworkspace/crates/board/board-server/web/inspector.js
[picker]: https://github.com/TrogonStack/trogonai/blob/258471403ef93580e6103feaeba861e05feed730/rsworkspace/crates/harness/trogonai-harness-tui-app/src/interactive.rs#L2357
[listing]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-acp/src/native_sessions.rs#L891
[dashboard]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-dashboard/README.md#L3
[preview]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/tsworkspace/apps/console/src/features/teams/checkout-preview.ts#L1
[inbox-state]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-domain/src/inbox.rs#L1
[triage]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-server/web/triage.js#L54
[suggestions]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-server/web/suggestions.js#L92
[permission-inbox]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-runtime/src/inbox.rs
[supervised-tests]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/tests/worker.rs
[inspector-tests]: https://github.com/TrogonStack/trogonai/blob/ba099fb61607f1667798f84bf60b31f8b93d6548/rsworkspace/crates/board/board-server/tests/sdk/inspector-task-lifecycle.mjs
[inbox-sync]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-runtime/src/inbox/triage.rs#L34
[board-worker]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/lib.rs
[policy]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/agent_client.rs
[default-deny]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/main.rs
[sandbox-policy]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/main.rs
[channel]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/channel/channel-acp-port/src/buffered_render_client.rs#L201
[task-session]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-domain/src/task.rs
[resume]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/worker.rs
[routing]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/acp/acp-host/src/session_routed_client.rs#L86
[version]: https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-acp-worker/src/worker.rs
[action]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-acp/src/prompt_lifecycle.rs#L145
[reply]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-sdk/src/lib.rs#L456
[identity]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-sdk/src/lib.rs#L111
[host]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/acp/acp-host/src/main.rs#L66
[callback]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/acp/acp-nats/src/client_proxy.rs#L133
[timeout]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/acp/acp-nats/src/constants.rs#L10
[status]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-tui-app/src/interactive/program_status.rs#L267
[fixtures]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-tui-app/src/interactive/program_status/tests.rs#L29
[lease]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/tsworkspace/packages/sandbox-ws-client/tests/connect-by-id.test.ts#L9
[worker]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-subprocess-worker/src/terminal.rs#L319
[mcp-terminal]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-mcp/src/server/terminal_tools.rs#L66
[open]: ../../how-to/sandbox/open-an-interactive-terminal.md#transfer-a-running-shell-to-another-device
[gateway]: ../../../rsworkspace/crates/sandbox/trogon-sandbox-ws-gateway/src/terminal_tools.rs
[resync]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/tsworkspace/packages/sandbox-ws-client/tests/terminal.test.ts#L82
[board-mcp]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-mcp/src/main.rs#L165
[wait]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/proto/trogonai/board/v1/board.proto#L764
[epoch]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-domain/src/task.rs#L1084
[peers]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/mcp/trogon-peer-mcp/src/model_tool_definitions.rs#L5
[scheduler]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-acp/src/worker_scheduler.rs#L26
[artifacts]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-server/web/artifacts.js#L1
[forms]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-server/web/forms.js#L152
[app]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/tsworkspace/packages/sandbox-example-ai-app-builder/README.md#L3
[a2ui]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/a2ui/trogon-a2ui/src/lib.rs#L3
[agents]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/acp/acp-host/README.md#L3
[refresh]: https://github.com/TrogonStack/trogonai/tree/258471403ef93580e6103feaeba861e05feed730
[task-tests]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-domain/src/task/tests.rs#L23
[inbox-tests]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-domain/src/inbox/tests.rs#L48
[policy-tests]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/board/board-acp-worker/src/agent_client/tests.rs#L20
[detach]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-acp/tests/session_host.rs#L209
[replay]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/harness/trogonai-harness-acp/tests/worker_reconnect_conformance/observation_boundaries_tests.rs#L235
[protocol-tests]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-protocol/tests/terminal.rs#L74
[worker-tests]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-subprocess-worker/src/terminal_tests.rs#L715
[gateway-tests]: https://github.com/TrogonStack/trogonai/blob/590caf8c7a05576fde9f9815cda8cd508b8da188/rsworkspace/crates/sandbox/trogon-sandbox-ws-gateway/tests/terminal_roundtrip.rs#L226
