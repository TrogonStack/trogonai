use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use trogon_sandbox_contract::SnapshotAccountingRefusal;

use super::while_unavailable;

const BACKOFF: &[Duration] = &[Duration::ZERO, Duration::ZERO];

#[tokio::test]
async fn an_unavailable_store_is_tried_again_until_it_answers() {
    let calls = AtomicUsize::new(0);
    let result = while_unavailable("bind", BACKOFF, || async {
        if calls.fetch_add(1, Ordering::SeqCst) < 2 {
            Err(SnapshotAccountingRefusal::Backend)
        } else {
            Ok(())
        }
    })
    .await;
    assert_eq!(result, Ok(()));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn an_unavailable_store_is_given_up_on_after_the_backoff() {
    let calls = AtomicUsize::new(0);
    let result: Result<(), _> = while_unavailable("bind", BACKOFF, || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(SnapshotAccountingRefusal::Backend)
    })
    .await;
    assert_eq!(result, Err(SnapshotAccountingRefusal::Backend));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_refusal_is_not_retried() {
    let calls = AtomicUsize::new(0);
    let result: Result<(), _> = while_unavailable("bind", BACKOFF, || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(SnapshotAccountingRefusal::MetadataMismatch)
    })
    .await;
    assert_eq!(result, Err(SnapshotAccountingRefusal::MetadataMismatch));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
