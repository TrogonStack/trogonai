use super::ThreadRef;

#[test]
fn a_thread_reference_is_held_to_token_rules() {
    assert_eq!(
        ThreadRef::new("1700000000000100").expect("thread").as_str(),
        "1700000000000100"
    );
    assert!(
        ThreadRef::new("1700000000.000100").is_err(),
        "a dot would split the KV key"
    );
    assert!(serde_json::from_str::<ThreadRef>(r#""a.b""#).is_err());
}

#[test]
fn a_numbered_thread_is_always_a_reference() {
    assert_eq!(ThreadRef::from(1_700_000_000_000_100).as_str(), "1700000000000100");
}
