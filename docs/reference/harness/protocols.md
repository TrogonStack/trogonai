# Supported ACP and MCP capabilities

Reference for the two protocols trogonai speaks over a wire: what trogonai advertises,
what it does with what the other side advertises, and which protocol revisions
it will negotiate. This is the contract. A capability that is not named here is
not supported, and an unsupported capability is refused rather than stubbed.

For one host-controlled turn, use [hosted ACP](hosted-acp.md). Its launcher restricts the session, tools and model route before reading standard input.

## ACP: trogonai is the agent

trogonai settles connections on ACP protocol version `1` or `2`. Negotiation
answers with the newest revision trogonai serves at or below the one offered,
so a client that offers `1` is answered with `1`, and a client that offers `2`
or any later revision is answered with `2`. A client that cannot use the
answer is expected to close the connection.

An offer of `0` is below every revision trogonai serves, and `initialize` is
refused with `-32022` (`Unsupported protocol version`), whose `data` names the
revision offered and the ones served: `{"requested":0,"supported":[1,2]}`.
Earlier releases answered that offer with `1` instead.

Version `2` requires every agent to list, resume and close sessions. A
connection served by an arm that cannot do all three is answered with `1`,
whatever the client offered. Earlier releases read a version `2` offer in the
version `2` shape but always answered `1`.

Once a connection settles on version `2`, its requests are read as version `2`
writes them, and three are stricter than their version `1` counterparts:

| Request | Version `2` reading |
| --- | --- |
| `session/set_config_option` | `type` is required. Every option trogonai offers is a list of choices, so only `type: "id"` is accepted; `boolean` and any other type are invalid params. |
| `mcpServers` on `session/new` and `session/resume` | Every entry names its `type`, `stdio` or `http`. `sse` is not a version `2` transport and is refused. An empty `args`, `env` or `headers` may be left out. |
| `session/prompt` | At least one content block is required, and a block of a type trogonai did not advertise, such as `audio`, refuses the prompt rather than being skipped. |

A version `2` prompt is followed differently from a version `1` one. Version
`1` holds `session/prompt` open and answers it with the stop reason when the
turn ends. Version `2` answers it with `{"messageId": ...}` once the message
is accepted, echoes the message as a `user_message_chunk` under that id, and
reports the rest as `state_update`s:

| State | When |
| --- | --- |
| `running` | The message was accepted and the turn is working. |
| `requires_action` | The turn waits on the person: a permission question or an elicitation is open. `running` follows once the answer arrives, unless the turn was cancelled. |
| `idle` | The turn ended, with its `stopReason`. A failure after the message was accepted is `idle` with `stopReason: "error"` and the error, never an error response. Provider usage rides in `_meta` under `trogonai/usage`. |

A prompt refused before its message is accepted, such as one with no content
blocks, is still an error response, and its message is never echoed.

A version `2` prompt sent while a turn is running is held rather than refused:
it stays unanswered until the running turn has reported `idle`, then starts,
and is answered when its own message is accepted. Held prompts start in the
order they arrived. A version `1` client sending a second prompt is still
refused with `Prompt already in progress`.

`session/cancel` on a version `2` connection answers every held prompt with
`-32800` (`Request cancelled`) and sends `$/cancel_request` for each question
still waiting on the client, such as an open permission request. The running
turn then ends `idle` with `stopReason: "cancelled"`. `session/close` does the
same before it closes the session. A `$/cancel_request` naming a held prompt
drops just that prompt, answering it `-32800`.

A version `2` prompt may carry `idempotencyKey`, an opaque string of 1 to 255
characters scoped to its session; any other value is invalid params. A retry
with a key whose message was accepted is answered with the same `messageId`,
without a second turn, whether that turn is still running or has ended. A key
reused for a different prompt is invalid params. A prompt refused before its
message was accepted records nothing, so its key can be sent again. Version
`1` names an operation with `_meta.trogonai.operationId` instead, unchanged.

A named prompt is stored with its turn, so a retry is recognized after the
agent restarts and the session is loaded or resumed, for the last 64 operations
in its history. A retry of a finished turn is answered as the first attempt was.
A turn cut off before it ended, such as by a kill, depends on the version: a
version `2` retry is answered with the same `messageId` and runs nothing, and a
version `1` retry continues the saved turn, as `continueRecovery` does, without
running an interrupted tool again. Once a new prompt has given the cut-off turn
up, a version `1` retry of it is answered `cancelled`. A prompt cut off before
its turn's first checkpoint, and a `/compact` prompt, are not stored, so a retry
runs. A journaled session keeps its own record of its inputs, and a fork does
not inherit operations.

A version `2` turn keeps the id its message was accepted under in the session's
stored history, as an optional `message_id` beside the turn's text and images,
and a replay of that turn names the message the same way. A turn no version `2`
client sent, and every turn stored before ids were kept, is stored without the
member, byte for byte as before, and is replayed under a fresh id.

Version `2` has no `session/load`; a version `2` client calling it is answered
as an unknown method. `session/resume` takes its place:

| `replayFrom` | What happens |
| --- | --- |
| Omitted or `null` | The session is made active again without replaying anything, as a version `1` resume does. |
| `{"type": "start"}` | The session's history is replayed, as a version `1` load does, followed by one `replay_complete`. |
| Anything else | Invalid params: no other cursor is supported. |

Either way, the session's current `state_update` (`idle`, since restoring ends
any turn that was running) is sent after any replay and before the response.

### What trogonai advertises

