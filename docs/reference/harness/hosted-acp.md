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
The host must enforce its own process deadline, budget and network isolation.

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
a reasoning effort. History accepts user and
assistant text in order. Omit the new input from history. Instructions, each
tool description and each serialized input schema have separate 64 KiB limits.
Tool names are unique and at most 64 bytes.

1. Send `session/new` with `{"cwd":"/","mcpServers":[]}`. The root is virtual.
2. Use the returned `sessionId` in `session/prompt`. Send exactly one text block
   in `prompt`. A slash command such as `/compact` is literal input.
3. Answer host requests while the prompt is pending. Send `session/cancel`
   with this session ID to interrupt it. Close stdin after the prompt response.

Session restore, additional prompts, MCP servers, setting changes and other
[general ACP operations](protocols.md) are unavailable in this launch.

## Approve a model or tool call

Answer each request using its JSON-RPC ID. A checkpoint accepts only
`{"messages":[]}` or `{"messages":["new user input"]}` with nonblank strings
in arrival order. A missing field, an error or a malformed answer cannot
authorize a call. Cancel the turn if the host cannot check for new messages.

| Request | Host responsibility |
| --- | --- |
| `_libtrogonai/before_model_call` | Check `sessionId`, `step` and `call`. Supply pending messages before one model request. |
| `session/request_permission` | Check the session, tool call ID, exact name in `toolCall.title` and arguments in `toolCall.rawInput`. Select the offered `allow_once` option or deny. |
| `_libtrogonai/before_tool_call` | Compare `sessionId`, `toolCallId`, `name` and `input` with the approval. The ordered `batch` lists every call ID and name in this response. Returning messages blocks this call and the remaining calls until the next model step. |
| `_libtrogonai/tool_call` | Match the same four fields again. Enforce authorization, unread-message checks and idempotency at the business operation. Return its actual outcome. |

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
64 KiB UTF-8 limit. Exceeding it produces a tool error even if the host
sets `terminal: true`. Image and frame limits apply separately.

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
