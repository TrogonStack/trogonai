use super::sensitive;

#[test]
fn api_key_spellings_are_sensitive() {
    for key in [
        "api_key",
        "apiKey",
        "x-api-key",
        "X-API-KEY",
        "openai_api_key",
        "api-key",
    ] {
        assert!(sensitive(key), "{key} should be sensitive");
    }
}

#[test]
fn ordinary_fields_are_not_sensitive() {
    for key in ["model", "keyboard", "messages", "max_tokens"] {
        assert!(!sensitive(key), "{key} should not be sensitive");
    }
}
