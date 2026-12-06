# Multi-Channel Agent Routing

How a Telegram chat reaches an AI agent and gets a reply, and why the layer
between them knows nothing about Telegram. "Multi-channel" names the contract of
that middle layer, not a count of channels: Telegram is described here, and
everything between the platform edge and the agent is channel-neutral so a
second channel is a new edge, never a new brain. Discord is that second edge
(`channel-bridge-discord`) and Slack the third (`channel-bridge-slack`); the ACP
side every bridge uses lives in `channel-acp-port`. An agent CLI reaches the same subjects through `acp-host`.

## The shape in one paragraph

There is no per-channel intelligence. `trogon-gateway` owns the webhook and
publishes Telegram updates verbatim to NATS. `channel-bridge-telegram` consumes
them, normalizes each one into a channel-neutral event, resolves who is speaking
and which conversation they are in, and dispatches a prompt to an agent through
one in-process trait. Agents are plural and protocol-diverse (ACP today, A2A and
HTTP later) and are reached through adapters behind that trait, never through a
NATS namespace of their own. Replies stream back and render into the chat by
direct Bot API calls. All conversational state lives in JetStream KV, owned by
exactly one process.

## The path a message takes

```text
                 SUBJECT / PROTOCOL                      PROCESS

Telegram ─HTTP─▶ webhook validated, published verbatim   trogon-gateway
                 telegram.{update_type}, stream TELEGRAM (Telegram source, inbound only)
                      │
                      ▼ durable consumer, ack_wait 600s, heartbeat 60s
                 normalize the Update into InboundEvent  channel-bridge-telegram
                 resolve principal + conversation in KV
                 dispatch the prompt through AgentPort
                      │
                      ▼ ACP over acp-nats
                 ═══ agent works, streams notifications ═══
                      │
                      ▼ buffer text; show it as it grows, finish in place
                 Telegram Bot API ─HTTPS─▶               channel-bridge-telegram
                 send_message + edit_message_text,       (same process)
                 chunked at 4096
```

Two processes, and that is the whole topology while the channel is text only.
There is no subject between the bridge and the agent other than the one
`acp-nats` already owns, and no subject between the bridge's halves, because it
has no halves. Supporting media adds a third process, the downloader of
[ADR#0044](../adr/0044-inbound-media-fetch-out-of-band.md), which takes its own
durable on the same inbound stream and still introduces no subject between these
two.

**The two legs are not symmetric.** Inbound goes through the gateway, which owns
the webhook and publishes verbatim. Outbound does not: the bridge holds a
`teloxide::Bot` and calls `send_message` and `send_chat_action` against the
Telegram API itself. The gateway has no outbound role, which is why the bot token
lives in both processes.

**Delivery is the consumer's configuration.** The durable is
`channel-bridge-telegram-{prefix}` on stream `TELEGRAM`
(`TELEGRAM_INBOUND_STREAM`). `DeliverPolicy::New` means a first run answers what
arrives from then on rather than replaying whatever the stream still retains;
restarts resume from the durable's own ack floor. A prompt turn legitimately
runs for minutes, so every message the bridge holds, running or queued behind
its chat's running turn, is marked in progress every 60 seconds; `ack_wait` (600
seconds) only expires for a bridge that stopped heartbeating, and a live turn is
never redelivered from under itself. A turn that fails is left unacked so
JetStream redelivers, bounded by `max_deliver` 5. A delivery that fails and was
the fifth is not left to vanish: the bridge copies it, original headers and body
included, into the environment's dead-letter stream
`CHANNEL_DEAD_LETTERS_{prefix}` (subject
`channel.dead_letters.{prefix}.{source stream}`, kept 30 days), stamps where it
came from, how many deliveries it took and the error, and only then terminates
it. The last delivery is the consumer's own `max_deliver`, read back from the
consumer at boot, since an existing durable keeps the settings it was created
with. The bridge decides this in the failure path, where it still holds the
message and its error, rather than reacting to JetStream's max-deliveries
advisory, which carries neither. A claim-checked message is dead-lettered as
its claim headers, so its body is only recoverable while the claim object
outlives it. Delivery is still at least
once (an ack can be lost, a bridge can die between replying and acking), so a
message whose reply went out is recorded in `channel_handled_{prefix}`, keyed
by endpoint and `message_ref`, and a redelivery of it is acked without prompting
the agent again. The bridge
creates neither of the two resources it reads. The gateway provisions the stream
and the claim bucket, sizing the bucket's retention against the longest-retained
stream it serves; the bridge refuses to start if either resource is missing,
rather than create a wrong one and find out on the first oversized update. Which
bucket that is, `trogon-claims`, is a shared compile-time constant and not an
operator knob on either side: a claim only resolves in the bucket it was written
to, so any value the two could disagree on is a value one of them is wrong
about.

