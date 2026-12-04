use super::MediaRecord;
use crate::event::MimeType;

/// The record's stored shape is the one ADR#0044 names, so any reader of the
/// bucket, in any language, can read it.
#[test]
fn a_record_is_stored_in_the_shape_the_adr_names() {
    let ready = MediaRecord::Ready {
        object_ref: "telegram.bot.ABC".to_string(),
        mime: MimeType::new("image/jpeg").expect("mime"),
        size: 1234,
    };
    assert_eq!(
        serde_json::to_value(&ready).expect("json"),
        serde_json::json!({ "state": "ready", "object_ref": "telegram.bot.ABC", "mime": "image/jpeg", "size": 1234 })
    );
    let failed = MediaRecord::Failed {
        error: "too large".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&failed).expect("json"),
        serde_json::json!({ "state": "failed", "error": "too large" })
    );
    let back: MediaRecord = serde_json::from_value(serde_json::to_value(&ready).expect("json")).expect("parse");
    assert_eq!(back, ready);
}
