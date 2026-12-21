use super::*;
use channel_acp_port::sender_endpoint;
use std::collections::HashMap;
use trogon_channel::Command;
use trogon_channel::SafeToken;

const BOT: u64 = 900;
const USER: u64 = 42;
const DM_CHANNEL: u64 = 7001;
const GUILD_CHANNEL: u64 = 8001;

fn account() -> ChannelAccount {
    ChannelAccount::new("discord", "mybot").expect("valid account")
}

fn bot() -> Id<UserMarker> {
    Id::new(BOT)
}

/// A `MESSAGE_CREATE` body as the gateway publishes it: Discord's own JSON,
/// snowflakes as strings. Parsed from bytes, as the pipeline does.
fn message(content: &str, guild: bool, author_is_bot: bool, mentions_bot: bool) -> Message {
    let mut body = serde_json::json!({
        "id": "1234",
        "channel_id": if guild { GUILD_CHANNEL.to_string() } else { DM_CHANNEL.to_string() },
        "author": {
            "id": USER.to_string(),
            "username": "pat",
            "global_name": "Pat",
            "discriminator": "0",
            "avatar": null,
            "bot": author_is_bot,
        },
        "content": content,
        "timestamp": "2026-11-20T10:00:00.000000+00:00",
        "edited_timestamp": null,
        "tts": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "attachments": [],
        "embeds": [],
        "pinned": false,
        "type": 0,
    });
    if guild {
        body["guild_id"] = serde_json::json!("5001");
    }
    if mentions_bot {
        body["mentions"] = serde_json::json!([{
            "id": BOT.to_string(),
            "username": "trogon",
            "discriminator": "0",
            "avatar": null,
            "bot": true,
            "public_flags": 0,
        }]);
    }
    let bytes = serde_json::to_vec(&body).expect("serialize");
    serde_json::from_slice(&bytes).expect("a MESSAGE_CREATE body deserializes")
}

#[test]
fn a_direct_message_is_keyed_on_the_user_and_answered_in_the_dm_channel() {
    let inbound = inbound(
        &message("fix the build", false, false, false),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    )
    .expect("carried");

    assert_eq!(inbound.event.endpoint.peer(), USER.to_string());
    assert_eq!(inbound.reply_to.get(), DM_CHANNEL);
    assert_eq!(inbound.event.text.as_deref(), Some("fix the build"));
    assert_eq!(inbound.event.sender.display_name, "Pat");
    assert_eq!(inbound.event.message_ref.as_str(), "1234");
}

#[test]
fn a_guild_message_that_mentions_the_bot_is_keyed_on_the_channel_without_the_mention() {
    let inbound = inbound(
        &message(&format!("<@{BOT}> fix the build"), true, false, true),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    )
    .expect("carried");

    assert_eq!(inbound.event.endpoint.peer(), GUILD_CHANNEL.to_string());
    assert_eq!(inbound.reply_to.get(), GUILD_CHANNEL);
    assert_eq!(inbound.event.text.as_deref(), Some("fix the build"));
}

#[test]
fn the_nickname_mention_form_is_stripped_too() {
    let inbound = inbound(
        &message(&format!("<@!{BOT}> hi"), true, false, true),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    )
    .expect("carried");

    assert_eq!(inbound.event.text.as_deref(), Some("hi"));
}

#[test]
fn a_guild_message_that_does_not_mention_the_bot_is_not_carried() {
    let carried = inbound(
        &message("just chatting", true, false, false),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    );
    assert!(carried.is_none());
}

#[test]
fn messages_from_bots_are_never_carried() {
    let carried = inbound(
        &message("echo", false, true, false),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    );
    assert!(carried.is_none());
}

#[test]
fn a_bare_mention_with_nothing_said_is_not_carried() {
    let carried = inbound(
        &message(&format!("<@{BOT}>"), true, false, true),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    );
    assert!(carried.is_none());
}

#[test]
fn a_new_session_trigger_is_read_as_a_command() {
    let inbound = inbound(
        &message("/new", false, false, false),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    )
    .expect("carried");

    assert_eq!(inbound.event.command, Some(Command::NewSession));
    assert_eq!(inbound.event.text, None);
}

#[test]
fn the_sender_endpoint_is_the_user_even_in_a_guild_channel() {
    let inbound = inbound(
        &message(&format!("<@{BOT}> hi"), true, false, true),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    )
    .expect("carried");

    let sender = sender_endpoint(&account(), &inbound.event.sender);
    assert_eq!(sender.peer(), USER.to_string());
    assert_ne!(sender, inbound.event.endpoint);
}

const THREAD_CHANNEL: u64 = 8100;