**Each chat is a lane.** `Pipeline::consume` (in `channel-acp-port`, shared by
every bridge) decodes messages as they arrive and queues each behind its chat's
running turn: one chat's messages reach the agent one at a time and in order,
while other chats' turns run alongside it. The lane is the conversation key: the
chat endpoint, or one thread of it on a platform that has threads (Slack,
Discord), so each thread is its own conversation, with its own agent session,
lane and `/new`, while the endpoint alone stays the unit of identity and access.
A chat with no threads is keyed exactly as its endpoint always was. A
conversation reached from several endpoints is still several lanes (see [Known
gaps](#known-gaps)).

A thread's conversation that stays quiet longer than
`CHANNEL_THREAD_IDLE_HOURS` (a week by default) is forgotten: every bridge
sweeps for them (a twenty-fourth of that, between a minute and an hour apart),
drops the thread's binding and record, and releases its agent session, so a
later message there starts afresh. On Slack every top-level mention opens a
thread, and without this each would hold an agent session for good. A turn in
a thread marks its record active before it prompts, at the revision it read,
and the sweep purges a record only at the revision it found idle: whichever
reaches the record first wins, so a thread a turn is using is kept, and a turn
that arrives just after its thread was forgotten starts a fresh conversation
rather than writing the old one back. The session is released only once the
record is gone. A chat's own conversation is never swept: one per chat, it is
bounded by the chats there are. Every bridge replica sweeps the whole bucket,
reading each thread's binding and record in turn; at very many threads, one
sweeper under a lease and a single scan of the buckets would be cheaper.

At most `CHANNEL_MAX_CONCURRENT_TURNS` turns (16 by default) run at once
across every chat. A chat whose turn is due while the bridge is at the limit
waits, in the order its turn became due and a `/new` ahead of the rest, and
starts as the next turn anywhere ends; it stays heartbeated meanwhile, so a
burst across many chats is answered in turn rather than handed to the agent
all at once. A turn a `/new` stops while it is still waiting ends without doing
any of its work. The limit is per bridge process: two bridges, or two replicas
sharing a durable, against one agent each run up to their own.

A `/new` from a linked sender does not queue. It stops the chat's running turn
and goes ahead of what is waiting (behind any earlier `/new`, so resets keep
their order), since it is usually sent to escape that turn. The turn stops at
its prompt, the one place it waits on the agent: the prompt is cancelled at the
agent, its streamed output discarded, and its message acked rather than
redelivered, because a redelivery would replay it into the session the reset
opens. A turn caught anywhere else finishes first. Messages already waiting in
the lane still run, in the new session. An unlinked sender's `/new` queues like
any message and is refused when it runs, and a redelivered `/new` that was
already answered stops nothing.

The guard that keeps this from being a monolith: everything channel-neutral (the
KV schemas and binding logic, the `AgentPort` trait, the inbound event and
render-command types) lives in the shared `trogon-channel` crate, not in the
Telegram binary. A second channel imports the same brain; it never copies it.
The ACP half and the process around it live in `channel-acp-port`: the pipeline,
and `open_inbound` plus `BridgeRuntime`, which bind the gateway's stream and
claim bucket, start the ACP client and serve until shutdown. A bridge binary is
its config, its decoder and its outbound sender, so a new platform starts from
those three rather than from another bridge's `main`.

## Domain model

Four words carry this whole design, so here they are with values taken from the
running code. Each also has a one-paragraph entry in the
[glossary](../glossary/index.md) under "Channels and conversations".

An **endpoint** is a mailbox: one place messages arrive and leave. It is three
tokens, nothing more.

| Token | What it is | A real value |
| --- | --- | --- |
| `channel` | which platform | `telegram` |
| `account` | which of our bots on that platform | `mybot` |
| `peer` | which chat on the far side | `-1001234567890` (a group), `42` (a DM) |

Joined, that is `telegram.mybot.-1001234567890`, meaning "the chat
-1001234567890, talking to @mybot, on Telegram". That exact string is the KV key
(`Endpoint::kv_key`). Tokens are joined with `.`, so a token may not contain one,
and the permitted set narrows further to characters safe in both a NATS KV key
and a NATS subject token: that costs nothing and keeps the composite publishable
if it ever needs to be.

**`peer` is a chat, not a person.** Everyone in a group shares one endpoint,
which is why the sender is checked separately before a destructive command: the
chat being allowed says nothing about who spoke in it.

A **principal** is the identity an endpoint resolves to, normally a human. One
person can hold several endpoints (a Telegram DM, a Discord DM, the CLI) and they
all resolve to the same principal. That is the only thing that makes "continue
this conversation somewhere else" mean anything. A group chat is the exception,
covered below.

A **conversation** is the context the agent works in, and it is the root object:
endpoints point at it, never the reverse.

A **binding** is one KV entry, `endpoint -> conversation id`, and nothing more. A
message arrives, the bridge looks up its endpoint, and either finds a
conversation id or does not. If it does not, this is a new conversation: routing
policy picks the agent once, the conversation is created, and the entry is
written. The word makes it sound like a subsystem; it is a lookup table with one
column.

**Absence is judged per endpoint.** An endpoint with no entry starts a new
conversation even when its principal already holds one, because the lookup is
keyed by endpoint address and falls back to nothing.

`{prefix}`, which appears in bucket names below, is none of the above. It is the
deployment namespace (`CHANNEL_PREFIX`, default `prod`) so staging and production
can share a NATS cluster without sharing state. It never appears inside an
endpoint.

```text
endpoint (channel, account, peer)     where messages arrive and leave
   │                    │
   │ identity           │ binding: endpoint -> conversation id
   │ many-to-one        │ one entry per endpoint
   ▼                    │
principal               │             the human, across all channels
   │  owns              │
   ▼                    ▼
conversation                          the shared context
   ├── agent_id                       sticky: set at creation by routing policy
   └── current_session                ephemeral: belongs to the agent
```

Two arrows leave the endpoint because they are two separate lookups. Identity
answers "may this endpoint speak"; the binding answers "into which conversation".
A conversation records its principal, but nothing reads a conversation *by*
principal.

- **Conversations are cross-channel, by explicit link.** The conversation is the
  root object and endpoints are pointers into it, never the other way around, so
  several endpoints on different channels can point at one conversation and each
  will feed it. What the model does not do is infer that pointer: a shared
  principal is an access grant, not a route, so continuation from a second channel
  means writing that endpoint's binding to the existing conversation id. Reading
  the principal's most recent conversation instead would make continuation
  automatic and is deliberately not implemented, because guessing which
  conversation a new channel meant to resume is worse than starting a fresh one.
  Only Telegram implements an endpoint today, so none of this runs yet.
- **Binding is the session-routing record itself**, not a layer in front of it:
  an incoming message resolves endpoint to conversation and follows it. Routing
  policy (which agent handles a new conversation) is consulted exactly once, at
  conversation creation, then the binding is sticky. Operator config changes
  affect new conversations only; live conversations never silently change agents.
- **Sessions belong to agents and churn freely.** A session id alone is not
  routable (it is only meaningful at the agent that created it) and sessions die
  for boring reasons (reset, expiry, agent restart). Session replacement never
  re-runs routing policy and never changes the bound agent.
- Operations map onto the hierarchy: `/new` replaces `current_session` and keeps
  the agent; rebind is an explicit mutation of `agent_id` and discards the
  session; a stale session is repaired in place.
- **Reply-to-origin is per prompt, not per conversation.** Several endpoints can
  attach to one conversation, so each prompt records the endpoint it came from
  and the response renders there. Per-conversation serialization is mandatory:
  prompts from two endpoints into one session must queue in order.

### Groups: what an endpoint actually authorizes

Both lookups key on the **chat** endpoint, never on the sender's:
`principal_for(endpoint)` is the access gate and `conversation_for(endpoint)` is
the binding. The individual who typed is consulted in exactly one place,
`sender_is_authorized`, and only before a destructive command.

In a direct message the distinction is invisible, because Telegram gives a
private chat the same id as the user it belongs to. Seeding a user id through
`CHANNEL_SEED_TELEGRAM_USERS` writes the endpoint `telegram.{account}.{user_id}`,
which is also that DM's endpoint, so one write authorizes the person and their
first message creates the conversation bound to that same endpoint.

In a group the two come apart. A group's chat id is a distinct negative number
that equals no user id, so seeding members does nothing for the room: the bridge
finds no principal, logs, acks, and drops. A group works only once its own chat
endpoint is linked to a principal: by an operator, or, with
`CHANNEL_GROUP_ADMISSION=linked-sender` (opt in; `manual` is the default), by a
linked member speaking there, which links the room in its own name
(`room-{n}-{channel}-{n}-{account}-{n}-{peer}`, each `{n}` the length of the
part after it, so that two rooms never share a name) with that member recorded
as `adopted_by` on the room's principal, never under the member's own. Then:

- **The room is the unit of conversation.** One endpoint means one binding, one
  conversation, one session. Members share the agent's context, which is the
  reason to put a bot in a room at all.
- **Authorizing the room authorizes everyone in it**, including whoever joins
  later. Ordinary messages have no per-member gate, deliberately. This is exactly
  why the narrower sender check guards `/new`: an unlinked member can talk to the
  agent but cannot destroy the room's session.
- **That principal names a room, not a human.** `ConversationRecord.principal`
  holds it, so for group conversations "principal" stops meaning "the person",
  and a room principal cannot participate in cross-channel continuation, which is
  a per-human idea.

The last point is a known imprecision, not a result we are happy with. The fix is
either a principal kind (human or room) or a conversation owner distinct from the
principal, and it stays deferred until a second channel makes cross-channel
continuation real. Until then groups work correctly and the vocabulary is
slightly dishonest about them.

## State: JetStream KV buckets

The four conversational registries, and the short-lived record of answered
messages, live in JetStream KV, owned exclusively by the bridge. Config files carry only wiring (NATS connection, agent registry).
The admin surface for these buckets (CLI, config seeding, later GUI or MCP) is
deliberately out of scope; KV is the source of truth and whatever tool mutates
it is pluggable.

"Owned exclusively" is a claim about these five, not about every bucket a
channel deployment has. `channel_media_{prefix}` is a cross-component record:
the downloader of [ADR#0044](../adr/0044-inbound-media-fetch-out-of-band.md)
writes readiness there and the bridge's download tool reads it, which is what
makes it a handoff rather than a registry.

| Bucket | Key | Value |
| --- | --- | --- |
| `channel_principals_{prefix}` | principal id | display info, policy flags |
| `channel_endpoints_{prefix}` | endpoint address | principal id |
| `channel_bindings_{prefix}` | endpoint address | conversation id |
| `channel_conversations_{prefix}` | conversation id | principal id, agent_id, current_session, activity timestamps |
| `channel_handled_{prefix}` | endpoint address + hex `message_ref` | marker; entries expire after 24 hours |

Access control is identity: an endpoint that resolves to no principal is rejected
at the bridge, which logs, acks, and drops. This replaces the per-channel
allowlist concept with one channel-neutral mechanism. The check belongs to the
registry rather than to the bridge, so any other component that acts on a raw
message applies it too: the media downloader of
[ADR#0044](../adr/0044-inbound-media-fetch-out-of-band.md) reads
`channel_endpoints_{prefix}` for exactly this and writes to none of these
buckets.

## Channel-neutral types

These live in `trogon-channel` and are the contract a second channel implements.
They are Rust types passed in process, and they are `Serialize` because the same
shapes are what any future transport between an edge and a router would carry.

**Inbound event**, what any channel bridge produces after stripping its
platform's shape:

```text
{
  endpoint:    { channel, account, peer },
  sender:      { platform_user_id, display_name },
  text:        string | null,
  command:     bridge command | null,
  attachments: [ { kind, mime, size, platform_ref } ],
  message_ref: platform message id (for dedup, replies, edits),
  occurred_at: timestamp
}
```

**Commands are extracted at the channel edge and never forwarded.** A trigger
(`/new`, `/reset`, configurable) counts only as the whole first token of a
message; anything after it stays in `text` and becomes the first prompt of
whatever the command sets up. Leading-slash vocabulary is a channel affordance, so
the bridge owns its own control words regardless of what the agent behind it
happens to advertise. A destructive command additionally authorizes the sender's
own endpoint rather than the conversation's, since a group chat is one endpoint
shared by everyone in it.

**Render commands**, the one output vocabulary every channel implements:

| Command | Purpose |
| --- | --- |
| `send_text` | new message |
| `edit_text` | streaming preview via edit-in-place |
| `send_attachment` | upload a produced file, by `object_ref` |
| `typing` | activity indicator |
| `react` | acknowledge without text |

It stays small on purpose. Both reference systems studied (OpenClaw, Hermes)
converged on essentially this set.

**Inbound media is fetched out of band** by a dedicated downloader on its own
durable consumer of the raw stream, never by the gateway and never inline in a
turn. The inbound event carries only `platform_ref`, which is meaningful only
together with the `account` on its endpoint: a Telegram `file_id` is issued per
bot and redeemable only by the token that received it. Readiness accordingly
lives in a `channel_media_{prefix}` KV record keyed by the receiving `channel`
and `account` together with the handle, which a reader awaits by watch at the
moment the agent opens the file. The downloader authorizes the endpoint against
`channel_endpoints_{prefix}` before it redeems anything, so an unlinked chat
cannot reach the bot token by sending a file. Outbound is not symmetric:
`send_attachment` keeps its `object_ref`, because the agent produced that file
and there is nothing to redeem.
See [ADR#0044](../adr/0044-inbound-media-fetch-out-of-band.md).
`channel-downloader-telegram` is that downloader for Telegram,
`channel-downloader-discord` for Discord and `channel-downloader-slack` for
Slack: each stores the bytes in
`channel_media_objects_{prefix}` and records `ready` or `failed` in
`channel_media_{prefix}`. The platform-neutral half, the principal check,
retries and the record, is `channel-downloader`; a platform supplies only how
to read its messages' files and how to fetch one. Discord files are named by
their attachment id and fetched from the signed CDN URL the message carries,
which expires, so they are fetched as the message arrives. Which Discord
messages count, and which chat they belong to, is `channel-discord`, shared by
the bridge and the downloader so the two cannot disagree; `channel-slack` is
the same for Slack. Slack files are named by their file id (`F…`) and fetched
from the private URL the event carries, with the bot token, which is sent only
to Slack's file host. Every bridge announces each file as an attachment, in the prompt text and in `_meta.attachments`, by its media key;
media without a caption now prompts the agent too. Telegram sends an album as
a message per file; those sharing a `media_group_id` are answered as one turn,
with every file and caption in it, once no more of them have come for a moment.
The agent opens a file
with `open_attachment` on the `channel-media` MCP server (`channel-media-mcp`),
which the bridge offers every session when `CHANNEL_MEDIA_MCP_COMMAND` names
it. The tool waits for the record up to a deadline and opens only files sent to
the session's own bot account. It reads NATS from a TOML settings file on the
agent's host, named by `CHANNEL_MEDIA_MCP_CONFIG` on the bridge, which must be
set with the command:

```toml
wait_secs = 30              # optional
max_inline_bytes = 5242880  # optional

[nats]
url = "nats.internal:4222"
creds = "/etc/trogon/channel-media.creds"
```

The session request carries only the store prefix, the account and that path, so
no credential travels in it, and the agent need not pass its own environment to
the tool. No file turns TLS off: where NATS has none, name a wrapper that sets
`NATS_TLS_DISABLED=true` as the command.

## Agent dispatch: the AgentPort trait

The bridge reaches agents through one in-process trait:

```text
AgentPort:
  create_session / resume_session
  prompt(session, content) -> stream of agent events
  cancel(session)
  release_session(session, reason) -> report
```

- `release_session` is infallible by signature. The conversation drops its
  pointer to the session and persists that *before* the agent is told, so a crash
  mid-reset orphans an agent session (recoverable) instead of resurrecting one the
  user asked to be rid of. Each step is capability-gated and best effort; an agent
  that cannot release must never wedge the conversation it was released from.
  Releasing is not deleting: the bridge is done with the session, which is not the
  same as the user asking for its history to be destroyed.
- Prompt failures rotate the session only when the agent says it does not have it.
  Timeouts and transport errors redeliver instead, because rotating on those
  discards a conversation that was merely unreachable for a moment.
- There is exactly one implementation, `AcpPort`, over the existing `acp-nats`
  client machinery, and it adopts only the session methods the agent advertises at
  initialize. A2A and HTTP are shapes the trait allows, not code that exists.
- The target design is an agent registry in config: `agent_id -> { protocol,
  address }` (for ACP: the acp prefix; the agent's workspace/cwd is agent
  configuration, never a channel concern). That registry is not implemented. The
  Telegram bridge today binds every new conversation to the single agent named by
  `CHANNEL_AGENT_ID` (default `default`), reaches it through the one ACP prefix
  from `ACP_PREFIX`, and takes the workspace from `CHANNEL_AGENT_CWD`
  (`channel-bridge-telegram/src/config.rs`).

## Carrying platform structure over ACP: the `_meta` convention

ACP reserves a `_meta` field on nearly every type (`PromptRequest`, every
`ContentBlock` variant, session notifications) explicitly for attaching arbitrary
metadata; `acp-nats` already uses it for prompt correlation. Three tiers of
Telegram structure map as follows:

1. **Content** (text, images, voice, documents): ACP content blocks directly. No
   loss. Claim-check references travel as embedded resources or links.
2. **Conversational context** (sender, reply-to, group vs DM, forwards): carried
   **twice, deliberately**. A human-readable prefix in the text block (works with
   any ACP agent, since only prompt text reaches the model) and a structured
   object in `PromptRequest._meta` (works richly with agents that opt in). `_meta`
   is machine-visible, not model-visible: a generic agent carries it and ignores
   it, which is safe.
3. **Platform interactivity** (inline buttons, callback queries, polls, edits):
   inbound, handled at the bridge and translated to synthetic prompt text ("user
   chose: Approve"). Outbound, an agent that participates in the convention
   attaches e.g. `{ telegram: { buttons: [...] } }` to a notification's `_meta`
   and the bridge renders it; event-shaped extensions use ACP `ExtNotification`.
   Agents that do not participate simply produce plain text, and the bot degrades
   gracefully.

Whatever the bridge does not carry is not destroyed: the raw `TELEGRAM` stream
retains full fidelity for replay when a future need appears. Fidelity there is
not the same thing as fidelity in the payload, though. The gateway publishes
through `ClaimCheckPublisher`, so an update larger than the NATS max payload is
stored in an object store and published as an empty body carrying claim headers.
The bytes are only visible to a consumer that redeems the claim, so the bridge
holds a `ClaimResolver` bound to the same bucket and resolves before it
deserializes. Any future consumer of a raw stream owes the same, and a consumer
that skips it does not see an error: it sees an empty body.

## Decisions and rejected alternatives

1. **No middle `channel.>` NATS namespace.** A topology where a per-platform
   "edge" publishes neutral events to
   `channel.{prefix}.in.{channel}.{account}.{peer}` for a channel-blind router to
   consume, and receives render commands back on a matching `out` subject, was
   considered and rejected. The prompt and notification traffic already crosses
   NATS inside `acp-nats`, so the extra namespace adds hops without adding a
   capability; raw-inbound replay is already covered by the `TELEGRAM` stream; and
   a neutral event that only ever travels in process needs no wire encoding, no
   subject scheme, and no direction token. What would reopen it: a second channel
   whose conversations can be continued from the first. Two ingress processes that
   each own identity, binding, and dispatch would both write the same KV buckets
   and could prompt one agent session concurrently, and the cheap fix for that is
   a single process owning conversations, which in turn needs the
   platform-specific processes to hand it neutral events over a stream. A second
   consumer of conversations (audit, analytics) reopens it for a different reason:
   an in-process event cannot be tapped.
2. **No `agents.>` NATS namespace; adapters are libraries.** Protocol-neutral
   agent addressability already exists twice in this workspace (`acp-nats` for
   ACP, `a2a-gateway` for A2A). A generic namespace would add a second hop and
   force redesigning streaming RPC over NATS, which `acp-nats` already solved.
   Revisit only if a service other than the bridge needs to prompt agents.
3. **Channel-neutral vocabulary lives in a shared crate**, not in the Telegram
   binary: `trogon-channel` owns the schemas, the KV logic, and `AgentPort`, and
   the Telegram crate owns only parsing and rendering.
4. **Conversation is the root; binding is sticky; policy runs once at creation.**
   Live conversations never hop agents because config changed.
5. **The chat is the unit of identity and conversation, not the speaker.** A group
   is one endpoint, so it gets one shared conversation and one shared
   authorization. Per-member conversations inside a room were rejected: they
   defeat the reason a bot is in a room. The cost is that a group's principal
   names a room rather than a person, accepted for now and revisited when
   cross-channel continuation becomes real.
6. **State in JetStream KV, not config files.** Admin surface out of band and
   unspecified (CLI/config now, GUI or MCP later).
7. **Inbound media fetched out of band** by a dedicated stream consumer, with
   readiness in KV and the wait deferred to the agent's own tool call
   ([ADR#0044](../adr/0044-inbound-media-fetch-out-of-band.md)).
8. **Platform structure over ACP via `_meta`**, dual-carried (text for any agent,
   `_meta` for participating agents); interactivity degrades gracefully with
   non-participating agents.
9. **Text rendering streams via edit-in-place** (`edit_text`), the pattern both
   OpenClaw and Hermes converged on. While a turn runs, the text so far is shown
   every platform-chosen interval (3 seconds on Telegram, 1.5 on Discord, inside
   each platform's edit limits): the first chunk is sent, then edited as it
   grows, and a full chunk overflows into a new message. The finished reply is
   settled through the same messages. Showing is convergent rather than
   incremental, so a failed or skipped edit is corrected by the next one, and a
   turn quicker than one interval is sent whole, exactly as before. The
   interval paces one chat; the bot's limits across every chat it is answering
   at once belong to the platform client, which queues inside them (teloxide's
   `Throttle` on Telegram, twilight's ratelimiter on Discord).
10. **Recorded here, not in ADRs**, except where a decision constrains a component
    outside this design. Media placement did, because it decides what the gateway
    is allowed to become, so it is
    [ADR#0044](../adr/0044-inbound-media-fetch-out-of-band.md).

## Known gaps

Things this design commits to that the running system does not do yet. None of
them change the topology above.

- **Inbound media needs the agent host's help.** A file opens only where the
  agent host has `channel-media-mcp` and its settings file installed; otherwise the agent
  is told a file arrived and cannot open it.
- **Tool calls show only as a status line.** While a tool runs, the reply being
  written ends with `Working: {title}…` (the latest running tool's title, its
  first line cut at 80 characters), shown only where it fits the messages
  its text already fills, so it never leaves a message behind once the tool finishes.
  A turn that acted only through tools answers `Done.`, or `Finished, but a step
  failed.` if one failed. A tool's own output, plans, thoughts and non-text
  content blocks are still dropped.
- **A turn that fails or is stopped mid-stream leaves its partial reply.** A
  message can be edited but not taken back, so the text shown so far stays in
  the chat, closed with "(interrupted; answering again)" or "(stopped)"; a
  redelivered turn answers in new messages below it. A repaired session that
  answers afresh can likewise leave earlier chunks it no longer fills, and one
  that answers nothing is closed with "(ended without an answer)".
- **Permission requests are always refused.** A chat has no permission surface, so
  `request_permission` returns `Cancelled`. That is the right default over
  silently granting, but it means the bridge only works against an agent
  configured not to ask.
- **A redelivery after a partial turn re-prompts the agent.** Only a message whose
  reply went out is recorded as handled, so a bridge that dies mid-turn, or
  between sending the reply and writing the marker, answers that message again
  once it is redelivered.
- **A last delivery that does not fail in the bridge is not dead-lettered.** A
  bridge that dies mid-turn on every delivery (a crash, an OOM), one whose last
  delivery outlives `ack_wait` without a heartbeat, or one that cannot store the
  copy, never settles it, so JetStream drops the message with only its
  max-deliveries advisory. A stream capturing that advisory, with the original
  fetched by sequence from the inbound stream, would close the gap. Nothing
  replays dead letters yet either; they are for inspection, and replay is
  publishing one back to its source subject by hand.
- **A Slack slash command addresses the channel, not a thread.** Slack sends no
  thread with it, so `/new` as a slash command in a channel resets the
  channel's own conversation, which mentions (each in its own thread) never
  use; a thread is reset with `@bot /new` inside it.
- **Lanes are per conversation key, not per conversation.** A conversation
  reached from two endpoints (cross-channel continuation, today only by a
  hand-written binding) can take two prompts at once.
- **An opened room cannot be closed from the bridge.** Under `linked-sender`,
  any linked member speaking in any room the bot was added to (by whoever added
  it) opens it for everyone there. The room's record says who; nothing yet
  moves or revokes the link but editing the KV entry, and a deleted link lasts
  only until a linked member speaks there again, which opens the room anew. It
  stays closed only under `manual`.
- **A group's principal names a room, not a human**, so it cannot take part in
  cross-channel continuation.
- **Cross-channel continuation needs a binding written by hand**, and there is no
  admin surface that writes one. The model holds (the conversation is the root and
  takes pointers from any number of endpoints); what is missing is anything that
  creates the second pointer.
- **The bot token lives in two processes**, the gateway for webhook registration
  and the bridge for API calls, and in a third once media support lands and the
  downloader needs `getFile`. A generic gateway sink (NATS to HTTP-out,
  symmetric to its sources) would centralize outbound custody. It does not exist,
  and adding one is a gateway decision, not a channel one.
- **One agent protocol.** `AgentPort` has a single implementation.
- **One client per `acp-host`.** `acp-nats` sends an agent's `session/update`
  and `session/request_permission` to every client listening on the prefix,
  with no session filter, so two clients sharing a host's prefix would see each
  other's turns and could approve each other's tool calls. The rule is one
  client per `acp-host`: run a host per client, each on its own `ACP_PREFIX`,
  and give the client the same prefix. The first client whose `initialize`
  the child answers claims the host, by the `clientInfo.name` in it; a request
  that only carries a header never claims. The `acp-nats`
  bridge then stamps that name as an `X-Acp-Client` header on every request
  and notification it sends, and the host refuses, before the child sees it,
  any request that names a different client: `initialize`, `session/new`,
  `session/prompt` and the rest. This catches a misconfigured prefix but is
  not access control. The header is whatever a client sets, and requests
  without it are served so that a lone client with no `clientInfo`, or an older
  bridge, keeps working. NATS permissions per prefix are what actually keep
  clients apart. Filtering callbacks by session in `acp-nats` would lift the
  rule, and nothing does that yet.
- **The host's child is initialized with the client's `initialize`.** The
  child receives the claiming client's own request params, exactly as sent:
  protocol version, capabilities, `clientInfo` and `_meta`, including members
  the ACP schema does not name. That is how trogonai-agent learns which host tools a
  client offers (`clientCapabilities.libtrogonai`). The host keeps the request
  and re-sends it to every relaunched child. A client that initializes again
  with different parameters gets a fresh child initialized with them, because
  ACP has a client initialize once per connection, and that relaunch ends
  every session the old child had open. The host keeps the request in memory
  only: after the host restarts, the child runs on a protocol v1 default until
  the client initializes again, and that `initialize` then relaunches the
  child, dropping any session the client loaded in between.
- **Extension calls from the host's child are routed by `sessionId`.** A
  child's extension requests and notifications reach the client on
  `{prefix}.v1.session.{id}.client.ext.{method}`, with the exact method name,
  for the `sessionId` in their params. One without a `sessionId` is refused:
  the client bridges listen only per session.

## End-to-end walkthrough

At boot, before any of this, the bridge sends ACP `initialize`. An agent that
is not there yet (no responder, or a timeout) is asked again with a backoff
from one second up to thirty, until it answers or the bridge is told to shut
down; a bridge and its agent start in no particular order. Only an agent that
answers and refuses fails the boot.

1. A user sends "hello" to the bot on Telegram. Telegram POSTs the webhook;
   `trogon-gateway` validates it and publishes the raw Update to
   `telegram.message` on stream `TELEGRAM`.
2. `channel-bridge-telegram` consumes it on its durable, redeems the body if the
   message is a claim rather than a payload, parses the Update, and encodes the
   endpoint address.
3. The bridge resolves endpoint to principal, dropping the message if there is
   none; then endpoint to conversation, creating one via routing policy if absent
   and writing the sticky `agent_id`; then ensures a live session on that agent
   through the ACP adapter, creating or resuming.
4. The bridge dispatches the prompt with conversational context dual-carried (text
   prefix plus `_meta`), recording the origin endpoint for this prompt.
5. The agent streams session notifications back over `acp-nats`. The bridge sends
   one `typing` action before prompting, then accumulates the text of every
   `AgentMessageChunk` into a per-session buffer. Every other kind of session
   update is logged and dropped.
6. While the turn runs, every few seconds the bridge reads the buffer without
   taking it and shows the text so far: `send_message` the first time, then
   `edit_message_text` as it grows, split at 4096 characters. When the turn
   ends, it takes the buffer and settles the finished reply through the same
   messages; a turn too quick to show anything is sent whole.
7. The bridge acks the inbound message, which is when it becomes free to pull the
   next update.
