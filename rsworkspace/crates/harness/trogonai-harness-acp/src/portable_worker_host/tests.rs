use super::*;

#[test]
fn metadata_keys_keep_the_ids_journals_already_store() {
    let journal = JournalId::new("session-1".to_owned()).unwrap();
    // The id an earlier build derived, from the same text built with `json!`.
    let text = serde_json::json!(["transfer", "session-1", "t-1"]).to_string();
    let stored = JournalId::new(format!("portable-host-transfer-{}", ContentHash::of(text.as_bytes()))).unwrap();
    assert_eq!(metadata_key("transfer", &journal, "t-1"), stored);
}
