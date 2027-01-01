# Hosted ACP

Run `trogonai-agent hosted-acp` for one ACP v1 or v2 turn over standard input and
output. Start one process per turn. The host owns the conversation, tools,
model proxy and authorization. The process holds one session in memory. It
does not open a user profile, load project instructions or expose local tools.

## Bind a route

Set `TROGONAI_HOSTED_PROVIDER` to a JSON provider registry with one provider
and one model. This example uses a local proxy that speaks Chat Completions.

```json
{
  "localproxy": {
    "protocol": "openai-chat-completions",
    "base_url": "http://127.0.0.1:8123/v1",
    "auth": {"type": "bearer", "env": "TROGONAI_HOSTED_PROXY_KEY"},
    "model_metadata": {
      "hosted-model": {
        "context_window": 128000,
        "max_output_tokens": 4096,
        "supports_tool_use": true
      }
    }
  }
}
```

Pass a short-lived proxy credential in `TROGONAI_HOSTED_PROXY_KEY`. Keep
upstream credentials in the proxy. Configure `openai-responses` for Responses
or `anthropic-messages` with `x-api-key` for Messages. The transport accepts
only POST to the selected path under `http://127.0.0.1:<port>/v1`. It ignores
proxy environment variables and refuses redirects. Model fallback is disabled.
The host enforces network isolation, per-call budgets, first-output and
whole-turn deadlines, and timeouts on callbacks. On timeout cancel the
session, reap the child and reconcile outstanding operations before retrying.

## Select a turn component and lifecycle hook

For a [guest-backed turn](hosted-wasm.md), set `TROGONAI_HOSTED_COMPONENT`
to `embedded` for the release guest or to an absolute path for a guest file.
To add a WebAssembly lifecycle hook to either a native turn or a guest, set
`TROGONAI_HOSTED_HOOK_COMPONENT` to the absolute path of a trusted hook.
Leave both unset for the default native turn. The launcher refuses invalid
components, hooks with no supported event, and guests without the hook
interface when a hook is selected.
The client manifest, local profiles and `TROGONAI_AGENT_HOOK_COMPONENT` cannot
select a hosted hook.

The hook can observe turn start and end, prepare a request, inspect a tool
call before approval and request a continuation at stop. It can replace
the client's instructions. A continuation adds a user message that can
appear in exported history. It spends a step and requires a new model
approval. Account for both when choosing a hook and retaining history.

The hook can block a tool call. If it changes the arguments, fails or times
out during that check, the harness denies the call before requesting
permission. Each hook invocation has a two-second deadline. The hook has
no network or terminal access and receives no proxy credential.

## Start a turn

Each wire frame is one line of JSON. The examples show request parameters.
Send `initialize` with the full manifest, including `tools: []` for no tools.
This example uses ACP v1.

```json
{
  "protocolVersion": 1,
  "clientCapabilities": {
    "_meta": {
      "libtrogonai": {
        "instructions": "Answer in the customer's language.",
        "tools": [
          {
            "name": "reply",
            "description": "Return the final answer.",
            "exclusive": true,
            "inputSchema": {
              "type": "object",
              "properties": {"answer": {"type": "string"}},
              "required": ["answer"]
            }
          }
        ],
        "hosted": {
          "version": 1,
          "maxSteps": 4,
          "history": [
            {"role": "user", "text": "Find my order."},
            {"role": "assistant", "text": "Which order?"}
          ]
        }
      }
    }
  }
}
```

Require `result._meta.libtrogonai.hosted.version` to equal `1` before sending
any user input. Use a positive `maxSteps`. The optional `effort` field selects
a reasoning effort. Omit the new input from history. Instructions, each
tool description and each serialized input schema have separate 64 KiB limits.
Tool names are unique and at most 64 bytes.

1. Send `session/new` with `{"cwd":"/","mcpServers":[]}`. The root is virtual.
1. Use the returned `sessionId` in `session/prompt`. Send exactly one text block
   in `prompt`. A slash command such as `/compact` is literal input.
