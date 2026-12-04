# channel-bridge-discord

Carries Discord messages to an ACP agent and the agent's replies back, the
same way `channel-bridge-telegram` does for Telegram. Everything
channel-neutral comes from `trogon-channel` (identity, conversations in
JetStream KV) and `channel-acp-port` (the ACP port and reply buffer); this
binary only knows Discord. See `docs/architecture/multi-channel-agent-routing.md`.

```text
Discord ─gateway─▶ trogon-gateway ─▶ DISCORD stream (discord.message_create)
        ─▶ channel-bridge-discord ─ACP over acp-nats─▶ agent (e.g. acp-host)
Discord ◀─ HTTP API ── channel-bridge-discord ◀── session/update
```

## What it answers

- **Direct messages** from a linked user. A DM is keyed on the user's id (not
  the DM channel's), so a user seeded with `CHANNEL_SEED_DISCORD_USERS` is
  recognized there; the reply goes to the DM channel.
- **Guild messages that mention the bot**, keyed on the channel. A channel
  needs its own linked endpoint in the KV store, or, with
  `CHANNEL_GROUP_ADMISSION=linked-sender`, is opened in its own name by the
  first linked user who mentions the bot there or in one of its threads.
- **Mentions in a thread** of such a channel, keyed as the channel plus the
  thread: the channel's access, so a thread needs no endpoint of its own, and a
  conversation of its own, with its own agent session and `/new`; the reply goes
  in the thread. A thread quiet for `CHANNEL_THREAD_IDLE_HOURS` (a week by
  default) is forgotten, and its session released; a later mention there starts
  afresh. A forum or media channel's posts are threads of it, so it is that
  channel that must be linked or opened. Discord names a thread's parent only
  through the API, so each guild channel is looked up once (`GET /channels/{id}`,
  within 3 seconds) and remembered. A lookup that fails leaves the message for
  redelivery rather than guessing where it belongs, and pauses lookups for 30
  seconds so an unreachable Discord does not hold up every chat. Meanwhile
  direct messages and channels already looked up are answered; messages in any
  other guild channel wait for redelivery too, and, like any failure, one that
  exhausts its deliveries becomes a dead letter.
- Never messages from bots, including its own.

The bot's own user id is read from Discord at boot, so mentions and self
messages are recognized from the token alone.

Replies ping nobody: `@everyone`, `@here`, role and user mentions in agent
output still render but notify no one, since the agent's text is untrusted. A
long reply is split into messages of at most 2000 UTF-16 code units, which fits
Discord's limit however it counts.

The bridge exits with an error if its ACP client task or the inbound consumer
stream ends, so its supervisor restarts it; only a shutdown signal exits
cleanly.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `DISCORD_BOT_TOKEN` | required | Bot token, for the HTTP API. |
| `DISCORD_BOT_ACCOUNT` | `bot` | Account half of every endpoint. |
| `DISCORD_INBOUND_STREAM` | `DISCORD` | Stream the gateway's Discord source provisions. |
| `DISCORD_INBOUND_SUBJECT` | `discord.message_create` | Filter on that stream. |
| `CHANNEL_SEED_DISCORD_USERS` | none | Comma-separated Discord user ids to link at boot. |
| `CHANNEL_PREFIX`, `CHANNEL_AGENT_ID`, `CHANNEL_AGENT_CWD`, `CHANNEL_NEW_SESSION_TRIGGERS`, `CHANNEL_MAX_CONCURRENT_TURNS`, `CHANNEL_THREAD_IDLE_HOURS`, `CHANNEL_GROUP_ADMISSION`, `ACP_PREFIX`, `NATS_*` | | As for every bridge (see `docs/architecture/multi-channel-agent-routing.md`). |

The gateway's default intents exclude privileged ones. Discord still sends
message content for DMs and for messages that mention the bot, which is all
this bridge reads; enable `MESSAGE_CONTENT` only if that changes.

## Known gaps

The same as the Telegram bridge's (no streaming of tool calls or plans,
permission requests refused, `/new` queued behind the turn it is meant to
rescue); see the architecture doc's Known gaps. The inbound loop, the pipeline
and the ACP port are shared with the Telegram bridge through
`channel-acp-port`, so this crate holds only Discord parsing, rendering and
configuration.
