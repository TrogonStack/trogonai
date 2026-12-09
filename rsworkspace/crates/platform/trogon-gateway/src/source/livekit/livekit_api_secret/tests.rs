use super::*;

#[test]
fn accepts_non_empty_secret() {
    let secret = LiveKitApiSecret::new("test-secret").unwrap();
    assert_eq!(secret.as_str(), "test-secret");
}

#[test]
fn rejects_empty_secret() {
    assert!(LiveKitApiSecret::new("").is_err());
}

#[test]
fn debug_redacts() {
    let secret = LiveKitApiSecret::new("test-secret").unwrap();
    assert_eq!(format!("{secret:?}"), "LiveKitApiSecret(****)");
}
