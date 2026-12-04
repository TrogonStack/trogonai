use trogon_channel::{AttachmentKind, PlatformRef};

use super::attachments_of;
use crate::test_message::{Shape, message};

const DM: Shape = Shape {
    guild: false,
    author_is_bot: false,
    mentions_bot: false,
};

/// IS_VOICE_MESSAGE.
const VOICE: u64 = 1 << 13;

fn file(id: &str, content_type: Option<&str>, size: u64) -> serde_json::Value {
    let mut file = serde_json::json!({
        "id": id,
        "filename": "file",
        "size": size,
        "url": format!("https://cdn.discordapp.com/attachments/7001/{id}/file?ex=1&is=2&hm=3"),
        "proxy_url": format!("https://media.discordapp.net/attachments/7001/{id}/file"),
    });
    if let Some(content_type) = content_type {
        file["content_type"] = serde_json::json!(content_type);
    }
    file
}

/// Every file is named by its attachment id, the same in the bridge's
/// announcement and the downloader's record, and keeps the URL Discord serves
/// it from; the kind follows the media type.
#[test]
fn each_file_is_named_by_its_id_and_keeps_its_url() {
    let files = attachments_of(&message(
        DM,
        serde_json::json!([
            file("11", Some("image/png"), 3),
            file("12", Some("application/pdf"), 4),
            file("13", Some("video/mp4"), 5),
            file("14", Some("audio/mpeg"), 6),
        ]),
        0,
    ));
    let kinds: Vec<_> = files.iter().map(|file| file.attachment.kind).collect();
    assert_eq!(
        kinds,
        [
            AttachmentKind::Image,
            AttachmentKind::Document,
            AttachmentKind::Video,
            AttachmentKind::Audio
        ]
    );
    assert_eq!(files[0].attachment.platform_ref, PlatformRef::from(11_u64));
    assert_eq!(files[0].attachment.size, Some(3));
    assert_eq!(files[0].attachment.mime.as_str(), "image/png");
    assert_eq!(
        files[0].url,
        "https://cdn.discordapp.com/attachments/7001/11/file?ex=1&is=2&hm=3"
    );
}

/// A voice message is flagged on the message, not its file; a file with no
/// media type, or one that is not one, is untyped rather than dropped.
#[test]
fn a_voice_message_is_voice_and_an_untyped_file_is_still_a_file() {
    let voice = attachments_of(&message(
        DM,
        serde_json::json!([file("21", Some("audio/ogg"), 9)]),
        VOICE,
    ));
    assert_eq!(voice[0].attachment.kind, AttachmentKind::Voice);

    let untyped = attachments_of(&message(
        DM,
        serde_json::json!([file("22", None, 1), file("23", Some("not a type"), 1)]),
        0,
    ));
    assert_eq!(untyped.len(), 2);
    for file in &untyped {
        assert_eq!(file.attachment.kind, AttachmentKind::Document);
        assert_eq!(file.attachment.mime.as_str(), "application/octet-stream");
    }
}
