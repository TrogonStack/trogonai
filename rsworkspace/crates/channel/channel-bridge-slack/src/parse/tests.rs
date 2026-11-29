use super::{SlackDecoder, SlackTarget, strip_mentions_of};
use crate::slack_channel_id::SlackChannelId;
use crate::slack_ts::SlackTs;
use channel_acp_port::DecodeInbound;
use trogon_channel::{ChannelAccount, Command, CommandTriggers, PlatformUserId, SafeToken};
use trogon_std::time::FixedEpochClock;

const BOT: &str = "UBOT";

fn account() -> ChannelAccount {
    ChannelAccount::new("slack", "mybot").expect("account")
}

fn event(event: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "type": "event_callback",
        "team_id": "T1",
        "api_app_id": "A1",
        "event_id": "Ev1",
        "event_time": 1_700_000_000,
        "event": event,
    }))
    .expect("serialize")
}

fn direct(user: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "message", "channel": "D0DM", "channel_type": "im",
        "user": user, "text": text, "ts": "1700000000.000100", "event_ts": "1700000000.000100",
    })
}

fn decode(body: &[u8]) -> Option<(trogon_channel::InboundEvent, SlackTarget)> {
    let account = account();
    let triggers = CommandTriggers::default();
    SlackDecoder {
        bot: PlatformUserId::new(BOT).expect("bot"),
        account: &account,
        triggers: &triggers,
        clock: FixedEpochClock::from_secs(1_700_000_123),
    }
    .decode(body)
}

#[test]
fn a_direct_message_is_keyed_on_the_user_and_answered_in_the_dm() {
    let (event, reply_to) = decode(&event(direct("U42", "hello there"))).expect("carried");
    assert_eq!(
        event.endpoint,
        account().endpoint_for(&SafeToken::new("U42").expect("peer"))
    );
    assert_eq!(event.sender.platform_user_id.as_str(), "U42");
    assert_eq!(event.text.as_deref(), Some("hello there"));
    assert_eq!(event.message_ref.as_str(), "1700000000.000100");
    assert_eq!(event.occurred_at, 1_700_000_000);
    assert_eq!(
        reply_to,
        SlackTarget {
            channel: SlackChannelId::new("D0DM").expect("channel"),
            thread: None,
        }
    );
}

/// In a channel the bot answers only when mentioned, keys the conversation on
/// the channel, drops the mention from the text, and answers in the thread of
/// the message that asked rather than in the channel itself.
#[test]
fn a_mention_in_a_channel_is_keyed_on_the_channel_and_answered_in_its_thread() {
    let mention = event(serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42",
        "text": "<@UBOT> what is up", "ts": "1700000000.000200", "event_ts": "1700000000.000200",
    }));
    let (inbound, reply_to) = decode(&mention).expect("carried");
    assert_eq!(
        inbound.endpoint,
        account().endpoint_for(&SafeToken::new("C0CHAN").expect("peer"))
    );
    assert_eq!(inbound.text.as_deref(), Some("what is up"));
    assert_eq!(reply_to.thread, Some(SlackTs::new("1700000000.000200").expect("ts")));

    let in_thread = event(serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42",
        "text": "<@UBOT> and this?", "ts": "1700000000.000300", "thread_ts": "1700000000.000001",
    }));
    let (_, reply_to) = decode(&in_thread).expect("carried");
    assert_eq!(
        reply_to.thread,
        Some(SlackTs::new("1700000000.000001").expect("ts")),
        "a mention inside a thread is answered in that thread"
    );
}

#[test]
fn what_the_bridge_does_not_carry_is_dropped() {
    let channel_message = serde_json::json!({
        "type": "message", "channel": "C0CHAN", "channel_type": "channel",
        "user": "U42", "text": "<@UBOT> hi", "ts": "1700000000.000100",
    });
    let mut edited = direct("U42", "hi");
    edited["subtype"] = "message_changed".into();
    let mut from_a_bot = direct("U42", "hi");
    from_a_bot["bot_id"] = "B1".into();

    for (why, body) in [
        ("a channel message arrives again as the mention", event(channel_message)),
        ("an edit is not a new message", event(edited)),
        ("a bot's post is never answered", event(from_a_bot)),
        ("the bot's own message", event(direct(BOT, "my own reply"))),
        ("nothing but the mention", event(direct("U42", "<@UBOT>"))),
        (
            "another event type",
            event(serde_json::json!({ "type": "reaction_added", "user": "U42" })),
        ),
        (
            "not an event callback",
            serde_json::to_vec(&serde_json::json!({ "type": "url_verification", "event": direct("U42", "hi") }))
                .expect("serialize"),
        ),
        ("not JSON", b"not json".to_vec()),
    ] {
        assert!(decode(&body).is_none(), "{why}");
    }
}