1. Answer host requests while the prompt is pending. Send `session/cancel`
   with this session ID to interrupt it. Close stdin after the prompt response.

ACP v1 does not support session restore in this launch. Both versions reject
additional turns, MCP servers, settings changes and local tools.

## Use ACP v2

Offer `protocolVersion: 2` and move the same manifest to
`capabilities._meta.libtrogonai`. The hosted extension still uses version 1.
The launcher uses [regular ACP negotiation](protocols.md) and returns `info`,
`capabilities` and `_meta.libtrogonai.hosted`. Check both versions before
sending input. The agent advertises session status and accepts only text.

```json
{
  "protocolVersion": 2,
  "info": {"name": "my-host", "version": "1"},
  "capabilities": {
    "_meta": {
      "libtrogonai": {
        "instructions": "Answer briefly.",
        "tools": [],
        "hosted": {"version": 1, "maxSteps": 1, "exportHistory": true}
      }
    }
  }
}
```

1. Use `session/new` with `cwd: "/"`. Omit `mcpServers` or pass an empty array.
1. Send one literal text prompt. The reply contains the accepted `messageId`.
   The matching `user_message_chunk` and a `running` state follow.
1. Keep answering callbacks until a `session/update` carries
   `sessionUpdate: "state_update"`, `state: "idle"` and a `stopReason`.
   A permission wait reports `requires_action`. Verify the exact tool name
   in `subject.toolCall.title`, its `toolCallId` and its `rawInput`.
1. Read terminal receipts and history from
   `params.update._meta["libtrogonai/hosted"]`. Provider usage has its own
   `trogonai/usage` key. An accepted turn that fails ends with
   `stopReason: "error"` and `params.update.error`, including the same
   `data` fields as a v1 error. A refusal before acceptance is an RPC error.

A prompt may include an `idempotencyKey` of 1 to 255 characters. A matching
retry on the open session returns the same accepted message ID, even after
close and resume. It produces no second turn or repeated callbacks. Reusing
the key with changed input, using another key or sending an unkeyed second
prompt fails. The host still owns idempotency across processes.

`session/list` with `{}` returns zero or one session. `session/status`
reports the open state or `saved` after close. Use the exact returned
`sessionId` to cancel, close or resume. Cancellation and close withdraw
outstanding requests with `$/cancel_request` and end the running turn.
A dispatched tool without a confirmed result requires reconciliation.
Close leaves the session in process memory. Use `session/resume` while
idle with that ID, the same virtual root and no MCP servers. Omit
`replayFrom` for state only or supply `{"type":"start"}` to replay committed
session history followed by `replay_complete`. Both report idle before the
resume response. Replay excludes the prior history supplied at initialization.
Resume never resets the turn budget. Closing stdin discards the session.
Start a fresh process with approved history to authorize another turn.

## Hosted options

Set options under `clientCapabilities._meta.libtrogonai.hosted` in v1 or
`capabilities._meta.libtrogonai.hosted` in v2. Require the
features your integration uses in `result._meta.libtrogonai.hosted.features`
before starting a session. A client that handles actions and corrections
should require `structuredHistory`, `exportHistory`, `trackCorrections` and
`reconcileTools`. Ordinary ACP does not provide these guarantees.

| Option | Effect when enabled |
| --- | --- |
| `autoFitContext` | Allows the launcher to omit older exchanges from model requests and retry an opening context rejection once. |
| `exportHistory` | Returns a reusable conversation at a complete turn boundary. |
| `trackCorrections` | Requires identified messages and an after-call checkpoint. |
| `reconcileTools` | Tracks dispatch outcomes and stops on uncertain results. |
| `callUsage` | Reports usage for each accepted model response. |
| `maxToolResultBytes` | Sets the live UTF-8 text limit from 1024 through 524288 bytes. Initialization echoes the effective value, which defaults to 65536. |
| `resultPictures` | Selects `beside` or `omitted` on a Messages route. |
| `jsonResponses` | Requests a nonstreaming JSON reply on a Responses route. |
| `responseScope` | Enables explicit storage grants on a JSON Responses route. |

