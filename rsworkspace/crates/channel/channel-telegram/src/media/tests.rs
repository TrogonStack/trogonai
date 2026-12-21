use super::media_of;
use teloxide::types::Message;
use trogon_channel::AttachmentKind;

fn message(media: serde_json::Value) -> Message {
    let envelope = serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": { "id": 42, "type": "private", "first_name": "Test" },
        "from": { "id": 42, "is_bot": false, "first_name": "Test" },
    });
    serde_json::from_value(with(envelope, media)).expect("a Telegram message")
}

fn file(id: &str, size: u32) -> serde_json::Value {
    serde_json::json!({ "file_id": id, "file_unique_id": format!("u-{id}"), "file_size": size })
}

fn with(mut base: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
    base.as_object_mut()
        .expect("object")
        .extend(extra.as_object().expect("object").clone());
    base
}

#[test]
fn a_photo_is_its_largest_size_and_a_jpeg() {
    let small = with(file("small", 10), serde_json::json!({ "width": 90, "height": 90 }));
    let large = with(file("large", 900), serde_json::json!({ "width": 1280, "height": 960 }));
    let medium = with(file("medium", 100), serde_json::json!({ "width": 320, "height": 240 }));
    let media = media_of(&message(serde_json::json!({ "photo": [small, large, medium] })))
        .expect("a photo is media")
        .expect("named");

    assert_eq!(media.kind, AttachmentKind::Image);
    assert_eq!(media.platform_ref.as_str(), "large");
    assert_eq!(media.mime.as_str(), "image/jpeg");
    assert_eq!(media.size, Some(900));
}

#[test]
fn a_document_keeps_its_own_type_and_falls_back_to_bytes_without_one() {
    let typed = message(serde_json::json!({
        "document": with(file("doc", 5), serde_json::json!({ "mime_type": "application/pdf" }))
    }));
    let media = media_of(&typed).expect("media").expect("named");
    assert_eq!(media.kind, AttachmentKind::Document);
    assert_eq!(
        (media.platform_ref.as_str(), media.mime.as_str(), media.size),
        ("doc", "application/pdf", Some(5))
    );

    let untyped = message(serde_json::json!({ "document": file("raw", 7) }));
    assert_eq!(
        media_of(&untyped).expect("media").expect("named").mime.as_str(),
        "application/octet-stream"
    );
}

#[test]
fn a_voice_note_and_a_video_note_are_media_but_text_is_not() {
    let voice = message(serde_json::json!({
        "voice": with(file("voice", 3), serde_json::json!({ "duration": 2, "mime_type": "audio/ogg" }))
    }));
    let voice = media_of(&voice).expect("media").expect("named");
    assert_eq!((voice.kind, voice.mime.as_str()), (AttachmentKind::Voice, "audio/ogg"));

    let note = message(serde_json::json!({
        "video_note": with(file("note", 4), serde_json::json!({ "length": 240, "duration": 2 }))
    }));
    let note = media_of(&note).expect("media").expect("named");
    assert_eq!((note.kind, note.mime.as_str()), (AttachmentKind::Video, "video/mp4"));

    assert!(media_of(&message(serde_json::json!({ "text": "hi" }))).is_none());
}

/// Telegram may leave a file's size out, which is not a size of its own.
#[test]
fn a_file_telegram_gives_no_size_for_has_none() {
    let unsized_file = serde_json::json!({ "file_id": "doc", "file_unique_id": "u-doc" });
    let media = media_of(&message(serde_json::json!({ "document": unsized_file })))
        .expect("media")
        .expect("named");
    assert_eq!(media.size, None);
}
