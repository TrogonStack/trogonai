use super::*;
use crate::InMemoryStore;
use crate::stream::{AppendRecoveryError, recover_append};

fn request(guard: StreamWritePrecondition, labels: &[u8]) -> AppendStreamRequest<'static, str> {
    AppendStreamRequest {
        stream_id: "recovery",
        stream_write_precondition: guard,
        events: batch(labels),
    }
}

#[tokio::test]
async fn recovery_recognizes_the_whole_original_batch_before_later_writes() {
    let store = InMemoryStore::new();
    let start = append(&store, "recovery", StreamWritePrecondition::NoStream, &[0])
        .await
        .unwrap();
    let guard = StreamWritePrecondition::At(start);
    let committed = append(&store, "recovery", guard, &[1, 2]).await.unwrap();
    let tail = append(&store, "recovery", StreamWritePrecondition::Any, &[3])
        .await
        .unwrap();
    assert_eq!(
        recover_append(&store, &request(guard, &[1, 2]))
            .await
            .unwrap()
            .stream_position,
        committed
    );
    assert_read(
        &read(&store, "recovery", ReadFrom::Beginning).await,
        Some(tail),
        &batch(&[0, 1, 2, 3]),
    );
}

#[tokio::test]
async fn recovery_resends_once_only_with_the_unchanged_guard() {
    let store = InMemoryStore::new();
    let original = request(StreamWritePrecondition::NoStream, &[1, 2]);
    let committed = recover_append(&store, &original).await.unwrap();
    assert_eq!(recover_append(&store, &original).await.unwrap(), committed);
    assert_read(
        &read(&store, "recovery", ReadFrom::Beginning).await,
        Some(committed.stream_position),
        &original.events,
    );
    assert!(matches!(
        recover_append(&store, &request(StreamWritePrecondition::NoStream, &[3])).await,
        Err(AppendRecoveryError::Superseded)
    ));
}

#[tokio::test]
async fn recovery_refuses_partial_reordered_changed_or_reused_events() {
    let store = InMemoryStore::new();
    let guard = StreamWritePrecondition::NoStream;
    let end = append(&store, "recovery", guard, &[1, 2]).await.unwrap();
    let mut changed = request(guard, &[1, 2]);
    changed.events[1].content.push(9);
    for original in [
        changed,
        request(guard, &[1, 2, 3]),
        request(guard, &[2, 1]),
        request(StreamWritePrecondition::At(end), &[1]),
    ] {
        assert!(matches!(
            recover_append(&store, &original).await,
            Err(AppendRecoveryError::InconsistentHistory)
        ));
    }
    assert_read(
        &read(&store, "recovery", ReadFrom::Beginning).await,
        Some(end),
        &batch(&[1, 2]),
    );
}

#[tokio::test]
async fn recovery_never_guesses_a_missing_guard_or_identity() {
    let store = InMemoryStore::new();
    for original in [
        request(StreamWritePrecondition::Any, &[1]),
        request(StreamWritePrecondition::StreamExists, &[1]),
        request(StreamWritePrecondition::NoStream, &[]),
        request(StreamWritePrecondition::NoStream, &[1, 1]),
    ] {
        assert!(matches!(
            recover_append(&store, &original).await,
            Err(AppendRecoveryError::InvalidRequest)
        ));
    }
    let missing = StreamWritePrecondition::At(StreamPosition::try_new(7).unwrap());
    assert!(matches!(
        recover_append(&store, &request(missing, &[1])).await,
        Err(AppendRecoveryError::InconsistentHistory)
    ));
    assert_read(&read(&store, "recovery", ReadFrom::Beginning).await, None, &[]);
}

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
