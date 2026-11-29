# channel-bridge-slack

Carries Slack messages to an ACP agent and the agent's replies back, the same
way `channel-bridge-telegram` and `channel-bridge-discord` do for their
platforms. Everything channel-neutral comes from `trogon-channel` (identity,
conversations in JetStream KV) and `channel-acp-port` (settings, runtime,
pipeline, streaming replies); this binary only knows Slack's events and its Web
API. See `docs/architecture/multi-channel-agent-routing.md`.

```text
Slack ─Events API / Socket Mode─▶ trogon-gateway ─▶ SLACK_PRIMARY stream (slack-primary.event.*)
      ─▶ channel-bridge-slack ─ACP over acp-nats─▶ agent (e.g. acp-host)
Slack ◀─ chat.postMessage / chat.update ── channel-bridge-slack ◀── session/update
```

## What it answers

- **Direct messages** (`message` events in an `im`) from a linked user, keyed on
  the user's id rather than the DM's channel id, so a user seeded with
  `CHANNEL_SEED_SLACK_USERS` is recognized there.
- **Mentions of the bot in a channel** (`app_mention`), keyed on the channel and
  answered in the thread of the message that asked, so a channel is not filled
  with replies. As with Telegram groups, a channel needs its own linked endpoint
  in the KV store.
- Never edits, deletions or other message subtypes, and never anything a bot
  posted, its own replies included.

The bot's own user id comes from `auth.test` at boot, so mentions and its own
messages are recognized from the token alone.

Replies stream: the text so far is posted and then edited with `chat.update`
every 3 seconds while the agent writes, within the workspace-wide `chat.update`
limit. Agent text is escaped (`&`, `<`, `>`), so a `<!channel>` or `<@U…>` it
writes shows as text and pings nobody. A rate-limited call waits the
`Retry-After` Slack asks for (up to 30 seconds) and is retried once. Slack has
no typing indicator a bot can show, so there is none.

## Slack app setup

- Bot token scopes: `chat:write`, `app_mentions:read`, `im:history`.
- Event subscriptions: `message.im`, `app_mention`, delivered to the
  trogon-gateway Slack source over HTTP or Socket Mode.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `SLACK_BOT_TOKEN` | required | Bot token (`xoxb-…`), for the Web API. |
| `SLACK_BOT_ACCOUNT` | `bot` | Account half of every endpoint. |
| `SLACK_INBOUND_STREAM` | `SLACK_PRIMARY` | Stream the gateway's Slack integration provisions. |
| `SLACK_INBOUND_SUBJECT_PREFIX` | `slack-primary` | That integration's subject prefix; the bridge reads `{prefix}.event.>`. |
| `CHANNEL_SEED_SLACK_USERS` | none | Comma-separated Slack user ids (`U…`) to link at boot. |
| `CHANNEL_PREFIX`, `CHANNEL_AGENT_ID`, `CHANNEL_AGENT_CWD`, `CHANNEL_NEW_SESSION_TRIGGERS`, `ACP_PREFIX`, `NATS_*` | | As for every bridge. |

The Slack client treats a message that starts with `/` as a slash command, so
`/new` typed alone in a DM never reaches the bridge. In a channel it works after
the mention (`@bot /new`); for DMs, set `CHANNEL_NEW_SESSION_TRIGGERS` to a
trigger Slack leaves alone, such as `!new`.

## Known gaps

The bridge's own, beyond the shared ones in the architecture doc:

- Slash commands and interactions on the same stream are not read; `/new` is a
  message trigger only.
- A conversation is the whole channel, not a thread: two threads in one
  channel share one agent session.
- The sender's display name is their user id; resolving names would cost a Web
  API call per message.
