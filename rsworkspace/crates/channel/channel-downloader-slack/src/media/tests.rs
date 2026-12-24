use channel_downloader::ParseMedia;
use trogon_channel::{PlatformUserId, SafeToken};

use super::SlackMedia;

fn media() -> SlackMedia {
    SlackMedia {
        bot: PlatformUserId::new("UBOT").expect("bot"),
    }
}

fn shared_file(id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "mimetype": "image/png", "size": 10, "mode": "hosted",
        "url_private": format!("https://files.slack.com/files-pri/T1-{id}/a.png"),
    })
}

fn callback(event: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "type": "event_callback", "event": event })).expect("serialize")
}

fn direct(files: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type": "message", "subtype": "file_share", "channel": "D0DM", "channel_type": "im",
        "user": "U42", "ts": "1700000000.000100", "files": files,
    })
}

/// A file in a direct message is filed under the user, as the bridge keys the
/// conversation, and fetched from its private URL.
#[tokio::test]
async fn a_file_in_a_direct_message_is_the_users() {
    let message = media()
        .media(&callback(direct(serde_json::json!([shared_file("F1")]))))
        .await
        .expect("infallible")
        .expect("has media");
    assert_eq!(message.chat, SafeToken::new("U42").expect("peer"));
    assert_eq!(message.sender, Some(PlatformUserId::new("U42").expect("user")));
    assert_eq!(message.files.len(), 1);
    assert_eq!(message.files[0].attachment.platform_ref.as_str(), "F1");
    assert_eq!(message.files[0].source, "https://files.slack.com/files-pri/T1-F1/a.png");
}

/// A file mentioned to the bot in a channel is the channel's.
#[tokio::test]
async fn a_file_in_a_mention_is_the_channels() {
    let mention = serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "user": "U42", "text": "<@UBOT> look",
        "ts": "1700000000.000100", "files": [shared_file("F1")],
    });
    let message = media()
        .media(&callback(mention))
        .await
        .expect("infallible")
        .expect("has media");
    assert_eq!(message.chat, SafeToken::new("C0CHAN").expect("peer"));
}

/// What the bridge does not carry is not fetched: a channel message that does
/// not mention the bot, a bot's post, a message with no file, a body that is
/// not an event.
#[tokio::test]
async fn what_the_bridge_does_not_carry_has_no_media() {
    let mut in_a_channel = direct(serde_json::json!([shared_file("F1")]));
    in_a_channel["channel_type"] = serde_json::json!("channel");
    let mut from_a_bot = direct(serde_json::json!([shared_file("F1")]));
    from_a_bot["bot_id"] = serde_json::json!("B1");
    let bodies = [
        callback(in_a_channel),
        callback(from_a_bot),
        callback(direct(serde_json::json!([]))),
        b"not json".to_vec(),
    ];
    for body in bodies {
        let none = media().media(&body).await.expect("infallible");
        assert!(none.is_none(), "{}", String::from_utf8_lossy(&body));
    }
}
