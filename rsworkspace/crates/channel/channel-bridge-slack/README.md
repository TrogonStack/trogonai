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
- **Mentions of the bot in a channel** (`app_mention`), answered in the thread
  of the message that asked, so a channel is not filled with replies. Each
  thread is its own conversation, with its own agent session: threads run side
  by side, and `/new` in one resets only that one. Access is still the
  channel's. A thread quiet for `CHANNEL_THREAD_IDLE_HOURS` (a week
  by default) is forgotten and its session released; a later mention there
  starts afresh. A channel needs its own linked endpoint in the KV store, or,
  with `CHANNEL_GROUP_ADMISSION=linked-sender`, is opened in its own name by
  the first linked user who mentions the bot there.
- **Slash commands** for this app. `/new` (or any configured trigger) resets
  the conversation, with any text after it as the first message; any other
  command sends its text to the agent. The gateway asks for an answer within
  Slack's three seconds, which the bridge gives at once and empty, so Slack
  shows no error; the reply follows as a message. The bridge answers every
  command under its subject prefix, once between its replicas (a queue
  group), so another responder for that prefix would never be heard.
- **Files** shared in either: the bridge announces each by its file id, and
  `channel-downloader-slack` fetches it out of band ([ADR#0044](../../../../docs/adr/0044-inbound-media-fetch-out-of-band.md)). A file with no
  words is still answered. Links to files kept elsewhere, and files Slack
  has deleted or hidden, are not announced.
- Never edits, deletions or other message subtypes but a shared file, and
  never anything a bot posted, its own replies included.

The bot's own user id comes from `auth.test` at boot, so mentions and its own
messages are recognized from the token alone.

Replies stream: the text so far is posted and then edited with `chat.update`
every 3 seconds per conversation while the agent writes. Slack's limits are
wider than one conversation, so the client paces every call through one shared
gate: `chat.update` at most every 1.2 seconds across the workspace (about the
fifty a minute Slack allows), `chat.postMessage` at most once a second per
channel. Many replies at once queue inside those limits rather than being
refused. A 429 pauses every call for the `Retry-After` Slack asks (up to 30
seconds), and the refused call is retried once; a call that hangs is given up
after 30 seconds. Agent text is escaped (`&`, `<`, `>`), so a `<!channel>` or
`<@U…>` it writes shows as text and pings nobody. Slack has no typing indicator
a bot can show, so there is none.

## Slack app setup

- Bot token scopes: `chat:write`, `app_mentions:read`, `im:history`, and
  `files:read` for the downloader.
- Event subscriptions: `message.im`, `app_mention`, delivered to the
  trogon-gateway Slack source over HTTP or Socket Mode.
- Slash command `/new`, with its request URL pointed at the same gateway
  source (or delivered over Socket Mode), and "Escape channels, users, and
  links" left off.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `SLACK_BOT_TOKEN` | required | Bot token (`xoxb-…`), for the Web API. |
| `SLACK_BOT_ACCOUNT` | `bot` | Account half of every endpoint. |
| `SLACK_INBOUND_STREAM` | `SLACK_PRIMARY` | Stream the gateway's Slack integration provisions. |
| `SLACK_INBOUND_SUBJECT_PREFIX` | `slack-primary` | That integration's subject prefix; the bridge reads `{prefix}.event.>` and `{prefix}.command.>`, and answers `{prefix}.respond.command.>`. |
| `CHANNEL_SEED_SLACK_USERS` | none | Comma-separated Slack user ids (`U…`) to link at boot. |
| `SLACK_API_BASE_URL` | `https://slack.com/api` | Web API root, for another Slack such as GovSlack. |
| `CHANNEL_PREFIX`, `CHANNEL_AGENT_ID`, `CHANNEL_AGENT_CWD`, `CHANNEL_NEW_SESSION_TRIGGERS`, `CHANNEL_MAX_CONCURRENT_TURNS`, `CHANNEL_THREAD_IDLE_HOURS`, `CHANNEL_GROUP_ADMISSION`, `ACP_PREFIX`, `NATS_*` | | As for every bridge (see `docs/architecture/multi-channel-agent-routing.md`). |

The Slack client treats a message that starts with `/` as a slash command, so
`/new` reaches the bridge as one: register it as above. In a channel it also
works as a message after the mention (`@bot /new`).

## Known gaps

The bridge's own, beyond the shared ones in the architecture doc:

- Interactions (buttons, modals) on the same stream are not read.
- A slash command addresses the channel, not a thread, so `/new` in a channel
  resets the channel's own conversation; a mention's thread is reset with
  `@bot /new` inside it.
- The sender's display name is their user id; resolving names would cost a Web
  API call per message.
