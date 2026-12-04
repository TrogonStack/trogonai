use super::*;

#[test]
fn sanitize_key_replaces_colons() {
    assert_eq!(sanitize_key("slack:channel:C123"), "slack.channel.C123");
    assert_eq!(
        sanitize_key("slack:channel:C123:thread:1234.5"),
        "slack.channel.C123.thread.1234.5"
    );
    assert_eq!(sanitize_key("slack:dm:U456"), "slack.dm.U456");
}

#[test]
fn sanitize_key_no_colons_unchanged() {
    assert_eq!(sanitize_key("simple"), "simple");
    assert_eq!(sanitize_key("slack.channel.C1"), "slack.channel.C1");
}

#[test]
fn conversation_message_images_backward_compat() {
    // Old messages without images field should deserialise with empty vec.
    let json = r#"[{"role":"user","content":"hello"}]"#;
    let msgs: Vec<ConversationMessage> = serde_json::from_str(json).unwrap();
    assert!(msgs[0].images.is_empty());
}

#[test]
fn conversation_message_images_roundtrip() {
    let msg = ConversationMessage {
        role: "user".to_string(),
        content: "check this image".to_string(),
        ts: None,
        images: vec![ImageData {
            base64: "abc123".to_string(),
            media_type: "image/png".to_string(),
        }],
    };
    let json = serde_json::to_string(&msg).unwrap();
    let decoded: ConversationMessage = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.images.len(), 1);
    assert_eq!(decoded.images[0].media_type, "image/png");
}

#[test]
fn image_data_without_images_omits_field() {
    // When images is empty, the field should be omitted from serialized JSON.
    let msg = ConversationMessage {
        role: "user".to_string(),
        content: "text".to_string(),
        ts: None,
        images: vec![],
    };
    let json = serde_json::to_string(&msg).unwrap();
    assert!(!json.contains("images"));
}

// ── trim_by_chars tests ───────────────────────────────────────────────────

fn make_msg(role: &str, content: &str) -> ConversationMessage {
    ConversationMessage {
        role: role.to_string(),
        content: content.to_string(),
        ts: None,
        images: vec![],
    }
}

#[test]
fn trim_by_chars_zero_disabled() {
    let msgs = vec![make_msg("user", "hello world"), make_msg("assistant", "hi there")];
    // max_chars = 0 means disabled — nothing is trimmed.
    let result = trim_by_chars(&msgs, 0);
    assert_eq!(result.len(), 2);
}

#[test]
fn trim_by_chars_empty_slice() {
    let msgs: Vec<ConversationMessage> = vec![];
    let result = trim_by_chars(&msgs, 10);
    assert_eq!(result.len(), 0);
}

#[test]
fn trim_by_chars_within_limit_unchanged() {
    let msgs = vec![
        make_msg("user", "hi"),      // 2 chars
        make_msg("assistant", "ok"), // 2 chars
    ];
    // total = 4, limit = 100 — nothing dropped
    let result = trim_by_chars(&msgs, 100);
    assert_eq!(result.len(), 2);
}

#[test]
fn trim_by_chars_drops_front_messages_when_over_limit() {
    let msgs = vec![
        make_msg("user", "aaaa"),      // 4 chars — should be dropped
        make_msg("assistant", "bbbb"), // 4 chars — should be dropped
        make_msg("user", "cccc"),      // 4 chars
        make_msg("assistant", "dddd"), // 4 chars
    ];
    // limit = 8: only last 2 messages fit
    let result = trim_by_chars(&msgs, 8);
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].content, "cccc");
    assert_eq!(result[1].content, "dddd");
}

#[test]
fn trim_by_chars_keeps_at_least_two_messages() {
    let msgs = vec![
        make_msg("user", "a very long message that exceeds the limit"),
        make_msg("assistant", "another very long response that also exceeds"),
    ];
    // limit = 1 — would drop everything, but MIN_KEEP = 2 applies
    let result = trim_by_chars(&msgs, 1);
    assert_eq!(result.len(), 2);
}

#[test]
fn trim_by_chars_single_message_always_kept() {
    let msgs = vec![make_msg("user", "hello world")];
    // limit = 1 — single message, MIN_KEEP = 2 but only 1 exists
    let result = trim_by_chars(&msgs, 1);
    assert_eq!(result.len(), 1);
}

#[test]
fn trim_by_chars_exactly_at_limit_unchanged() {
    let msgs = vec![
        make_msg("user", "abcd"),      // 4 chars
        make_msg("assistant", "efgh"), // 4 chars
    ];
    // total = 8, limit = 8 — exactly at limit, nothing dropped
    let result = trim_by_chars(&msgs, 8);
    assert_eq!(result.len(), 2);
}

#[test]
fn trim_by_chars_drops_multiple_from_front() {
    // 5 messages, each with 10-char content. Total = 50 chars.
    // With limit = 25, only last 2 messages (20 chars) fit if we're strict,
    // but last 3 (30 chars) don't fit — so we keep 2.
    let msgs = vec![
        make_msg("user", "0123456789"),
        make_msg("assistant", "abcdefghij"),
        make_msg("user", "ABCDEFGHIJ"),
        make_msg("assistant", "KLMNOPQRST"),
        make_msg("user", "zyxwvutsrq"),
    ];
    let result = trim_by_chars(&msgs, 25);
    // Last 2 messages = 20 chars (<= 25). Last 3 messages = 30 chars (> 25).
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].content, "KLMNOPQRST");
    assert_eq!(result[1].content, "zyxwvutsrq");
}
