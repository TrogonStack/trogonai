use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::AppendStreamResponse;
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
    let mut changed_type = request(guard, &[1, 2]);
    changed_type.events[1].r#type = "test.store.v1.Replaced".into();
    let mut changed_headers = request(guard, &[1, 2]);
    changed_headers.events[1].headers = Headers::from_entries([("source", "different")]).unwrap();
    for original in [
        changed,
        changed_type,
        changed_headers,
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

enum Resend {
    OriginalWins,
    ReplyLost,
    NeverSent,
}

struct UncertainStore {
    inner: InMemoryStore,
    resend: Resend,
    attempts: AtomicUsize,
}

impl StreamRead<str> for UncertainStore {
    type Error = std::convert::Infallible;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }
}

impl StreamAppend<str> for UncertainStore {
    type Error = std::io::Error;

    async fn append_stream(&self, resend: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        assert_eq!(self.attempts.fetch_add(1, Ordering::SeqCst), 0);
        let original = request(StreamWritePrecondition::NoStream, &[1, 2]);
        assert_eq!(resend, original);
        match self.resend {
            Resend::OriginalWins => {
                self.inner.append_stream(original).await.unwrap();
                self.inner.append_stream(resend).await.unwrap_err();
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            Resend::ReplyLost => {
                self.inner.append_stream(resend).await.unwrap();
            }
            Resend::NeverSent => {}
        }
        Err(std::io::ErrorKind::TimedOut.into())
    }
}

#[tokio::test]
async fn recovery_rechecks_a_failed_resend_without_looping() {
    for resend in [Resend::OriginalWins, Resend::ReplyLost, Resend::NeverSent] {
        let store = UncertainStore {
            inner: InMemoryStore::new(),
            resend,
            attempts: AtomicUsize::new(0),
        };
        let original = request(StreamWritePrecondition::NoStream, &[1, 2]);
        let result = recover_append(&store, &original).await;
        assert_eq!(store.attempts.load(Ordering::SeqCst), 1);
        let history = read(&store, original.stream_id, ReadFrom::Beginning).await;
        match store.resend {
            Resend::NeverSent => {
                assert!(
                    matches!(result, Err(AppendRecoveryError::Unconfirmed(error)) if error.kind() == std::io::ErrorKind::TimedOut)
                );
                assert_read(&history, None, &[]);
            }
            Resend::OriginalWins | Resend::ReplyLost => {
                assert_read(&history, Some(result.unwrap().stream_position), &original.events);
            }
        }
    }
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
