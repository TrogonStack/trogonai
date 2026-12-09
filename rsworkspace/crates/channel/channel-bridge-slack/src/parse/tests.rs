use super::{SlackDecoder, SlackTarget, strip_mentions_of};
use channel_slack::{SlackChannelId, SlackTs};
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
    let decoder = SlackDecoder {
        bot: PlatformUserId::new(BOT).expect("bot"),
        account: &account,
        triggers: &triggers,
        clock: FixedEpochClock::from_secs(1_700_000_123),
    };
    decoder.place(body)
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

/// Each thread in a channel is its own conversation: a mention that starts one
/// is keyed on its own message, and every later mention in that thread lands
/// in the same conversation, while another thread does not.
#[test]
fn each_channel_thread_is_its_own_conversation() {
    let opener = event(serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42",
        "text": "<@UBOT> first", "ts": "1700000000.000100",
    }));
    let follow_up = event(serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U7",
        "text": "<@UBOT> and then", "ts": "1700000000.000500", "thread_ts": "1700000000.000100",
    }));
    let elsewhere = event(serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42",
        "text": "<@UBOT> unrelated", "ts": "1700000000.000900",
    }));

    let (opener, _) = decode(&opener).expect("carried");
    let (follow_up, _) = decode(&follow_up).expect("carried");
    let (elsewhere, _) = decode(&elsewhere).expect("carried");
    assert_eq!(
        opener.thread.as_ref().map(trogon_channel::ThreadRef::as_str),
        Some("1700000000000100")
    );
    assert_eq!(
        opener.conversation_key(),
        follow_up.conversation_key(),
        "one thread, one conversation"
    );
    assert_ne!(
        opener.conversation_key(),
        elsewhere.conversation_key(),
        "a new thread is a new one"
    );
    assert_eq!(
        opener.endpoint, elsewhere.endpoint,
        "though both are the channel's, for access"
    );
}

/// A direct message is one conversation unless the user opens a thread in it.
#[test]
fn a_direct_message_has_no_thread_unless_one_is_opened() {
    let (plain, _) = decode(&event(direct("U42", "hi"))).expect("carried");
    assert_eq!(plain.thread, None);

    let mut threaded = direct("U42", "in a thread");
    threaded["thread_ts"] = "1700000000.000001".into();
    let (threaded, _) = decode(&event(threaded)).expect("carried");
    assert_eq!(
        threaded.thread.as_ref().map(trogon_channel::ThreadRef::as_str),
        Some("1700000000000001")
    );
}

fn shared_file(id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": "report.pdf", "mimetype": "application/pdf", "size": 2048, "mode": "hosted",
        "url_private": format!("https://files.slack.com/files-pri/T1-{id}/report.pdf"),
        "url_private_download": format!("https://files.slack.com/files-pri/T1-{id}/download/report.pdf"),
    })
}

/// A file shared in a direct message, with no words, is still something said
/// to the bot: it arrives as a `file_share` message and is announced by the
/// file's id, the handle the downloader records it under.
#[test]
fn a_file_alone_in_a_direct_message_is_carried() {
    let mut dm = direct("U42", "");
    dm["subtype"] = "file_share".into();
    dm["files"] = serde_json::json!([shared_file("F0FILE")]);
    let (event, _) = decode(&event(dm)).expect("carried");
    assert_eq!(event.text, None);
    let handles: Vec<_> = event
        .attachments
        .iter()
        .map(|attachment| attachment.platform_ref.as_str().to_string())
        .collect();
    assert_eq!(handles, ["F0FILE"]);
    assert_eq!(event.attachments[0].size, Some(2048));
}

/// A mention that carries a file keeps both its words and the file.
#[test]
fn a_mention_with_a_file_keeps_its_words_and_the_file() {
    let mention = serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42", "text": "<@UBOT> summarize this",
        "ts": "1700000000.000100", "files": [shared_file("F0FILE")],
    });
    let (event, _) = decode(&event(mention)).expect("carried");
    assert_eq!(event.text.as_deref(), Some("summarize this"));
    assert_eq!(event.attachments.len(), 1);
}
