use super::*;
use channel_acp_port::sender_endpoint;

fn account() -> ChannelAccount {
    ChannelAccount::new("telegram", "mybot").expect("valid account")
}

/// The bridge parses updates the same way the pipeline does: bytes off the
/// wire, not a pre-built `serde_json::Value`. `teloxide`'s nested
/// `flatten`/`untagged` types round-trip through the streaming deserializer
/// but not through `Value`, so building the fixture this way is required, not
/// stylistic.
fn update_from(body: serde_json::Value) -> Update {
    let bytes = serde_json::to_vec(&body).expect("serialize update");
    serde_json::from_slice(&bytes).expect("deserialize update")
}

fn message_update(chat_id: i64, user_id: u64, text: &str) -> Update {
    update_from(serde_json::json!({
        "update_id": 1,
        "message": {
            "message_id": 1,
            "date": 1_700_000_000,
            "chat": { "id": chat_id, "type": "private", "first_name": "Test" },
            "from": { "id": user_id, "is_bot": false, "first_name": "Test" },
            "text": text,
        }
    }))
}

/// A photo, which is where Telegram files the sender's words under `caption`
/// rather than `text`. The caption is omitted entirely when there is none, which
/// is a bare photo: media with nothing said about it.
fn photo_update(chat_id: i64, user_id: u64, caption: Option<&str>) -> Update {
    let mut message = serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": { "id": chat_id, "type": "private", "first_name": "Test" },
        "from": { "id": user_id, "is_bot": false, "first_name": "Test" },
        "photo": [{
            "file_id": "photo-file-id",
            "file_unique_id": "photo-unique-id",
            "width": 320,
            "height": 320,
            "file_size": 3452,
        }],
    });
    if let Some(caption) = caption {
        message["caption"] = serde_json::json!(caption);
    }
    update_from(serde_json::json!({ "update_id": 1, "message": message }))
}

/// A caption is the user talking, so it reaches the agent as the message text and
/// is read for a trigger like any other sentence. The photo travels beside it as
/// an attachment naming its handle, never its bytes: redeeming the handle is the
/// downloader's (ADR#0044).
#[test]
fn a_captioned_photo_carries_the_caption_and_announces_the_photo() {
    let triggers = CommandTriggers::default();

    let update = photo_update(42, 42, Some("what does this say?"));
    let event = inbound_event(&update, &account(), &triggers).expect("event");
    assert_eq!(event.text.as_deref(), Some("what does this say?"));
    assert!(event.command.is_none());
    let [photo] = event.attachments.as_slice() else {
        panic!("one attachment, got {:?}", event.attachments)
    };
    assert_eq!(photo.kind, trogon_channel::AttachmentKind::Image);
    assert_eq!(photo.platform_ref.as_str(), "photo-file-id");
    assert_eq!((photo.mime.as_str(), photo.size), ("image/jpeg", Some(3452)));

    let update = photo_update(42, 42, Some("/new read this one"));
    let event = inbound_event(&update, &account(), &triggers).expect("event");
    assert_eq!(event.command, Some(trogon_channel::Command::NewSession));
    assert_eq!(event.text.as_deref(), Some("read this one"));
    assert_eq!(event.attachments.len(), 1);
}

/// A photo with nothing said about it is still the user talking: it reaches the
/// agent as an attachment with no text, rather than vanishing as it did when
/// only words were carried.
#[test]
fn a_photo_with_no_caption_is_an_attachment_without_text() {
    let update = photo_update(42, 42, None);
    let event = inbound_event(&update, &account(), &CommandTriggers::default()).expect("event");
    assert!(event.text.is_none());
    assert!(event.command.is_none());
    assert_eq!(event.attachments.len(), 1);
    assert!(event.has_content());
}

/// `inbound_event` only carries `UpdateKind::Message`. An edit is a real update
/// kind the raw stream keeps for later, and it must come back as `None` here
/// rather than being misread as a fresh message.
#[test]
fn an_edited_message_update_yields_no_inbound_event() {
    let update = update_from(serde_json::json!({
        "update_id": 1,
        "edited_message": {
            "message_id": 1,
            "date": 1_700_000_000,
            "chat": { "id": 42, "type": "private", "first_name": "Test" },
            "from": { "id": 42, "is_bot": false, "first_name": "Test" },
            "text": "edited",
        }
    }));

    let triggers = CommandTriggers::default();
    assert!(inbound_event(&update, &account(), &triggers).is_none());
}

/// A group chat is numbered negatively, and that minus sign has to survive into
/// the endpoint: a peer token is what the principal lookup is keyed by, so a
/// mangled one authorizes nobody.
#[test]
fn a_group_chats_negative_id_reaches_the_endpoint_intact() {
    let update = message_update(-1_001_234_567_890, 42, "hello");
    let triggers = CommandTriggers::default();
    let event = inbound_event(&update, &account(), &triggers).expect("event");

    assert_eq!(event.endpoint.peer(), "-1001234567890");
    assert_eq!(event.endpoint.kv_key(), "telegram.mybot.-1001234567890");
}

/// The whole reason `sender_endpoint` exists: a group chat is one endpoint
/// shared by everyone in it, so its peer must be the sender's id and never the
/// chat's, or authorizing the chat would silently authorize the wrong party.
#[test]
fn sender_endpoint_peer_is_the_sender_not_the_chat() {
    let update = message_update(999, 42, "hello");
    let triggers = CommandTriggers::default();
    let event = inbound_event(&update, &account(), &triggers).expect("event");

    let endpoint = sender_endpoint(&account(), &event.sender);
    assert_eq!(endpoint.peer(), "42");
    assert_ne!(endpoint.peer(), event.endpoint.peer());
}

/// A file sent as part of an album says which, and one sent alone says none.
#[test]
fn a_photo_in_an_album_names_the_album() {
    let alone = photo_update(42, 42, None);
    let grouped = update_from(serde_json::json!({
        "update_id": 1,
        "message": {
            "message_id": 1,
            "date": 1_700_000_000,
            "chat": { "id": 42, "type": "private", "first_name": "Test" },
            "from": { "id": 42, "is_bot": false, "first_name": "Test" },
            "media_group_id": "album-1",
            "photo": [{ "file_id": "p", "file_unique_id": "u-p", "width": 1, "height": 1, "file_size": 1 }],
        }
    }));
    let album_of = |update| {
        inbound_event(update, &account(), &CommandTriggers::default())
            .expect("event")
            .album
    };

    assert_eq!(album_of(&alone), None);
    assert_eq!(album_of(&grouped), Some(AlbumRef::new("album-1").expect("album")));
}