/// A message in a thread of a guild channel is keyed as that channel plus the
/// thread: the channel's access, a conversation of its own, the reply in the
/// thread.
#[test]
fn a_thread_message_is_keyed_on_its_parent_channel_and_answered_in_the_thread() {
    let mut in_thread = message(&format!("<@{BOT}> look at this"), true, false, true);
    in_thread.channel_id = Id::new(THREAD_CHANNEL);
    let inbound = inbound(
        &in_thread,
        bot(),
        &account(),
        &CommandTriggers::default(),
        Some(Id::new(GUILD_CHANNEL)),
    )
    .expect("carried");

    assert_eq!(
        inbound.event.endpoint,
        account().endpoint_for(&SafeToken::from(GUILD_CHANNEL)),
        "the parent channel's endpoint, so its access"
    );
    assert_eq!(
        inbound.event.thread.as_ref().map(trogon_channel::ThreadRef::as_str),
        Some(THREAD_CHANNEL.to_string().as_str())
    );
    assert_eq!(inbound.reply_to, Id::new(THREAD_CHANNEL), "answered in the thread");
}

/// Answers thread lookups from a fixed table, counting them, and failing for a
/// channel it is told to.
#[derive(Default)]
struct Channels {
    threads: HashMap<u64, u64>,
    failing: Option<u64>,
    lookups: std::cell::Cell<u32>,
}

#[derive(Debug, thiserror::Error)]
#[error("lookup refused")]
struct LookupRefusedError;

impl channel_discord::ThreadParent for Channels {
    type Error = LookupRefusedError;

    async fn thread_parent(&self, channel: Id<ChannelMarker>) -> Result<Option<Id<ChannelMarker>>, Self::Error> {
        self.lookups.set(self.lookups.get() + 1);
        if self.failing == Some(channel.get()) {
            return Err(LookupRefusedError);
        }
        Ok(self.threads.get(&channel.get()).map(|parent| Id::new(*parent)))
    }
}

fn body(message: &Message) -> Vec<u8> {
    serde_json::to_vec(message).expect("serialize")
}

/// A thread is looked up once, then read from the cache for every later
/// message in it.
#[tokio::test]
async fn a_threads_parent_is_looked_up_once() {
    let (account, triggers) = (account(), CommandTriggers::default());
    let channels = Channels {
        threads: HashMap::from([(THREAD_CHANNEL, GUILD_CHANNEL)]),
        ..Channels::default()
    };
    let decoder = DiscordDecoder::new(bot(), &account, &triggers, channels);
    let mut in_thread = message(&format!("<@{BOT}> hello"), true, false, true);
    in_thread.channel_id = Id::new(THREAD_CHANNEL);

    for _ in 0..3 {
        let (event, reply_to) = decoder
            .decode(&body(&in_thread))
            .await
            .expect("placed")
            .expect("carried");
        assert_eq!(event.endpoint, account.endpoint_for(&SafeToken::from(GUILD_CHANNEL)));
        assert_eq!(reply_to, Id::new(THREAD_CHANNEL));
    }
    assert_eq!(decoder.placement.channels().lookups.get(), 1);
}

/// Nothing is looked up for a message that is not carried anyway, nor for a
/// direct message, which has no threads.
#[tokio::test]
async fn messages_that_need_no_lookup_cost_none() {
    let (account, triggers) = (account(), CommandTriggers::default());
    let decoder = DiscordDecoder::new(bot(), &account, &triggers, Channels::default());
    let dropped = decoder.decode(&body(&message("no mention", true, false, false))).await;
    assert!(matches!(dropped, Ok(None)));
    let bare = format!("<@{BOT}>");
    let bare = decoder.decode(&body(&message(&bare, true, false, true))).await;
    assert!(matches!(bare, Ok(None)), "a bare mention says nothing");
    let direct = decoder.decode(&body(&message("hi", false, false, false))).await;
    assert!(matches!(direct, Ok(Some(_))));
    assert_eq!(decoder.placement.channels().lookups.get(), 0);
}

/// Whether a channel is a thread decides where its message belongs, so a
/// failed lookup is a failure (left for redelivery) rather than a guess. After
/// one, lookups pause for a while, so an unreachable Discord costs each
/// message a quick failure instead of a timeout; then they resume.
#[tokio::test(start_paused = true)]
async fn a_failed_lookup_fails_the_message_and_pauses_lookups_for_a_while() {
    let (account, triggers) = (account(), CommandTriggers::default());
    let channels = Channels {
        failing: Some(GUILD_CHANNEL),
        ..Channels::default()
    };
    let decoder = DiscordDecoder::new(bot(), &account, &triggers, channels);
    let mention = body(&message(&format!("<@{BOT}> hi"), true, false, true));

    assert!(matches!(decoder.decode(&mention).await, Err(PlaceError::Lookup(_))));
    assert!(matches!(decoder.decode(&mention).await, Err(PlaceError::CoolingDown)));
    assert_eq!(
        decoder.placement.channels().lookups.get(),
        1,
        "not asked again while cooling down"
    );

    tokio::time::advance(channel_discord::constants::THREAD_LOOKUP_COOLDOWN).await;
    assert!(matches!(decoder.decode(&mention).await, Err(PlaceError::Lookup(_))));
    assert_eq!(
        decoder.placement.channels().lookups.get(),
        2,
        "asked again once it has passed"
    );
}

