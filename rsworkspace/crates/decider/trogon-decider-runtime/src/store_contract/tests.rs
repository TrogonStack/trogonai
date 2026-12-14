use super::*;
use crate::InMemoryStore;

#[tokio::test]
async fn retained_store_contract() {
    assert_store_contract(&InMemoryStore::new()).await;
}

#[tokio::test]
#[should_panic(expected = "incomplete or extra suffix")]
async fn suffix_checker_rejects_a_current_position_paired_with_missing_events() {
    let store = InMemoryStore::new();
    append(&store, "test", StreamWritePrecondition::NoStream, &[0, 1, 2])
        .await
        .unwrap();
    let history = read(&store, "test", ReadFrom::Beginning).await;
    let truncated = ReadStreamResponse {
        current_position: history.current_position,
        events: vec![],
    };
    assert_suffix(&truncated, &history, 1);
}
