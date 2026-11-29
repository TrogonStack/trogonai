//! A worker with a dispatch ledger answers on its own targeted subjects, and refuses a cleanup that is not signed for
//! exactly its assignment; a worker without one leaves those subjects alone.

use axum::Router;
use serde_json::{Value, json};
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_protocol::{INVALID_CLEANUP_SCOPE, subjects};

use super::support::{HELD, Rig, TestResult, body};

fn cleanup(worker: &WorkerId, lease: &str) -> Value {
    json!({
        "identity": {
            "lease_id": lease,
            "provider": "substrate",
            "target": {"worker_id": worker.as_str(), "attempt_id": "attempt-a", "epoch": 1},
        },
        "intent": "release",
    })
}

#[tokio::test]
async fn an_unsigned_targeted_cleanup_is_refused_and_ends_nothing() -> TestResult {
    let directory = tempfile::tempdir()?;
    let rig = Rig::start_with_ledger(Router::new(), Some(directory.path())).await?;
    let worker = rig.provider.worker_id().clone();

    let refused: Value = rig
        .ask(
            subjects::worker_cleanup(ProviderKind::Substrate, &worker),
            &cleanup(&worker, HELD),
        )
        .await?;

    assert_eq!(refused["outcome"], "failed", "{refused}");
    assert_eq!(refused["message"], INVALID_CLEANUP_SCOPE, "{refused}");
    assert_eq!(rig.control.delete_count(), 0);
    assert!(
        rig.provider
            .active_lease(&trogon_sandbox_contract::LeaseId::new(HELD))
            .await
            .is_some()
    );
    rig.finish().await
}

#[tokio::test]
async fn a_worker_without_a_ledger_leaves_its_targeted_subjects_unanswered() -> TestResult {
    let rig = Rig::start(Router::new()).await?;
    let worker = rig.provider.worker_id().clone();

    // Nothing subscribes, so the request gets no reply: either no responders or a timeout.
    let reply = tokio::time::timeout(
        std::time::Duration::from_millis(400),
        rig.client.request(
            subjects::worker_cleanup(ProviderKind::Substrate, &worker),
            body(&cleanup(&worker, HELD))?,
        ),
    )
    .await;

    assert!(!matches!(reply, Ok(Ok(_))), "{reply:?}");
    assert_eq!(rig.control.delete_count(), 0);
    rig.finish().await
}