/// The first lookup fails only once a second one has been answered, as when
/// two messages of one channel are admitted together and Discord refuses one.
#[derive(Default)]
struct RefusesTheFirst {
    lookups: std::cell::Cell<u32>,
    answered: tokio::sync::Notify,
}

impl channel_discord::ThreadParent for RefusesTheFirst {
    type Error = LookupRefusedError;

    async fn thread_parent(&self, _: Id<ChannelMarker>) -> Result<Option<Id<ChannelMarker>>, Self::Error> {
        let earlier = self.lookups.replace(self.lookups.get() + 1);
        if earlier == 0 {
            self.answered.notified().await;
            return Err(LookupRefusedError);
        }
        self.answered.notify_one();
        Ok(Some(Id::new(GUILD_CHANNEL)))
    }
}

/// A lookup that fails after another answered the same question takes that
/// answer: its message is placed, and lookups of other channels go on.
#[tokio::test(start_paused = true)]
async fn a_lookup_that_fails_after_another_was_answered_uses_its_answer() {
    let (account, triggers) = (account(), CommandTriggers::default());
    let decoder = DiscordDecoder::new(bot(), &account, &triggers, RefusesTheFirst::default());
    let mut in_thread = message(&format!("<@{BOT}> hello"), true, false, true);
    in_thread.channel_id = Id::new(THREAD_CHANNEL);
    let in_thread = body(&in_thread);

    let (refused, answered) = tokio::join!(decoder.decode(&in_thread), decoder.decode(&in_thread));
    assert_eq!(decoder.placement.channels().lookups.get(), 2, "both asked");
    for placed in [refused, answered] {
        let (event, _) = placed.expect("placed").expect("carried");
        assert_eq!(event.endpoint, account.endpoint_for(&SafeToken::from(GUILD_CHANNEL)));
    }

    let elsewhere = body(&message(&format!("<@{BOT}> hi"), true, false, true));
    assert!(
        matches!(decoder.decode(&elsewhere).await, Ok(Some(_))),
        "not cooling down"
    );
}

/// `message`, carrying one PDF with attachment id 555.
fn with_file(message: &Message) -> Message {
    let mut body = serde_json::to_value(message).expect("serialize");
    body["attachments"] = serde_json::json!([{
        "id": "555",
        "filename": "report.pdf",
        "content_type": "application/pdf",
        "size": 2048,
        "url": "https://cdn.discordapp.com/attachments/8001/555/report.pdf?ex=1&is=2&hm=3",
        "proxy_url": "https://media.discordapp.net/attachments/8001/555/report.pdf",
    }]);
    serde_json::from_value(body).expect("a MESSAGE_CREATE body deserializes")
}

/// A file sent to the bot with no words is carried, as on Telegram, and
/// announced under its attachment id, the handle the downloader records it by.
#[test]
fn a_file_with_no_words_is_carried_and_announced_by_its_attachment_id() {
    let inbound = inbound(
        &with_file(&message(&format!("<@{BOT}>"), true, false, true)),
        bot(),
        &account(),
        &CommandTriggers::default(),
        None,
    )
    .expect("carried");

    assert_eq!(inbound.event.text, None);
    let [attachment] = inbound.event.attachments.as_slice() else {
        panic!("{:?}", inbound.event.attachments);
    };
    assert_eq!(attachment.platform_ref.as_str(), "555");
    assert_eq!(attachment.mime.as_str(), "application/pdf");
    assert_eq!(attachment.size, Some(2048));
}

/// Neither words nor a file is nothing said, and a file in a guild channel
/// not meant for the bot is not carried any more than its words would be.
#[test]
fn a_file_is_carried_only_where_words_would_be() {
    let bare = message(&format!("<@{BOT}>"), true, false, true);
    assert!(inbound(&bare, bot(), &account(), &CommandTriggers::default(), None).is_none());
    let unaddressed = with_file(&message("", true, false, false));
    assert!(inbound(&unaddressed, bot(), &account(), &CommandTriggers::default(), None).is_none());
}
