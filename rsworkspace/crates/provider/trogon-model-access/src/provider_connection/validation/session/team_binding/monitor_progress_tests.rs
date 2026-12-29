//! Deterministic checks for monitor-only re-verification on concurrent progress.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::confirm_supervised_ready;
use crate::provider_connection::validation::session::SessionRouteError;

#[tokio::test]
async fn confirm_supervised_ready_retries_only_concurrent_progress() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    let route = confirm_supervised_ready(|| {
        let counted = counted.clone();
        async move {
            match counted.fetch_add(1, Ordering::SeqCst) {
                0 | 1 => Err(SessionRouteError::ConcurrentProgress),
                _ => Ok("stable"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(route, "stable");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn confirm_supervised_ready_fail_closes_without_retrying_authorization() {
    for failure in [
        SessionRouteError::Attempt,
        SessionRouteError::Unavailable,
        SessionRouteError::Attestation,
        SessionRouteError::Route,
        SessionRouteError::Credential,
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = attempts.clone();
        let mut expected = Some(failure);
        let closed = confirm_supervised_ready(|| {
            let counted = counted.clone();

            let error = expected.take().expect("authorization must not be retried");
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>(error)
            }
        })
        .await;
        assert!(closed.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
}