#[test]
fn a_new_session_trigger_is_recognized_after_the_mention() {
    let mention = event(serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42",
        "text": "<@UBOT> /new", "ts": "1700000000.000200",
    }));
    let (event, _) = decode(&mention).expect("carried");
    assert_eq!(event.command, Some(Command::NewSession));
}

#[test]
fn only_the_bots_own_mentions_are_removed() {
    let bot = PlatformUserId::new(BOT).expect("bot");
    assert_eq!(strip_mentions_of("<@UBOT> hi <@UOTHER>", &bot), "hi <@UOTHER>");
    assert_eq!(strip_mentions_of("<@UBOT|mybot> hi", &bot), "hi");
    assert_eq!(strip_mentions_of("<@UBOTX> hi", &bot), "<@UBOTX> hi");
    assert_eq!(strip_mentions_of("a < b <@UBOT>", &bot), "a < b");
}

/// Slack escapes the `&`, `<` and `>` a user types; the agent reads them as
/// typed, and an escaped mention stays text instead of addressing the bot.
#[test]
fn what_the_user_typed_reaches_the_agent_unescaped() {
    let (event, _) = decode(&event(direct(
        "U42",
        "if a &lt; b &amp;&amp; c &gt; d &lt;@UBOT&gt; &amp;lt;",
    )))
    .expect("carried");
    assert_eq!(event.text.as_deref(), Some("if a < b && c > d <@UBOT> &lt;"));
}

fn form(command: &str, text: &str, channel: &str) -> Vec<u8> {
    serde_urlencoded::to_string([
        ("token", "verification"),
        ("team_id", "T1"),
        ("channel_id", channel),
        ("channel_name", "directmessage"),
        ("user_id", "U42"),
        ("command", command),
        ("text", text),
        ("trigger_id", "1337.42.abcdef"),
        ("response_url", "https://hooks.slack.com/commands/T1/1/x"),
    ])
    .expect("form")
    .into_bytes()
}

/// `/new` in a direct message only reaches the bridge as a slash command, since
/// the Slack client keeps a message starting with `/` for itself. It is keyed
/// on the user, like a DM, and answered at the user's id: Slack puts that in
/// their DM with the app, which a command from a DM between two people (one the
/// bot is not in) could not be answered in.
#[test]
fn a_new_session_slash_command_in_a_dm_resets_the_users_conversation() {
    let (event, reply_to) = decode(&form("/new", "", "D0DM")).expect("carried");
    assert_eq!(event.command, Some(Command::NewSession));
    assert_eq!(event.text, None);
    assert_eq!(
        event.endpoint,
        account().endpoint_for(&SafeToken::new("U42").expect("peer"))
    );
    assert_eq!(event.message_ref.as_str(), "1337.42.abcdef");
    assert_eq!(event.occurred_at, 1_700_000_123, "a command is dated when it arrives");
    assert_eq!(
        reply_to,
        SlackTarget {
            channel: SlackChannelId::new("U42").expect("id"),
            thread: None
        }
    );

    let (event, _) = decode(&form("/new", "start with this", "D0DM")).expect("carried");
    assert_eq!(
        event.text.as_deref(),
        Some("start with this"),
        "what follows is the first message"
    );
}

/// Socket Mode delivers the same command as JSON.
#[test]
fn a_slash_command_over_socket_mode_decodes_the_same() {
    let json = serde_json::to_vec(&serde_json::json!({
        "command": "/new", "text": "", "user_id": "U42", "channel_id": "C0CHAN",
        "trigger_id": "1337.42.abcdef", "team_id": "T1",
    }))
    .expect("json");
    let (event, reply_to) = decode(&json).expect("carried");
    assert_eq!(event.command, Some(Command::NewSession));
    assert_eq!(
        event.endpoint,
        account().endpoint_for(&SafeToken::new("C0CHAN").expect("peer")),
        "keyed on the channel"
    );
    assert_eq!(reply_to.thread, None);
}

/// Any other command for this app is the user talking to the agent; one with
/// nothing after it says nothing.
#[test]
fn another_slash_command_sends_its_text_and_an_empty_one_is_dropped() {
    let (event, _) = decode(&form("/ask", "what is up", "D0DM")).expect("carried");
    assert_eq!(event.command, None);
    assert_eq!(event.text.as_deref(), Some("what is up"));
    assert!(decode(&form("/ask", "  ", "D0DM")).is_none());
    assert!(decode(b"not=a&command=form").is_none(), "missing fields");
}
