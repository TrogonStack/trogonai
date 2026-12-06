use super::*;

#[test]
fn user_settings_default_has_none_fields() {
    let settings = UserSettings::default();
    assert!(settings.model.is_none());
    assert!(settings.system_prompt.is_none());
}

#[test]
fn user_settings_roundtrip() {
    let settings = UserSettings {
        model: Some("claude-opus-4-6".to_string()),
        system_prompt: Some("Be helpful".to_string()),
    };
    let json = serde_json::to_string(&settings).unwrap();
    let deserialized: UserSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(deserialized.system_prompt.as_deref(), Some("Be helpful"));
}

#[test]
fn user_settings_partial_roundtrip() {
    let settings = UserSettings {
        model: Some("x".to_string()),
        system_prompt: None,
    };
    let json = serde_json::to_string(&settings).unwrap();
    let deserialized: UserSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.model.as_deref(), Some("x"));
    assert!(deserialized.system_prompt.is_none());
}

#[test]
fn sanitize_key_replaces_colons() {
    assert_eq!(sanitize_key("slack:dm:U123"), "slack.dm.U123");
}

#[test]
fn sanitize_key_no_colons_unchanged() {
    assert_eq!(sanitize_key("U123456"), "U123456");
}

#[test]
fn sanitize_key_multiple_colons() {
    assert_eq!(sanitize_key("a:b:c:d"), "a.b.c.d");
}
