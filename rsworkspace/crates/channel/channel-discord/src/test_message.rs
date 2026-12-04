//! A `MESSAGE_CREATE` as the gateway publishes it, for tests.

use twilight_model::channel::Message;

pub const BOT: u64 = 900;
pub const USER: u64 = 42;
pub const DM_CHANNEL: u64 = 7001;
pub const GUILD_CHANNEL: u64 = 8001;

/// Who wrote a test message, and where.
pub struct Shape {
    pub guild: bool,
    pub author_is_bot: bool,
    pub mentions_bot: bool,
}

/// A message of `shape` carrying `attachments` and `flags`, parsed from
/// Discord's own JSON, snowflakes as strings, as the pipeline parses it.
pub fn message(shape: Shape, attachments: serde_json::Value, flags: u64) -> Message {
    let mut body = serde_json::json!({
        "id": "1234",
        "channel_id": if shape.guild { GUILD_CHANNEL.to_string() } else { DM_CHANNEL.to_string() },
        "author": {
            "id": USER.to_string(),
            "username": "pat",
            "global_name": "Pat",
            "discriminator": "0",
            "avatar": null,
            "bot": shape.author_is_bot,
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
        "flags": flags,
    });
    if shape.guild {
        body["guild_id"] = serde_json::json!("5001");
    }
    if shape.mentions_bot {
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

/// A message of `shape` with no files.
pub fn plain(shape: Shape) -> Message {
    message(shape, serde_json::json!([]), 0)
}
