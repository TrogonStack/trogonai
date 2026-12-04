use channel_downloader::ParseMedia;
use trogon_channel::{AttachmentKind, PlatformUserId, SafeToken};

use super::TelegramMedia;

/// A message from user `from` in `chat` carrying `content` in `field`.
fn update(chat: serde_json::Value, from: i64, field: &str, content: serde_json::Value) -> Vec<u8> {
    let mut message = serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": chat,
        "from": { "id": from, "is_bot": false, "first_name": "Test" },
    });
    message[field] = content;
    serde_json::to_vec(&serde_json::json!({ "update_id": 1, "message": message })).expect("serialize update")
}

fn document() -> serde_json::Value {
    serde_json::json!({
        "file_id": "doc-1",
        "file_unique_id": "u-doc-1",
        "file_size": 8,
        "mime_type": "application/pdf",
    })
}

/// A group file is filed under the group, and names its sender, whom the
/// bridge may let open the group.
#[tokio::test]
async fn a_file_is_read_with_its_chat_and_its_sender() {
    let group = serde_json::json!({ "id": -100, "type": "group", "title": "Test" });
    let message = TelegramMedia
        .media(&update(group, 42, "document", document()))
        .await
        .expect("infallible")
        .expect("a file");

    assert_eq!(message.chat, SafeToken::from(-100_i64));
    assert_eq!(message.sender, Some(PlatformUserId::from(42_u64)));
    let [file] = message.files.as_slice() else {
        panic!("{:?}", message.files);
    };
    assert_eq!(file.source, "doc-1", "a file_id is redeemed as it is");
    let attachment = &file.attachment;
    assert_eq!(attachment.kind, AttachmentKind::Document);
    assert_eq!(attachment.platform_ref.as_str(), "doc-1");
    assert_eq!(attachment.size, Some(8));
}

/// Text, anything that is not a message, and a body that is not an update
/// carry no file.
#[tokio::test]
async fn what_carries_no_file_is_none() {
    let direct = serde_json::json!({ "id": 42, "type": "private", "first_name": "Test" });
    for body in [
        update(direct, 42, "text", serde_json::json!("no file here")),
        serde_json::to_vec(&serde_json::json!({ "update_id": 2, "poll": null })).expect("serialize"),
        b"not json".to_vec(),
    ] {
        assert!(TelegramMedia.media(&body).await.expect("infallible").is_none());
    }
}
