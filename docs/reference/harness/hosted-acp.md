# Hosted ACP

Run `trogonai-agent hosted-acp` for one ACP v1 turn over standard input and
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

## Start a turn

Each wire frame is one line of JSON. The examples show request parameters.
Send `initialize` with the full manifest, including `tools: []` for no tools.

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

Session restore, additional prompts, MCP servers, setting changes and other
[general ACP operations](protocols.md) are unavailable in this launch.

## Hosted options

Set options under `clientCapabilities._meta.libtrogonai.hosted`. Require the
features your integration uses in `result._meta.libtrogonai.hosted.features`
before starting a session. A client that handles actions and corrections
should require `structuredHistory`, `exportHistory`, `trackCorrections` and
`reconcileTools`. Ordinary ACP does not provide these guarantees.

| Option | Effect when enabled |
| --- | --- |
| `exportHistory` | Returns a reusable conversation at a complete turn boundary. |
| `trackCorrections` | Requires identified messages and an after-call checkpoint. |
| `reconcileTools` | Tracks dispatch outcomes and stops on uncertain results. |
| `callUsage` | Reports usage for each accepted model response. |
| `maxToolResultBytes` | Sets the live UTF-8 text limit from 1024 through 524288 bytes. Initialization echoes the effective value, which defaults to 65536. |
| `resultPictures` | Selects `beside` or `omitted` on a Messages route. |
| `jsonResponses` | Requests a nonstreaming JSON reply on a Responses route. |
| `responseScope` | Enables explicit storage grants on a JSON Responses route. |

All flags default to false. Omit optional strings to retain native behavior.
Each ACP frame must fit in 8 MiB with JSON escaping and media included.
Use a number or a string of at most 512 JSON-encoded bytes for the prompt ID.
Repeated JSON keys are invalid. A rejected initialization reports the field
or limit without including its contents. Correct it before opening the session.

## Conversation history

Supply `history` in chronological order. An assistant entry can contain
`text`, `toolCalls` or both. Follow it with one tool entry per call in
the same order. IDs must be distinct in a batch. Both ID and name must
match. Historical calls grant no execution rights.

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

With export enabled, read `result._meta.libtrogonai.hosted.history` on
`end_turn` or `max_turn_requests`. The export contains the model input,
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

## Approve a model or tool call

Answer each request using its JSON-RPC ID. By default a checkpoint accepts only
`{"messages":[]}` or `{"messages":["new user input"]}` with nonblank strings
in arrival order. A missing field, an error or a malformed answer cannot
authorize a call. Cancel the turn if the host cannot check for new messages.

| Request | Host responsibility |
| --- | --- |
| `_libtrogonai/before_model_call` | Check `sessionId`, `step` and `call`. Supply pending messages before one model request. |
| `session/request_permission` | Check the session, tool call ID, exact name in `toolCall.title` and arguments in `toolCall.rawInput`. Select the offered `allow_once` option or deny. |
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
A pending correction also suppresses permission requests for the rest of
the batch. It cannot undo an action the host already executed.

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

## Interpret the outcome

The ACP v1 response reports `end_turn`, `max_turn_requests`, `max_tokens`,
`refusal` or `cancelled`. A normal ending alone is no proof of tool success.
Use the host's records for delivered answers and completed actions.
Hosted sessions omit runtime notices and route recovery updates. These
diagnostics can contain provider response bodies. Assistant text and
tool calls remain available to the host.

Read the JSON-RPC error's `data.code` for `CONTEXT_CAPACITY_EXCEEDED`,
`PROVIDER_INVALID_REQUEST`, `PROVIDER_RATE_LIMITED`, `PROVIDER_TIMEOUT`,
`PROVIDER_CONNECTION_FAILED`, `PROVIDER_OUTCOME_UNKNOWN` and the
[other provider failures](protocols.md). Rebuild a shorter history for a
context overflow. Reconcile previous actions and proxy receipts before
retrying a timeout, interrupted stream or unknown outcome.


## Dispatch receipts and usage

With `reconcileTools`, terminal metadata includes `toolBatches` in model
order. Each entry has `toolCallId`, `name` and `outcome`. A call may be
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

Omit `responses` to send full history with storage off. A mismatch fails
before transport. After reconciliation the host can start a fresh process
with authorized history and no parent. Never infer cache savings from a
shorter request.
