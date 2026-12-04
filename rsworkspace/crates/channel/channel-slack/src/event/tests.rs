use trogon_channel::{PlatformUserId, SafeToken};

use super::{SlackEvent, files_of};

const BOT: &str = "UBOT";

fn bot() -> PlatformUserId {
    PlatformUserId::new(BOT).expect("bot")
}

fn callback(event: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "type": "event_callback", "event": event })).expect("serialize")
}

fn parsed(event: serde_json::Value) -> SlackEvent {
    SlackEvent::from_callback(&callback(event))
        .expect("parses")
        .expect("an event callback")
}

fn direct() -> serde_json::Value {
    serde_json::json!({
        "type": "message", "channel": "D0DM", "channel_type": "im",
        "user": "U42", "text": "hello", "ts": "1700000000.000100",
    })
}

fn mention() -> serde_json::Value {
    serde_json::json!({
        "type": "app_mention", "channel": "C0CHAN", "channel_type": "channel",
        "user": "U42", "text": "<@UBOT> hello", "ts": "1700000000.000100",
    })
}

/// A direct message is the user's chat; a mention is the channel's.
#[test]
fn a_direct_message_is_the_users_chat_and_a_mention_the_channels() {
    let dm = parsed(direct()).addressed(&bot()).expect("speaks to the bot");
    assert!(!dm.in_channel);
    assert_eq!(dm.peer(), Some(SafeToken::new("U42").expect("peer")));

    let mention = parsed(mention()).addressed(&bot()).expect("speaks to the bot");
    assert!(mention.in_channel);
    assert_eq!(mention.peer(), Some(SafeToken::new("C0CHAN").expect("peer")));
}

/// A file shared in a direct message is still something the user said to the
/// bot; every other subtype is not.
#[test]
fn a_shared_file_speaks_and_other_subtypes_do_not() {
    let mut shared = direct();
    shared["subtype"] = serde_json::json!("file_share");
    assert!(parsed(shared).addressed(&bot()).is_some());

    for subtype in ["message_changed", "message_deleted", "channel_join", "bot_message"] {
        let mut other = direct();
        other["subtype"] = serde_json::json!(subtype);
        assert!(parsed(other).addressed(&bot()).is_none(), "{subtype}");
    }
}

#[test]
fn what_does_not_speak_to_the_bot_is_not_addressed() {
    let mut from_a_bot = direct();
    from_a_bot["bot_id"] = serde_json::json!("B1");
    let mut from_itself = mention();
    from_itself["user"] = serde_json::json!(BOT);
    let mut in_a_channel = direct();
    in_a_channel["channel_type"] = serde_json::json!("channel");
    let mut no_user = direct();
    no_user["user"] = serde_json::Value::Null;
    for event in [from_a_bot, from_itself, in_a_channel, no_user] {
        assert!(parsed(event.clone()).addressed(&bot()).is_none(), "{event}");
    }
}

/// Only an event callback carries an event; a body that is not one at all is
/// an error, so the bridge can try it as a slash command.
#[test]
fn only_an_event_callback_is_an_event() {
    let challenge =
        serde_json::to_vec(&serde_json::json!({ "type": "url_verification", "event": direct() })).expect("serialize");
    assert!(SlackEvent::from_callback(&challenge).expect("parses").is_none());
    assert!(SlackEvent::from_callback(br#"{"command":"/new"}"#).is_err());
}

/// The files a shared-file message lists are the ones read from its event.
#[test]
fn a_shared_file_is_read_from_the_event() {
    let mut shared = direct();
    shared["subtype"] = serde_json::json!("file_share");
    shared["files"] = serde_json::json!([{
        "id": "F1", "mimetype": "image/png", "mode": "hosted",
        "url_private": "https://files.slack.com/files-pri/T1-F1/file",
    }]);
    let files = files_of(&parsed(shared));
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].url, "https://files.slack.com/files-pri/T1-F1/file");
    assert!(files_of(&parsed(direct())).is_empty());
}
