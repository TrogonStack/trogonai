use trogon_channel::{AttachmentKind, PlatformRef};

use super::files_of;
use crate::event::SlackEvent;

fn file(id: &str, mimetype: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": "file",
        "mimetype": mimetype,
        "size": 1234,
        "mode": "hosted",
        "url_private": format!("https://files.slack.com/files-pri/T1-{id}/file"),
        "url_private_download": format!("https://files.slack.com/files-pri/T1-{id}/download/file"),
    })
}

fn event(files: Vec<serde_json::Value>) -> SlackEvent {
    let body = serde_json::json!({
        "type": "event_callback",
        "event": {
            "type": "message", "subtype": "file_share", "channel": "D0DM", "channel_type": "im",
            "user": "U42", "ts": "1700000000.000100", "files": files,
        },
    });
    SlackEvent::from_callback(&serde_json::to_vec(&body).expect("serialize"))
        .expect("parses")
        .expect("an event")
}

/// Every file is named by its id, the same in the bridge's announcement and
/// the downloader's record, and keeps the URL that downloads it.
#[test]
fn each_file_is_named_by_its_id_and_kept_with_its_download_url() {
    let files = files_of(&event(vec![file("F1", "image/png"), file("F2", "application/pdf")]));
    let names: Vec<_> = files.iter().map(|file| file.attachment.platform_ref.clone()).collect();
    assert_eq!(
        names,
        [
            PlatformRef::new("F1").expect("ref"),
            PlatformRef::new("F2").expect("ref")
        ]
    );
    assert_eq!(files[0].attachment.kind, AttachmentKind::Image);
    assert_eq!(files[0].attachment.size, Some(1234));
    assert_eq!(files[0].url, "https://files.slack.com/files-pri/T1-F1/download/file");
    assert_eq!(files[1].attachment.kind, AttachmentKind::Document);
}

#[test]
fn kinds_follow_the_media_type_and_a_recorded_clip_is_voice() {
    let mut clip = file("F3", "audio/webm");
    clip["subtype"] = serde_json::json!("slack_audio");
    let files = files_of(&event(vec![file("F1", "audio/mpeg"), file("F2", "video/mp4"), clip]));
    let kinds: Vec<_> = files.iter().map(|file| file.attachment.kind).collect();
    assert_eq!(
        kinds,
        [AttachmentKind::Audio, AttachmentKind::Video, AttachmentKind::Voice]
    );
}

/// A file Slack does not serve is not listed: a link kept elsewhere must
/// never be sent the bot token.
#[test]
fn files_slack_does_not_serve_are_left_out() {
    let mut external = file("F1", "application/pdf");
    external["mode"] = serde_json::json!("external");
    external["is_external"] = serde_json::json!(true);
    external["url_private"] = serde_json::json!("https://docs.example.com/d/1");
    let mut deleted = file("F2", "image/png");
    deleted["mode"] = serde_json::json!("tombstone");
    let hidden_elsewhere = serde_json::json!({ "id": "F3", "file_access": "check_file_info" });
    let mut only_private = file("F4", "text/plain");
    only_private
        .as_object_mut()
        .expect("object")
        .remove("url_private_download");
    let files = files_of(&event(vec![external, deleted, hidden_elsewhere, only_private]));
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].url, "https://files.slack.com/files-pri/T1-F4/file");
}

/// A file Slack gives no media type, or one that is not one, is untyped.
#[test]
fn a_file_without_a_media_type_is_untyped() {
    let mut untyped = file("F1", "");
    untyped.as_object_mut().expect("object").remove("mimetype");
    let files = files_of(&event(vec![untyped]));
    assert_eq!(files[0].attachment.mime.as_str(), "application/octet-stream");
}

#[test]
fn the_url_is_kept_out_of_debug() {
    let files = files_of(&event(vec![file("F1", "image/png")]));
    assert!(!format!("{files:?}").contains("files.slack.com"));
}