ACP v2 always enforces tool reconciliation to prevent duplicate dispatch
and report uncertain effects. Other flags default to false. All flags
default to false in v1. Omit optional strings to retain native behavior.
Each ACP frame must fit in 8 MiB with JSON escaping and media included.
Use a number or a string of at most 512 JSON-encoded bytes for the prompt ID.
Repeated JSON keys are invalid. A rejected initialization reports the field
or limit without including its contents. Correct it before opening the session.

## Conversation history

Supply `history` in chronological order. An assistant entry can contain
`text`, `toolCalls` or both. Follow it with one tool entry per call in
the same order. IDs must be distinct in a batch. Both ID and name must
match. Historical calls grant no execution rights.

On Responses routes, check for the `responsePhases` feature before replaying
assistant text with a `phase`. Preserve `commentary` and `final_answer` on
their original entries. A tool call without text cannot carry a phase.
The export keeps separate assistant messages in order and omits private
reasoning and provider item IDs.

```json
[
  {"role":"user","text":"Look up my order."},
  {"role":"assistant","toolCalls":[{"id":"call_1","name":"lookup","input":{"order":7}}]},
  {"role":"tool","toolCallId":"call_1","name":"lookup","text":"Ready","isError":false},
  {"role":"assistant","text":"Your order is ready."}
]
```

An optional `inputJson` preserves the original argument string and must
decode to the same object as `input`. A tool entry can carry `images` with
`mimeType` and base64 `data`. Its text may occupy up to 524288 UTF-8 bytes.
For a denied or cancelled operation, keep the exported `status` and set
`isError` to true. System instructions belong in the manifest.

With export enabled, read `history` in the terminal metadata on
`end_turn` or `max_turn_requests`. In v1 this is
`result._meta.libtrogonai.hosted.history`. The export contains the model input,
assistant reply and completed results, including a terminal result. It
excludes system instructions and pending corrections. `historyUnavailable`
reports `incomplete` or `frame_limit` when a complete export cannot fit or
cannot be represented. The host records actual delivery separately. Replace
unheard speech, unposted drafts and revoked content before reuse.

To preserve a cacheable opening, reuse the approved transcript and keep
instructions, route and tools stable. Rebuilding a message, removing expired
state or trimming a result can invalidate a previous request. Always remove
sensitive or stale state when required. A matching prefix at the launcher
does not guarantee a hit after proxy translation.

## Fit history to the model window

By default, the launcher sends the entire supplied history and leaves
overflow recovery to the host. To opt in, set `autoFitContext: true` and
check for `autoFitContext` in the returned features. Keep critical rules in
`instructions`. Keep the current request in `session/prompt`.

When the route declares a context window, the launcher reserves the model's
output budget and targets 80% of the remaining tokens. It estimates the
cost of the tools and messages after each pre-call checkpoint. It removes
the oldest complete exchanges until the estimate fits. A user message
following an assistant reply or a tool result starts a new exchange.
Consecutive user messages stay together. Calls and their results stay
together. The launcher keeps trailing unanswered user messages, instructions,
the entire live turn and all corrections. Omitted history stays out for the
rest of the turn. Without a known window, the launcher skips this estimate.

If the proxy rejects the opening request with HTTP 413 or a context overflow
on HTTP 400 or 422, the launcher can remove the remaining complete exchanges
and try once more. It requires a new `_libtrogonai/before_model_call` approval
with a new request ID and call number on the same step. Recheck pending
input and grant any Responses storage again. A parent checkpoint must still
match the shortened prefix. The launcher skips recovery if nothing can be
removed, after output or tool execution, or if delivery is uncertain.

