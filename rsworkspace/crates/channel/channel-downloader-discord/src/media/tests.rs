use std::cell::Cell;

use channel_discord::{PlaceError, ThreadParent, ThreadPlacement};
use channel_downloader::ParseMedia;
use trogon_channel::{PlatformUserId, SafeToken};
use twilight_model::id::Id;
use twilight_model::id::marker::ChannelMarker;

use super::DiscordMedia;

const BOT: u64 = 900;
const USER: u64 = 42;
const GUILD_CHANNEL: u64 = 8001;
const PARENT: u64 = 6001;

#[derive(Debug, thiserror::Error)]
#[error("lookup refused")]
struct LookupRefusedError;

/// Says every guild channel is a thread of [`PARENT`], or refuses, counting.
struct Channels {
    refuse: bool,
    lookups: Cell<u32>,
}

impl ThreadParent for Channels {
    type Error = LookupRefusedError;

    async fn thread_parent(&self, _: Id<ChannelMarker>) -> Result<Option<Id<ChannelMarker>>, Self::Error> {
        self.lookups.set(self.lookups.get() + 1);
        if self.refuse {
            return Err(LookupRefusedError);
        }
        Ok(Some(Id::new(PARENT)))
    }
}

fn media(refuse: bool) -> DiscordMedia<Channels> {
    DiscordMedia {
        bot: Id::new(BOT),
        placement: ThreadPlacement::new(Channels {
            refuse,
            lookups: Cell::new(0),
        }),
    }
}

/// A `MESSAGE_CREATE`, mentioning the bot when `mention` is set, carrying
/// `attachments`.
fn body(guild: bool, mention: bool, author_is_bot: bool, attachments: serde_json::Value) -> Vec<u8> {
    let mut message = serde_json::json!({
        "id": "1234",
        "channel_id": if guild { GUILD_CHANNEL.to_string() } else { "7001".to_string() },
        "author": {
            "id": USER.to_string(),
            "username": "pat",
            "discriminator": "0",
            "avatar": null,
            "bot": author_is_bot,
        },
        "content": "",
        "timestamp": "2026-11-20T10:00:00.000000+00:00",
        "edited_timestamp": null,
        "tts": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "attachments": attachments,
        "embeds": [],
        "pinned": false,
        "type": 0,
    });
    if guild {
        message["guild_id"] = serde_json::json!("5001");
    }
    if mention {
        message["mentions"] = serde_json::json!([{
            "id": BOT.to_string(),
            "username": "trogon",
            "discriminator": "0",
            "avatar": null,
            "bot": true,
            "public_flags": 0,
        }]);
    }
    serde_json::to_vec(&message).expect("serialize")
}

fn pdf(id: &str) -> serde_json::Value {
    serde_json::json!([{
        "id": id,
        "filename": "report.pdf",
        "content_type": "application/pdf",
        "size": 8,
        "url": format!("https://cdn.discordapp.com/attachments/7001/{id}/report.pdf?ex=1"),
        "proxy_url": format!("https://media.discordapp.net/attachments/7001/{id}/report.pdf"),
    }])
}

/// A DM's file is the author's, fetched from the URL the message carried and
/// recorded by its attachment id; a DM needs no lookup.
#[tokio::test]
async fn a_direct_messages_file_is_filed_under_its_author() {
    let media = media(false);
    let message = media
        .media(&body(false, false, false, pdf("555")))
        .await
        .expect("placed")
        .expect("a file");

    assert_eq!(message.chat, SafeToken::from(USER));
    assert_eq!(message.sender, Some(PlatformUserId::from(USER)));
    let [file] = message.files.as_slice() else {
        panic!("{:?}", message.files);
    };
    assert_eq!(file.attachment.platform_ref.as_str(), "555");
    assert_eq!(
        file.source,
        "https://cdn.discordapp.com/attachments/7001/555/report.pdf?ex=1"
    );
    assert_eq!(media.placement.channels().lookups.get(), 0);
}

/// A file in a thread is filed under the thread's parent channel, as the
/// bridge files the thread's conversation.
#[tokio::test]
async fn a_threads_file_is_filed_under_its_parent_channel() {
    let message = media(false)
        .media(&body(true, true, false, pdf("556")))
        .await
        .expect("placed")
        .expect("a file");
    assert_eq!(message.chat, SafeToken::from(PARENT));
}

/// What the bridge does not carry is not fetched either, and costs no lookup:
/// a guild file not meant for the bot, a bot's file, a message with no file.
#[tokio::test]
async fn what_the_bridge_drops_is_not_fetched() {
    let media = media(false);
    for raw in [
        body(true, false, false, pdf("557")),
        body(false, false, true, pdf("558")),
        body(true, true, false, serde_json::json!([])),
        b"not json".to_vec(),
    ] {
        assert!(media.media(&raw).await.expect("no lookup").is_none());
    }
    assert_eq!(media.placement.channels().lookups.get(), 0);
}

/// A guild file whose channel cannot be placed this time is an error the
/// downloader retries, never a guess at the chat.
#[tokio::test]
async fn a_file_that_cannot_be_placed_is_left_for_another_try() {
    let placed = media(true).media(&body(true, true, false, pdf("559"))).await;
    assert!(
        matches!(placed, Err(PlaceError::Lookup(LookupRefusedError))),
        "{placed:?}"
    );
}