The `initialize` result carries `agentInfo` (`name` and `title` both `trogonai`,
`version` the running binary's version), an empty `authMethods`, and these
`agentCapabilities`:

| Agent capability | Value | Meaning |
| --- | --- | --- |
| `loadSession` | `true` | A stored session can be reopened by id. |
| `promptCapabilities.image` | `true` | Image content may be sent in a prompt. How the model comes to see it depends on the model the turn runs on; see below. |
| `promptCapabilities.audio` | `false` | Audio prompt content is not supported. |
| `promptCapabilities.embeddedContext` | `true` | Resource content may be embedded directly in a prompt. |
| `mcpCapabilities.http` | `true` | trogonai will attach to an MCP server the client names, over streamable HTTP. |
| `mcpCapabilities.sse` | `true` | The same over the legacy server-sent-events transport. |
| `sessionCapabilities.list` | `{}` | Sessions can be listed. |
| `sessionCapabilities.resume` | `{}` | A listed session can be resumed. |
| `sessionCapabilities.close` | `{}` | An open session can be closed. |

The session entries are stated by whichever session implementation serves the
connection, so a method is advertised only where it answers. Both the native
sessions and the sessions served by the embeddable component answer all four.
A component session resumed by a version `1` client is made active again
without its history being replayed, as a native one is.

`sessionCapabilities.delete`, `sessionCapabilities.additionalDirectories`,
`sessionCapabilities.systemPrompt` and `auth.logout` are not advertised, and
`session/delete`, `logout` and `authenticate` are refused as not found.

`authMethods` is empty because trogonai resolves its own provider credentials from
its own configuration. There is nothing for a client to authenticate on trogonai's
behalf.

`promptCapabilities.image` is `true` on every connection. It is advertised
once, before any session exists, and a session can change its model afterwards,
so it cannot answer for one model. An image block is always accepted; what the
model is shown is decided for each turn:

| The turn's model | What the model is shown |
| --- | --- |
| Reads images natively | The image itself, in the request. |
| Not confirmed to read images, and the Vision tool is registered | The image's id, with a request to call Vision, which looks at the image and describes it. |
| Not confirmed to read images, and no Vision tool | The image's id only. The model knows an image was attached and cannot look at it. |

### What a prompt may carry

| Content block | Read as |
| --- | --- |
| `text` | The message. |
| `resource_link` | A named resource, without its content. The model is told the URI and the link's `description`, and a link to a local file makes that file a target of the turn. Every ACP v1 agent accepts these; no capability gates them. |
| `resource` | An embedded resource: the same, with its `text` included. |
| `image` | An image. What the model is shown depends on the turn's model, as above. |

A block of any other type, including `audio`, is skipped.

### What trogonai reads from the client

Every client capability defaults to unsupported. A missing or malformed
`clientCapabilities` is not an error: it leaves every entry at that default,
which is the same state a client that sent none produces.

| Client capability | Effect when advertised |
| --- | --- |
| `fs.readTextFile` | Recorded, and not acted on: trogonai reads files itself and never sends `fs/read_text_file`. |
| `fs.writeTextFile` | Recorded, and not acted on: trogonai writes files itself and never sends `fs/write_text_file`. |
| `terminal` | Recorded, and not acted on: trogonai runs commands itself and never sends a `terminal/*` request. |
| `session.notices` | A context notice is sent as a `notice` session update. Without it the same text is delivered in the conversation instead. |
| `elicitation` | trogonai forwards an MCP server's question to the client as an elicitation. Form and URL modes are advertised separately and honored separately. |
| `_meta.libtrogonai.tools` | Host tools the client offers. They replace the session's tool catalog rather than joining it: a turn on such a connection offers only these tools, without the native shell, file, MCP or subagent tools, because a client that brings its own tools defines the whole set. Read only when the libtrogonai extension is enabled for the connection, which `trogonai-agent acp` and the core component always do and an embedder opts into with `ServerState::with_libtrogonai_capabilities`, and it must be an array or `initialize` is refused. |
| `_meta.libtrogonai.instructions` | Extra system instructions from the client, capped at 64 KiB. A longer value refuses `initialize` rather than being truncated. |

Send the `libtrogonai` capabilities under `_meta` (`clientCapabilities._meta`
in version 1, `capabilities._meta` in version 2). ACP's
[extensibility rules](https://agentclientprotocol.com/protocol/extensibility)
put custom data there and forbid custom fields at the root of a spec type,
and clients and bridges built on the typed ACP SDK schemas drop any other
unknown member. The older top-level `libtrogonai` is still read. When both
are sent, the one under `_meta` wins and the two are not merged.

`protocolVersion` is the only required member of `initialize`. It must be an
integer in a `u16`'s range; anything else is invalid params.

### Session updates trogonai sends

`session/update` carries `agent_message_chunk`, `agent_thought_chunk`,
`user_message_chunk`, `tool_call`, `tool_call_update`,
`available_commands_update`, `session_info_update` and `usage_update`, and
`notice` for a client that advertised `session.notices`.

Every `agent_message_chunk` and `agent_thought_chunk` names the message it
belongs to in `messageId`, in both versions, so a client can join the chunks
back into one message. The chunks of one answer share an id, and so do the
chunks of one thought. A new id starts with a new message: a turn, a tool
call announced, a switch between the model's text and the runtime's own, or a
thought that resumes after text. A thought does not split the answer around
it.

Three protocol updates are never sent, each for a reason:

| Update | Why it is not sent |
| --- | --- |
| `plan`, `plan_update`, `plan_removed` | They report a task list the model wrote. trogonai has no planning tool, so there is no plan to report. The protocol makes plans optional. |
| `current_mode_update` | It announces a mode change the agent made on its own. trogonai changes mode only when the client asks. |
| `config_option_update` | The same, for configuration options. |

### Session modes

The mode is offered through both `modes` and the `mode` entry of
`configOptions`, as the protocol asks during its move from the first to the
second. Both read one session setting, so a change made with `session/set_mode`
or with `session/set_config_option` is what the other reports. Neither change
is announced with a notification: the client that asked already has the answer.

### Why a prompt stopped

The `session/prompt` result's `stopReason` is one of the five ACP v1 values.

| `stopReason` | When |
| --- | --- |
| `end_turn` | The model finished its answer. |
| `max_tokens` | The model reached its output limit or the turn exhausted its token budget. |
| `max_turn_requests` | The turn used every model step it was allowed. |
| `refusal` | The model declined, a content filter stopped the response, or the turn stopped without a more specific reason. |
| `cancelled` | The client cancelled the turn. |

A provider failure returns a JSON-RPC error with `error.data.code` set to
`PROVIDER_HTTP_ERROR`, `PROVIDER_ERROR`, `PROVIDER_STREAM_INTERRUPTED`,
`PROVIDER_OUTCOME_UNKNOWN` or `PROVIDER_RECOVERY_STALLED`. A content filter
ends the turn without a retry. Before retrying an unknown outcome, check
the provider's record of the request.

### Extension data

ACP v1 forbids a custom member at the root of a type the protocol defines, so
everything trogonai adds rides in that type's `_meta.trogonai` object. A client
that does not know a key ignores it.

| Where | `_meta.trogonai` key | Carries |
| --- | --- | --- |
| `session/prompt` result | `usage` | The provider's token counts for the turn: `inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens`, `reasoningTokens`. A count the provider did not report is omitted. The whole key is absent when no usage was reported. |
| `tool_call` update | `toolCall` | `internal`, `mcp.server` and `mcp.tool` for a call dispatched to an MCP server, and `parentToolCallId` for a call a child session made. |
| `session/request_permission` request's `toolCall` | `toolCall` | `parentToolCallId`, when a child session is the one asking. |
| `tool_call_update` update | `commandResult` | The structured record of a command that ran. |
| `session_info_update` update | `modelResponseRecovery` | Where the turn stands with its provider route, or `null` to clear it. |

### Extension methods

ACP reserves method names that start with `_` for extensions, and the ACP SDKs
route only those to an agent, so a client built on one sends the `_` names.
Each is also accepted under its older name without the `_`, for hosts that
already send it.

| Method | Older name |
| --- | --- |
| `_libtrogonai/checkpoint` | `libtrogonai/checkpoint` |
| `_libtrogonai/restore` | `libtrogonai/restore` |
| `_libtrogonai/steer` | `libtrogonai/steer` |
| `_libtrogonai/fork` | `libtrogonai/fork` |
| `_libtrogonai/new` | `libtrogonai/new` |
| `_libtrogonai/wake` | none; see [Prompt hooks](#prompt-hooks) |

A session saved to disk saves a steer before answering it `queued`, so one that
arrives while a tool runs outlives the agent process: whoever loads the session
next continues with it, or shows it to the model as part of the interrupted
turn. A steer whose save fails is refused with `-32021` and is not queued, and
what the failed save left behind is undone, so it can be sent again.

Steers are saved with the running turn, which is first saved just before its
first model call. A steer that arrives earlier, or joins a turn too large to
save, is answered `queued` from memory, and is lost if the agent process ends
before the turn is next saved.

trogonai sends two extension methods of its own, the `_libtrogonai/hook`
notification and the `_libtrogonai/tool_call` request, on every protocol
version, so that a client built on an ACP SDK receives them at all. Earlier
releases sent a version `1` connection the names without the `_`, which such a
client answers `-32601` Method not found.

A method trogonai does not have is answered `-32601` Method not found, whether
or not a turn is running. A `session/prompt` whose `sessionId` is not the
connection's active session is refused with invalid params, `Session is not
active`, rather than run in the active session.

### Tool calls a child session makes

A child session's tool calls are not streamed to the client. Its progress is
reported as `tool_call_update` content on the `subagent` call that delegated to
it. The one exception is a child call that needs approval: it is announced as a
`tool_call` in the root session and asked about with
`session/request_permission`, like any other call.

Both of those frames name the delegating `subagent` call as
`_meta.trogonai.toolCall.parentToolCallId`, on the update and on the request's
`toolCall`. A call the root turn made itself carries no such member, so a
client can file a child's question under the call that caused it without
matching on titles.

### Session journal in NATS

`trogonai-agent acp` can also keep each new session's journal in a NATS
JetStream stream, besides the session's local files, so another process can
read the session from there. It is off unless the agent starts with:

| Variable | Meaning |
| --- | --- |
| `TROGONAI_AGENT_JOURNAL` | `nats` turns the journal on. Any other value fails the launch. |
| `TROGONAI_AGENT_JOURNAL_STREAM` | The stream. Default `TROGONAI_AGENT_JOURNALS`. |
| `TROGONAI_AGENT_JOURNAL_SUBJECTS` | The stream's subject prefix. Default `trogonai.agent.journals`. |

The connection uses the standard `NATS_*` settings (`NATS_URL`, `NATS_CREDS`,
`NATS_NKEY`, `NATS_USER` and `NATS_PASSWORD`, `NATS_TOKEN`, `NATS_JWT`, and the
TLS files), read as the `nats` CLI reads them, with TLS on unless
`NATS_TLS_DISABLED` is set. The opt-in is a separate variable because whatever
starts the agent may carry `NATS_URL` for its own use. A server that cannot be
reached within 5 seconds, or a stream that does not bind `{prefix}.>`, fails the
launch. A stream that does not exist yet is created with one replica; provision
it ahead of time for more.

The Board ACP worker relies on this journal to take over a task whose worker
was lost mid-turn. It records each task's session on Board, and the worker that
claims the task next loads that session and sends the same prompt with the same
`_meta.trogonai.operationId`. The agent then finishes the cut-off turn without
running a finished tool call again, so a tool server sees the same idempotency
key for the same action. A worker that loses its claim cancels its turn only
when the task ended or was blocked, since a cancel would stop the turn the next
claim resumes; while that turn still runs,
the agent answers the new prompt with -32020 and the worker sends it again.
Start the agent behind `acp-host` with
`TROGONAI_AGENT_JOURNAL=nats` so any agent process can load the session. When
`session/load` fails, the worker starts the task over in a new session. Tasks
run in a sandbox always start over, because each claim gets a new sandbox.

Each session's journal is named by its session id. Its records sit on
`{prefix}.{hex(session id)}.e` (events), `.s` (checkpoints) and `.a` (worker
authority), and its blobs on `{prefix}.{hex(session id)}.b.{digest}`. Every turn
is recorded as it runs. A session whose journal cannot be opened is not started:
`session/new` answers with an internal error.

Only new sessions keep a journal so far: a session made active again with
`session/load` or `session/resume` keeps its local files only. Restoring a
journal stream follows [ADR#0059](../../adr/0059-session-stream-incarnation-fencing.md):
restore into a new stream and subject prefix, and seal the old stream.

### Observer hooks

A host opts in per session with `_meta.trogonai.hooks` on `session/new`,
`session/load` or `session/resume`, optionally with `captureContent: true`.
The response confirms it under `_meta.trogonai.hooks.version`. Omitting the option
turns hooks off, including when the active session is reloaded. A malformed
option is invalid params.

An opted-in host receives `_libtrogonai/hook` notifications, each carrying
`version`, a per-session `seq`, `sessionId`, `turnId` and a `type` such as
`tool.start`, `tool.end`, `wait.start`, `step`, `usage` or `turn.end`. They
only report: the host cannot change a turn through them, and a failed delivery
never fails the turn. Tool arguments, results and error text are included only with
`captureContent`, and each is cut to 64 KiB with `truncated: true`.

### Prompt hooks

A host can have a session pull context from one of its own MCP tools at fixed
points of a turn, with `_meta.trogonai.promptHooks` on `session/new`,
`session/load` or `session/resume`. A load or resume without the option keeps
the hooks the session already runs with. A malformed option is invalid
params, named by the member at fault. Prompt hooks run in native sessions with
their own MCP runtime.

```json
{"promptHooks": {"hooks": [{
  "server": "peer",
  "tool": "peer_prompt_hook",
  "points": ["turn_start", "tool_result", "stop", "wake"],
  "arguments": {"session_id": "${session_id}", "prompt_id": "${prompt_id}",
                "hook_event_name": "UserPromptSubmit"},
  "timeoutMs": 2500
}]}}
```

| Member | Meaning |
| --- | --- |
| `server` | The `mcpServers[].name` the tool belongs to. |
| `tool` | The tool's own name on that server. |
| `points` | When the host calls it; at least one of the points below. |
| `arguments` | The tool arguments. A `${name}` inside a string value is replaced by `session_id` (the ACP session), `turn_id` (empty on a wake), `prompt_id` (unique to each call in the session) or `hook_point`. Any other name is refused. |
| `timeoutMs` | 1 to 30000, default 2500. A call still running then counts as empty. |
| `contextPointer` | Optional JSON pointer to the context in the result document. |
| `dedupePointer` | Optional JSON pointer to an identity for de-duplication. |

A session takes up to eight hooks; hooks sharing a point run in order.
`promptHooks.wakeEveryMs`, 250 to 3600000 and absent by default, has the
host run the `wake` hooks by itself that often while the session is idle; it
needs at least one hook at the `wake` point.

| Point | Called |
| --- | --- |
| `turn_start` | Before a turn's first model call. |
| `tool_result` | Before every later model call of the turn: after tool results, or after a continuation. |
| `stop` | After the model's final answer, before the turn closes. Context found here continues the turn, at most once per turn. |
| `wake` | When the client sends `_libtrogonai/wake`, and every `wakeEveryMs` while the session is idle. |

The result document is the tool result's `structuredContent`, or else its
text content parsed as JSON. With `contextPointer`, the context is the value at
that pointer: a string as it is, any other value as compact JSON. Without one,
a document carrying the Claude Code hook output member
`hookSpecificOutput.additionalContext` yields that string, and any other
result yields its whole text. Blank context, an error result, a failed call
and a timeout all inject nothing; they are traced under the `prompt_hooks`
scope and the turn carries on. Context is cut to 64 KiB.

Each hook remembers what it delivered, by the value at `dedupePointer` when
the result has one and by the context text otherwise, and injects the same
identity once per session. A tool that keeps returning a batch until the
model acknowledges it, as `peer_prompt_hook` does, is therefore shown that
batch once; acknowledgement stays the tool's own business, and the host
records none.

New context is queued as steering, in a `<hook_context>` span that tells the
model it is information from outside the conversation rather than the user
speaking. It joins the turn at the next model call and never interrupts a
reply in progress. A hook tool is the host's to call: it is left out of tool
search, schemas and the directory, and a model call to it is answered as an
unknown tool.

`_libtrogonai/wake` takes `sessionId` and runs the session's `wake` hooks.
ACP lets only the client start a turn, so the answer says whether to:
`pending` means context is held for the session's next turn and a
`session/prompt` delivers it; `empty` means nothing new; `running` means a
turn is under way and its own boundaries pull new context, so a client that
still sees work waiting asks again when the turn ends. A session without a
`wake` hook is refused with invalid request.

With `wakeEveryMs`, the host notices arrivals itself. Each idle round runs
the `wake` hooks and holds what they find, exactly as a wake does, and when
a hook returned context it had not delivered before, the host sends the
client one `_libtrogonai/context_pending` notification with the
`sessionId`. The client answers it with a `session/prompt`, which delivers
the held context. The same context returned again, an empty result and a
failed call send nothing, so one arrival is one notification, and a hook
whose results carry only deliveries never wakes the session for anything
else. A request that arrives while a round runs waits for it, at most the
hooks' `timeoutMs`. No round runs while a turn does; its own boundaries pull
context.

### Task contracts

A client holds a session to a task contract with `_meta.trogonai.contract` on
`session/new`, `session/load` or `session/resume`. The value is the same
document `ask --contract` reads; see
[Task contracts](/reference/harness/headless-output#task-contracts). The session's first
prompt after the request decides what it is held to, by the rules `ask`
follows on resume: a recorded contract is restored with its baseline and spent
claims, one that only tightens it is applied on top, a new `id` replaces it,
and one that would loosen it fails the prompt with `ContractConflict`. The
contract is recorded in the session log before and after every turn, so a
later `session/load` without the option stays held to it.

A malformed contract is invalid params, and so is any contract on a host with
no contract checker; neither opens a session. A prompt whose contract cannot
be started fails with an internal error whose message begins with
`ContractConflict`, `ContractCheckerUnavailable` or `ContractBaselineFailed`.

### Typed error data

Some failed answers carry an `error.data` object whose `code` a client can
branch on without parsing `message`. The `message` text is unchanged by it.

| `data.code` | Error code | When |
| --- | --- | --- |
| `MODEL_UNSUPPORTED_EFFORT`, `MODEL_UNSUPPORTED_FAST`, `MODEL_UNSUPPORTED_ULTRAFAST` | `-32602` | The selected model does not offer that setting. `data` also names the `model` and `capability`. |
| `SESSION_STORE_UNAVAILABLE` | `-32603` | The component's `session/new` could not save the new session because no session store is available: the host granted none (the wasmtime host's default-deny mode), or the store did not answer. |
| `SESSION_TOO_LARGE`, `SESSION_REVISION_CONFLICT`, `SESSION_STORE_MALFORMED` | `-32603` | The component's `session/new` save was refused for that reason. |

The session-store entries also carry a human-readable `reason`.

## Model providers: trogonai is the client

Besides its built-in routes, trogonai sends turns to any provider declared
under `providers` in the profile's `settings.json`. Each provider names one
wire protocol. The keys are listed in the
[settings format](/reference/harness/formats#configured-providers).

| `protocol` | Request | Authentication |
| --- | --- | --- |
| `openai-chat-completions` | `POST {base_url}/chat/completions`, streamed | none, or `Authorization: Bearer` |
| `anthropic-messages` | `POST {base_url}/messages`, streamed | `x-api-key`, `Authorization: Bearer`, or none |
| `openai-responses` | `POST {base_url}/responses`, streamed | none, or `Authorization: Bearer` |

A credential is never written in settings. A provider names the environment
variable to read at send time.

Every request to a configured provider carries `User-Agent: trogonai/<version>`.
A provider whose definition names a `session_header` is also sent the
conversation's session id in that header on each turn, so a router can keep
one conversation on one upstream and reuse its prompt cache. Subagents and
context compaction send the id of the conversation they run in. Model lists and
permission reviews run outside a turn and carry no session id.

Four providers are built in, and `trogonai-agent provider <id>` selects any of
them with nothing declared:

- `anthropic` reads its key from `ANTHROPIC_API_KEY` and is an ordinary
  `anthropic-messages` provider.
- `openrouter` reads its key from `OPENROUTER_API_KEY` and is an ordinary
  `openai-chat-completions` provider.
- `opencode` (pay-as-you-go) and `opencode-go` (the Go subscription) read
  their key from `OPENCODE_API_KEY`. They are `openai-chat-completions`
  providers that list their models and send the conversation in
  `x-opencode-session`. OpenCode translates that API to every model it serves,
  including its Claude, GPT and Gemini models. Neither has a default model, so
  select one with `trogonai-agent provider opencode-go <model>`.

`trogonai-agent provider <id> <model>` checks a named model against any
provider that lists its models, using the provider's own key. A model the
listing does not name is refused and nothing is saved. When the provider has no
listing, no key yet, or cannot be reached, the model is saved with a warning
that it was not checked. OpenCode's
  free models answer only OpenCode's own client and refuse this one.

Everything below applies to all of them, and declaring any of these ids
replaces it.

### Credentials

A provider whose `auth` names an environment variable takes its credential
from that variable. When the variable is unset, it uses the key saved for it
with `trogonai-agent setup <provider>`. The variable wins, so one shell can
override a saved key. A saved key is kept under the provider's own name: it is
never the AI Gateway key, and one provider's key is never used for another.
`TROGONAI_AGENT_DISABLE_KEYCHAIN` turns saved keys off.

### Certificate authorities

Requests to a provider verify its certificate against the public roots bundled
into the binary. `TROGONAI_AGENT_EXTRA_CA_FILE`, or `SSL_CERT_FILE` when that is
unset, names a PEM file of extra roots trusted alongside them. See
[Trust an extra certificate authority](/how-to/harness/trust-an-extra-ca).

### Switching provider in an ACP session

The ACP `provider` option offers every provider the settings declare, and the
built-in ones, beside the gateway. Selecting one moves the open session onto
it: the provider's own credential is resolved as above, a provider that lists
its models is asked what it serves, and the session takes the model the
settings save for that provider, or else the provider's default model. The
answer carries the options as they now stand, so the model option lists the new
provider's models.

A provider with no credential is refused, and so is one with neither a saved
model nor a default. The switch never picks whichever model a provider lists
first, which could be one it bills for or one that refuses this client.
Choose a model first with `trogonai-agent provider <id> <model>`. A refused
switch leaves the session on the provider and model it had. A switch is written to
the session, so loading or resuming it later returns to that provider; see
"A session's provider" in the formats reference. The switch is not
available where an embedding host supplies the model stream itself, or in the
Wasm build.

### Model lists

`trogonai-agent models` asks an `anthropic-messages` provider what it serves
with `GET {base_url}/models`, following the listing's pages. Each model's
context window, output limit, vision support, effort levels and thinking mode
come from the listing.

An `openai-chat-completions` or `openai-responses` provider is asked only
when its definition sets `list_models`. It sends one `GET {base_url}/models` with its bearer key and
reads the OpenAI listing, `{"data": [{"id": ...}]}`. When an entry also has
them, its `name` becomes the display name, `limit.input` (else
`limit.context`) the context window, `limit.output` the output limit,
`capabilities.tools.supported` tool support, and an `image/*` entry in
`modalities.input` vision support. An entry whose `type` is present and is not
`chat`, such as an embedding model, is left out. A model the provider's `model_metadata` describes keeps
that description, and a described model the listing omits is still offered.

A provider that needs a credential and has none is not asked. If the listing
cannot be fetched, the command says why and lists what the provider declares.
An `openai-chat-completions` or `openai-responses` provider without
`list_models` lists only what it declares.

### Usage, plan limits and credits

A configured provider reports no usage through AI Gateway, so `/usage` and
`trogonai-agent usage` show the completions trogonai recorded locally for it.
When a turn's final usage chunk carries a `cost` number, as OpenRouter's and
OpenCode's do, that amount is what the provider charged and is recorded as the
completion's spend. A provider that reports no `cost` shows spend as `-`. The
charge is kept only in that local record: a session's reply receipts keep their
token counts and nothing else.

A provider whose definition sets `plan_usage` also has its plan limits read
when the view opens, with its own key and without following a redirect. For
OpenCode Go these are the 5-hour, weekly and monthly meters, each with the
share used and when it resets. They are drawn above the local record, and
`--json` reports them as `plan_limits`, with `plan_limits_failure` naming why
they could not be read.

In the interactive terminal the same limits are also read in the background
after a turn finishes, at most once every two minutes. A window at 80% or more
gets a warning in the transcript with when it resets, and a window the
provider reports as rate-limited gets a warning that turns will be refused
until it resets. Each warning is shown once per window period; a failed read
shows nothing. `ask` and ACP do not read the limits after turns.

`/statusline plan`, or `status_line.plan: true` in settings, adds the fullest
window from the last read to the terminal's status line, after context usage:
`Go 5h 30%, resets in 2h 13m`, or `Go weekly limit reached, resets in 3d 4h`. A
reached window is shown before any share. The setting is off by default; the
segment appears once a turn's read has come back, and disappears when the
provider has no plan.

`/credits` and `trogonai-agent credits` report an AI Gateway balance. For a
configured provider they answer that credits are unavailable, and the
provider's key is never sent to the gateway.

### A model the definition does not describe

A turn takes a model's context window, output limit, vision support, effort
levels and thinking mode from the provider's definition. When the definition
says nothing about the selected model, an `anthropic-messages` provider is
asked to describe it with `GET {base_url}/models/{id}` before the turn runs,
and the answer is used as that model's description.

- A model the definition describes is never asked about. That covers every
  model of the built-in `anthropic` provider and every row under
  `model_metadata`, which always outranks what the provider says.
- The provider is asked once per model for the life of the process, whatever
  it answered.
- The answer is held in memory. It is not written to settings.
- A provider that needs a credential and has none is not asked.
- An ACP session also asks for the provider's whole list once, when it
  opens, so its model option can offer every model the provider serves. The
  selected model is then asked about on its own only if the list left it out.
- A model is shown under the name the provider gives it. The built-in
  models carry names of their own, and a model described in settings takes
  the provider's name while keeping everything else the settings say.
- A turn never fails over this. If the provider does not know the model,
  refuses, or does not answer within a few seconds, the model runs with
  default limits: no known context window, `max_tokens` 32768 and no effort.
  An `anthropic-messages` provider still places its
  [prompt cache breakpoints](#anthropic-messages).

### Anthropic Messages

Every request carries `anthropic-version`. It is `2026-10-21` unless the
provider sets `anthropic_version`, which exists for proxies and cloud
deployments that accept only an older version.

| Concern | Behavior |
| --- | --- |
| System instructions | Sent as `system` text blocks, in order. |
| Message order | Adjacent messages of one role are merged. All tool results for one assistant turn go in a single user message, ahead of any text. A request that would not start and end with a user message is refused before it is sent. |
| Tools | Sent as `name`, `description` and `input_schema`. A name outside `[A-Za-z0-9_-]` is refused before anything is sent. |
| Tool choice | `none` is sent as `{"type": "none"}` with the tool list kept. A required or named call is asked for with `auto` and enforced when the answer arrives, because current models refuse a forced choice. |
| Output limit | `max_tokens` is the request's own limit, else the model's `max_output_tokens`, else 64000. |
| Thinking | `{"type": "adaptive", "display": "summarized"}`, unless the model's metadata sets `"thinking": "omitted"`. A thinking budget, disabled thinking and sampling parameters are never sent. |
| Effort | A selected reasoning effort is sent as `output_config.effort`. A model offers the levels its metadata lists under `reasoning_efforts`, and a model with none is sent no effort. |
| Prompt caching | The last `system` block and the last tool are marked as cache breakpoints, and a top-level `cache_control` asks for one on the conversation tail. All three carry the provider's `cache_ttl`: no `ttl` for `5m`, `"ttl": "1h"` for `1h`. They are placed for every model, whether or not the definition describes it. |
| Images | Sent as base64 `image` blocks. A tool result's images go inside that result, and are left out of a failed result. |
| Unsupported | Fast mode, a service tier, provider routing and a structured response format are refused before anything is sent. |

#### Keeping the cache warm

The five-minute cache entry lives from the start of the request that last
wrote or read it. With `"prompt_cache_keepalive": true` in settings, an ACP
session on an `anthropic-messages` provider with the five-minute `cache_ttl`
re-sends its last request 30 seconds before the entry would expire, while the
session is idle. The re-send carries the turn's final reply, so it reads the
same prefix the next turn starts with. It asks for one output token, because
the API refuses `max_tokens: 0` on a streamed request, and the reply is
dropped.

Each re-send bills a cache read of the conversation, 0.05 times the input
price on Claude Opus 5.5, where an expired entry costs a 1.25 times write on
the next turn. Re-sends stop:

- when the next prompt arrives, a `/compact` starts, or the session closes,
- after 60 minutes of idle time,
- after a re-send that read nothing from the cache, since it paid for a full
  write and the prefix may no longer match,
- after a re-send that failed.

Their usage is added to the session's when they stop. The setting is off by
default, and it does nothing on the hosted gateway, on other protocols, or
with `"cache_ttl": "1h"`.

#### Saved thinking

A settled turn saves its `thinking` and `redacted_thinking` blocks with their
signatures, and later requests send them back unchanged. Three rules follow
from how the API verifies them:

- A block is saved only once its signature has arrived. A turn cut off
  mid-thought saves none.
- What is sent back is an unbroken run. If a turn's saved blocks are gone,
  thinking from every turn before it is left out.
- The API signs a block against everything before it, and trogonai edits
  history when it compacts or drops tool calls. By default a request sends
  the `thinking-binding-controls-2026-08-01` beta and asks the API to drop
  blocks it can no longer verify. A provider behind a proxy that refuses beta
  headers sets `"thinking_binding": "off"`.

If the API still refuses a request over a thinking block, the request is sent
once more with no saved thinking. A second refusal is reported.

#### Stops and failures

| The API says | The turn |
| --- | --- |
| `end_turn`, `stop_sequence` | Completes. |
| `tool_use` | Completes with its tool calls. |
| `max_tokens` | Completes as length-limited. |
| `refusal` | Ends with a message naming the refusal category. It is not retried and no fallback model is requested. |
| `model_context_window_exceeded` | Fails as a context overflow, which the turn loop answers by compacting. |
| An `error` event inside the stream | Fails with that error. An overload reported this way is retryable. |
| The stream closes before `message_stop` | Fails as incomplete. |
| HTTP 529 | Fails as provider overload. |
| HTTP 402, or a low-balance message | Fails as exhausted quota. |

A stream that breaks after the API reported usage, as `message_start` does,
keeps that usage so its tokens are counted. A server-side `error` event then
ends the turn as a provider failure, still retried, and a stream that closes
before `message_stop` ends it as interrupted. Either carries no tool calls
and saves no thinking. A rejected request, a refused credential or a rate
limit reported inside the stream still fails with that error.

`ping` events, event types added later, and a `[DONE]` line appended by a
gateway are ignored.

### OpenAI Chat Completions

#### System messages

A request opens with its instructions: the agent's own prompt, then the
context it assembled, such as project rules and the environment. By default
each instruction is its own `system` message, in that order, before the
conversation.

Some servers refuse that. A chat template that allows one system message and
only as the first message, as Qwen's does, answers HTTP 400 with `System
message must be at the beginning.`. A provider whose definition sets
`"system_messages": "single"` is sent the same instructions joined into one
leading `system` message, in the same order and separated by a blank line.
No other message in a request is a system message, so nothing else moves.
When a provider still on `separate` is refused with that message, the error
the turn reports names the setting and the provider to set it on.

The setting does not change which provider a saved session is bound to.

#### Stops and failures

Routers in front of many model hosts report a failure in two ways: as the
response status, or as an `error` object inside a stream whose status was
already 200. Both are classified the same way.

| The API says | The turn |
| --- | --- |
| `stop` | Completes. |
| `tool_calls` | Completes with its tool calls. |
| `length` | Completes as length-limited. |
| `content_filter` | Ends as filtered, like an Anthropic `refusal`: not retried, no fallback model requested, and no tool call from it is run. |
| A chunk carrying `error` with a code it can classify | Fails with `error.message`, classified by `error.code`. A numeric code, or a string of digits, is read as an HTTP status: 400, 401, 403, 413, 429, 500, 502, 503 or 504. `rate_limit_exceeded` reads as 429, `server_error` as 500 and `overloaded` as 503. A throttle or a server-side failure is retryable. |
| A chunk carrying `error` with no such code | Ends the turn as a provider error and is not retried. The diagnostic carries `error.message`, cut to 1024 bytes, with the credential masked. |
| HTTP 429 | Fails as rate limited. The wait is `Retry-After` in seconds when present. Otherwise it is the time left until `X-RateLimit-Reset`, an epoch time in seconds or milliseconds, rounded up to whole seconds. Header names are matched without regard to case. |

A stream that breaks after a chunk reported usage keeps that usage, as for
Anthropic Messages: a server-side failure ends the turn as a provider failure
and a stream that ends before its finish reason and `[DONE]` ends as
interrupted.

A rate limit asking for a wait of up to five minutes is retried, waiting at
most 30 seconds between attempts. One asking for longer is a quota window,
such as a daily cap on a free tier. The turn pauses at once with
`continue_later` and does not spend more of the prompt's requests on
refusals. This applies to every provider, not only this protocol.

A 429 response head also spaces the requests that follow it. See
[request pacing](/reference/harness/formats#request-pacing).

SSE comment lines, such as a router's keep-alive, are ignored.

### OpenAI Responses

For models whose provider takes function tools beside reasoning only on the
Responses API. Every turn sends the whole conversation and asks the provider
to keep nothing.

| Concern | Behavior |
| --- | --- |
| System instructions | Joined, in order and separated by a blank line, into one `developer` message that opens `input`. The top-level `instructions` field is not used: GPT-6.2 and later bill it uncached on every request, outside the cached prompt prefix. |
| Conversation | `input` items: user text, assistant text, `function_call` for each call and `function_call_output` for each result, with a tool result's images beside its text. |
| Tools | Sent as flat `function` tools with `name`, `description`, `parameters` and `"strict": false`. |
| Tool choice | `auto`, `required`, `none` or a named function. `none` keeps the tool list, because history may hold calls to it. |
| Parallel calls | `parallel_tool_calls` is sent only when the turn has a preference. |
| Effort | A selected effort is sent as `reasoning: {"effort": ..., "summary": "auto"}`, under the name the model's `reasoning_efforts` gives it, with `include: ["reasoning.encrypted_content"]`. With no effort selected neither field is sent. |
| Output limit | `max_output_tokens` when the turn has a limit. |
| Storage | `"store": false` on every request. |
| Unsupported | Attached images, fast mode, a service tier, provider routing, prompt cache breakpoints and a structured response format are refused before anything is sent. |

The direct ChatGPT route speaks the same API but also asks for low text
verbosity and a priority tier in fast mode, and sends `minimal` effort as
`low`. A configured provider is sent none of these.

#### Saved reasoning

A settled turn saves each reasoning item that arrived with its encrypted
content, and the next request sends it back ahead of that turn's calls and
text. A reasoning item that came without encrypted content is not saved,
because a provider that stores nothing cannot resolve it later. Reasoning
saved under another provider, under this provider before its binding
changed, or for another model is not sent.

A reasoning item arrives more than once: in `response.output_item.done` and
again in the terminal response's `output`. The copies must agree, or the turn
fails with a reasoning conflict. Some gateways encrypt the item afresh each
time they send it, so the one exception is a pair that carries an id and
differs only in `encrypted_content`: that is one item encrypted twice, and the
terminal copy is the one saved.

#### Stops and failures

| The API says | The turn |
| --- | --- |
| `response.completed` | Completes, with its tool calls if it made any. |
| `response.incomplete` for `max_output_tokens` | Completes as length-limited. |
| `response.incomplete` for `content_filter` | Ends as filtered, like an Anthropic `refusal`: not retried, no fallback model requested, and no tool call from it is run. |
| `response.failed`, or an `error` event | Ends as a provider failure carrying `code: message`, with the credential masked. `server_error` is retryable, `rate_limit_exceeded` reads as a rate limit, and any other code is not retried. |
| The stream closes, or a `[DONE]` line arrives, before a terminal event | Fails as incomplete. |
| HTTP 429 | Fails as rate limited, with the wait from `Retry-After` or `X-RateLimit-Reset`, and spaces later requests as for chat completions. |
| Any other refused status | Classified by status, with the credential masked in the body. |

A `[DONE]` line after the terminal event is ignored.

## MCP: trogonai is the client

### Transports

| Transport | Meaning |
| --- | --- |
| `stdio` | A child process speaking JSON-RPC over its own pipes. This is the default. |
| `http` | A remote endpoint speaking streamable HTTP. |
| `sse` | A remote endpoint speaking the legacy server-sent-events transport. |

### Revisions trogonai negotiates

| Revision | Role |
| --- | --- |
| `2026-07-28` | The modern revision. What trogonai opens with. |
| `2025-11-25` | Legacy. URL elicitation only. |
| `2025-06-18` | Legacy. Form elicitation only, and with no way to name the mode. |
| `2025-03-26` | Legacy. |
| `2024-11-05` | Legacy. The oldest revision trogonai speaks. |

A server that offers none of these refuses with `-32022`, and trogonai reports that
rather than retrying downward forever. `TROGONAI_AGENT_MCP_PROTOCOL_VERSION` pins the
revision trogonai opens with, for diagnosing a server that behaves differently across
revisions.

### What trogonai tells a server about itself

trogonai identifies itself as `{"name":"trogonai","version":<the running binary's
version>}`, and the only capability it ever claims is `elicitation`, and only
when the surface driving the call can actually put a question to someone.

The modern revision carries that in the metadata of every request, under
`io.modelcontextprotocol/protocolVersion`,
`io.modelcontextprotocol/clientInfo`, and
`io.modelcontextprotocol/clientCapabilities`. Modes are named there:
`{"form":{}}`, `{"url":{}}`, or both.

A legacy revision carries it in the `initialize` request's `clientInfo` and
`capabilities` instead, and what can be said there depends on the revision:

- `2025-06-18` has no way to name a mode, so a form-capable surface sends the
  bare `elicitation` object and a URL-only surface sends nothing.
- `2025-11-25` can only name URL consent, so a URL-capable surface sends
  `{"url":{}}` and a form-only surface sends nothing.

trogonai claims no `roots` and no `sampling` on any revision. It does not offer a
server a filesystem root to enumerate, and it will not lend a server its model.

### What trogonai reads from a server

| Server capability | What trogonai does with it |
| --- | --- |
| `tools` | Lists the server's tools, and honors its `listChanged` flag. |
| `resources` | Lists the server's resources, and honors its `listChanged` and `subscribe` flags. |
| `prompts` | Lists the server's prompts, and honors its `listChanged` flag. |
| `completions` | Asks the server to complete prompt and resource arguments. |

Anything else a server announces is ignored. A capability that is present but
is not an object is a malformed handshake, not an absent capability, and the
connection is refused.

### Elicitation, by surface

Every interactive surface answers an elicitation rather than leaving the server
waiting.

| Surface | Form questions | URL consent |
| --- | --- | --- |
| Native TUI | The footer question panel | The host's URL opener |
| `trogonai-agent ask` on a TTY | Read from standard input | The host's URL opener |
| ACP | Sent to the client, when the client advertised that mode | The same |
| Non-interactive | Declined | Declined |

A declined elicitation is a real answer sent back to the server. Nothing waits
on a surface that cannot ask anyone.

A question the asker abandons, because its deadline passed or the turn was
cancelled, is withdrawn from the surface rather than left on it. On the native
TUI that means the panel comes down on the next frame.

## Live checks

The release-binary PTY tests exercise MCP questions against a local MCP server.
`native_protocol_wire` also includes opt-in ACP checks against a live provider.
Live-provider acceptance requires a configured account. Record the verified
build, provider, procedure, expected result, actual result, and limitations with
the acceptance evidence; local server fixtures do not establish that result.