`omittedHistoryMessages` in terminal metadata counts the supplied messages
omitted from the last accepted model request. It is zero before any acceptance.
With `exportHistory`, the export includes all omitted exchanges. The host still
owns retention and the next turn's history. Estimates can differ from the
provider's accounting. If the live input alone exceeds capacity or recovery
fails, check the terminal error and shorten the next request.

### Restrict history fitting and recovery with WebAssembly

Set `TROGONAI_HOSTED_POLICY_COMPONENT` to the absolute path of a binary
[`hosted-policy-plugin` or `hosted-context-policy-plugin`](../../../rsworkspace/wit/README.md#hosted-history-policies) component.
The launcher accepts files up to 8 MiB and rejects imports. Each decision
gets a fresh instance with one million fuel units and a 16 MiB limit per
linear memory. The same policy runs for native and guest-backed turns.
A selected policy requires the matching guest imports. Leave the
variable unset to keep the built-in behavior.

With `autoFitContext` enabled, the original `hosted-policy-plugin` receives only numeric bounds.

- `history-budget` receives the estimated tokens available after tools and
  live input, and the number of messages still removable. Return the same
  budget or a smaller one. Zero drops every completed exchange. Returning
  none, exceeding the budget or trapping refuses the call before transport.
  This decision requires a known window and removable history.
- `recover-overflow` receives the HTTP status and remaining removable count
  only for an eligible opening overflow. Return `stop` to keep the original
  error or `retry-shorter` to request the usual fresh approval. Failure stops
  recovery. The policy cannot add attempts or authorize a POST.

The structured `hosted-context-policy-plugin` can choose complete exchanges
and supply a summary. It sees exchange IDs, estimated token and message
counts, tool pair counts, up to eight tool names per exchange, and flags
for images and tool errors. It does not receive tool arguments or results.
Set `TROGONAI_HOSTED_POLICY_EXCERPTS=1` only for a trusted structured policy.
This sends up to 256 UTF-8 bytes each of user and assistant text for the
newest 32 exchanges. These excerpts can contain sensitive content.

Keep IDs in chronological order and select each at most once. The launcher
rejects unknown IDs, a plan over budget or a summary with no omitted
exchange. Summary text must fit 4,096 bytes and the prefixed summary must
fit 1,024 estimated tokens and the remaining budget. The model sees the
summary as user context. An overflow plan must reduce both exchange count
and token cost. A shorter request needs a new approval.

The launcher still checks Responses prefixes and exports the original
history. The client cannot select the component or use it to enable fitting.

## Approve a model or tool call

Answer each request using its JSON-RPC ID. By default a checkpoint accepts only
`{"messages":[]}` or `{"messages":["new user input"]}` with nonblank strings
in arrival order. A missing field, an error or a malformed answer cannot
authorize a call. A failed model checkpoint ends the turn with `refusal`.
Send `session/cancel` to cancel the turn if the host cannot check for new messages.

| Request | Host responsibility |
| --- | --- |
| `_libtrogonai/before_model_call` | Check `sessionId`, `step` and `call`. Supply pending messages before one model request. |
| `session/request_permission` | Check the session, tool call ID, exact name in `toolCall.title` and arguments in `toolCall.rawInput`. In v2 read `toolCall` under `subject`. Select the offered `allow_once` option or deny. |
| `_libtrogonai/before_tool_call` | Compare `sessionId`, `toolCallId`, `name` and `input` with the approval. The ordered `batch` lists every call ID and name in this response. Returning messages blocks this call and the remaining calls until the next model step. |
| `_libtrogonai/tool_call` | Match the same four fields again. Enforce authorization, unread-message checks and idempotency at the business operation. Return its actual outcome. |

With `trackCorrections: true`, answer every checkpoint with objects such as
`{"messages":[{"id":"change-7","text":"Stop."}]}` or an empty list. IDs
are nonblank and at most 128 UTF-8 bytes. A repeated ID with identical text
is ignored within the turn. Conflicting text rejects the checkpoint.

The host must also answer `_libtrogonai/after_model_call` with that shape.
It receives `sessionId`, `step`, `call`, `toolCallIds`, `endedOnText` and
`receivedMessageIds`. A new correction blocks outstanding dispatches.
The terminal metadata separates corrections included in an accepted model
call (`receivedMessageIds`) from those still waiting (`pendingMessageIds`).
Keep the host queue until delivery is settled. Late input can require a new
turn even when the preceding turn ended successfully.

Set `exclusive: true` on any tool that must run alone. It defaults to false.
If a response includes another call, the harness skips permission and
execution for the exclusive tool in either order. Other approved tools can
run. The model can retry the exclusive tool alone after reading the results.
A correction stops calls that have not yet been dispatched. With overlapping
reads, the host may already have received several permission requests.
An approval does not guarantee dispatch. A correction cannot undo an action
the host already executed.

Return a tool result with the matching `toolCallId`, a string `content` and
an optional boolean `isError`. Chat Completions prefixes failed tool output
with `Tool error: ` by default. For images use `contentType: "rich"` with
the encoded rich result. Plain text and decoded rich text each have a
negotiated UTF-8 limit. By default overflow produces a tool error.
With reconciliation enabled, an oversized result after dispatch leaves the
outcome unknown. Image and frame limits apply separately.

After checking for late corrections, the host can set
`terminal: true` on a successful tool result to stop without another
model request. A host that needs another step leaves it unset and supplies
the correction at the next checkpoint. Retain unconsumed input for the next
turn if the current turn has already ended.

## Allow independent reads to overlap

Tools run serially by default. For independent reads, add an
`executionPolicy` to the tool in the initialization manifest. Check for
`boundedReads` in the returned hosted features before starting the session.

```json
{
  "name": "lookup",
  "description": "Look up an order without changing it.",
  "inputSchema": {
    "type": "object",
    "properties": {"orderId": {"type": "string"}},
    "required": ["orderId"]
  },
  "executionPolicy": {
    "effect": "read_only",
    "concurrency": {"boundedRead": 2},
    "replay": "never"
  }
}
```

`boundedRead` accepts integers from 1 through 64. The harness limits a group
to eight calls and respects the lowest declared capacity among consecutive
reads. A write or serial call separates groups. Each call still needs its own
approval. Match replies by request ID and tool call ID. Replies can arrive
in any order. The harness keeps results and receipts in model order.

An execution policy requires both `effect` (`read_only`, `write` or `unknown`)
and `replay` (`never` or `idempotent`). If you omit `concurrency`, only
idempotent reads can overlap. Use `"concurrency": "serial"` to keep those
reads sequential. Exclusive tools cannot use bounded reads. Declaring
idempotence does not request a retry.

## Interpret the outcome

The ACP v1 response or v2 terminal update reports `end_turn`, `max_turn_requests`, `max_tokens`,
`refusal` or `cancelled`. A normal ending alone is no proof of tool success.
Use the host's records for delivered answers and completed actions.
Hosted sessions omit runtime notices and route recovery updates. These
diagnostics can contain provider response bodies. Assistant text and
tool calls remain available to the host.

Read the JSON-RPC error's `data.code` before choosing a recovery action.
The launcher omits the provider's diagnostic text.

| Code | Host action |
| --- | --- |
| `CONTEXT_CAPACITY_EXCEEDED` | Rebuild a shorter history, keeping tool calls and their results together. This covers local overflow and `context_length_exceeded` in an HTTP 400 or 422 body or a failed Responses envelope returned over HTTP 2xx. |
| `PROVIDER_INVALID_REQUEST` | Correct the request before another attempt. |
| `PROVIDER_RATE_LIMITED` | Check the proxy's retry policy and wait for capacity. |
| `PROVIDER_QUOTA_EXHAUSTED` | Check the account balance or spending limit. Waiting for the rate limit to reset cannot restore credit. |
| `PROVIDER_HTTP_ERROR` | Check the proxy logs for the HTTP status and any completed actions before retrying. For HTTP 413, check the request size limit. |
| `PROVIDER_TIMEOUT`, `PROVIDER_OUTCOME_UNKNOWN`, `PROVIDER_STREAM_INTERRUPTED` | Reconcile previous actions and proxy receipts before retrying. |

Other [provider failures](protocols.md) include `PROVIDER_CONNECTION_FAILED`
when the request could not reach the route. A new request still requires
host approval.

## Dispatch receipts and usage

ACP v2, bounded reads and `reconcileTools` each enable dispatch tracking.
Terminal metadata includes `toolBatches` in model order. Each entry has
`toolCallId`, `name` and `outcome`. A call may be
`not_dispatched`, `skipped_exclusive`, `denied`, `superseded`, `succeeded`,
`failed`, `terminal` or `unknown`. Reusing an ID in the live turn cannot
authorize another operation. A skipped exclusive reply on the last step
requires a host decision about delivery.

After dispatch, a missing, malformed, mismatched or oversized result stops
further work. Read `error.data.code` for `TOOL_OUTCOME_UNKNOWN` and check
`error.data.toolCallId` and `error.data.toolBatches`. Reconcile with the
durable business operation before retrying. A process crash can prevent any
receipt from reaching the host. Persist an idempotency key before dispatch.

With `callUsage`, `calls` contains `step`, `call`, `attempt`, `elapsedMs` and
provider `usage`. The input total includes cached reads and writes. Missing
counts are unknown. Match calls to proxy records for failed requests,
partial streams, billing and time to first output. On errors, look under
`error.data.hosted` for available metadata. If `metadataUnavailable` is
`frame_limit`, consult the host journal for omitted groups.

## Messages images

By default tool images remain nested in their results. For a translator
that drops nested images, set `resultPictures` to `beside`. The launcher
places labeled images after the results, marks them as untrusted data and
prioritizes newer images within a 960 KiB encoded request budget. Select
`omitted` for text-only routes. A notice identifies each omitted picture.
This projection affects requests only. An exported history can still contain
the images. Apply the host retention policy before saving it.

## Responses storage

Responses requests default to streaming with storage disabled. Set
`jsonResponses` to true on a nonstreaming route. The launcher buffers up
to 8 MiB under the response deadline and validates the whole output before
offering tools. It discards calls in refused and incomplete responses.

Only enable `responseScope` if the provider and proxy permit storage.
The host supplies a nonblank opaque value of at most 256 bytes bound to
the tenant, conversation, route and privacy generation. Rotate it on any
access change, deletion or reset. The proxy must enforce authorization.

For each approved write, include `responses` in the answer to
`_libtrogonai/before_model_call`. Set `store` to true and `expiresAt` to a
future Unix time in seconds. Expiration limits checkpoint reuse. The host
remains responsible for provider retention and deletion.

When the provider confirms storage of a completed, representable response,
the next pre-call request and terminal metadata can include a
`responseCheckpoint`. To continue, supply the full approved history and
pass that checkpoint unchanged as `responses.parent`. Set `store` to false
to avoid a new write, or grant a write that expires no later than its parent.
The launcher checks the scope, expiry, settings and conversation prefix,
then sends only the new input with `previous_response_id`. The fingerprint
checks consistency. It grants no authorization.

The launcher ignores empty annotation and log probability lists when
matching a prefix. It withholds a checkpoint if one message contains
multiple text parts or annotations the history cannot preserve. If the
requested export is unavailable, use the host's approved transcript.

Omit `responses` to send full history with storage off. A mismatch fails
before transport. After reconciliation the host can start a fresh process
with authorized history and no parent. Never infer cache savings from a
shorter request.
