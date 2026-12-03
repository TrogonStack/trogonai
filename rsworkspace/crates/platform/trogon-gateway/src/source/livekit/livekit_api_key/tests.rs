use super::*;

#[test]
fn accepts_non_empty_key() {
    let key = LiveKitApiKey::new("APIkey123").unwrap();
    assert_eq!(key.as_str(), "APIkey123");
}

#[test]
fn trims_surrounding_whitespace() {
    let key = LiveKitApiKey::new("  APIkey123\n").unwrap();
    assert_eq!(key.as_str(), "APIkey123");
}

#[test]
fn rejects_empty_and_blank() {
    assert_eq!(LiveKitApiKey::new(""), Err(LiveKitApiKeyError::Empty));
    assert_eq!(LiveKitApiKey::new("   "), Err(LiveKitApiKeyError::Empty));
}

#[test]
fn empty_error_display_is_specific() {
    assert_eq!(LiveKitApiKeyError::Empty.to_string(), "api_key must not be empty");
}

#[test]
fn debug_and_display_show_the_identifier() {
    let key = LiveKitApiKey::new("APIkey123").unwrap();
    assert_eq!(format!("{key:?}"), "LiveKitApiKey(APIkey123)");
    assert_eq!(key.to_string(), "APIkey123");
}
