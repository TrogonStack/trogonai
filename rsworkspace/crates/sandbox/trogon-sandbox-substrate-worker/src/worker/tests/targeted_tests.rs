//! A worker with a dispatch ledger answers on its own targeted subjects, and refuses a cleanup that is not signed for
//! exactly its assignment; a worker without one leaves those subjects alone.

use axum::Router;
use serde_json::Value;
use trogon_sandbox_contract::{LeaseId, ProviderKind};
use trogon_sandbox_protocol::{INVALID_CLEANUP_SCOPE, subjects};

use super::support::{HELD, Rig, TestResult, body};
use crate::adapter::tests_support::cleanup_request;

#[tokio::test]
async fn an_unsigned_targeted_cleanup_is_refused_and_ends_nothing() -> TestResult {
    let directory = tempfile::tempdir()?;
    let rig = Rig::start_with_ledger(Router::new(), Some(directory.path())).await?;
    let worker = rig.provider.worker_id().clone();
    let request = serde_json::to_value(cleanup_request(&worker, &LeaseId::new(HELD))?)?;

    let refused: Value = rig
        .ask(subjects::worker_cleanup(ProviderKind::Substrate, &worker), &request)
        .await?;

    assert_eq!(refused["outcome"], "failed", "{refused}");
    assert_eq!(refused["message"], INVALID_CLEANUP_SCOPE, "{refused}");
    assert_eq!(rig.control.delete_count(), 0);
    assert!(rig.provider.active_lease(&LeaseId::new(HELD)).await.is_some());
    rig.finish().await
}

#[tokio::test]
async fn a_worker_without_a_ledger_leaves_its_targeted_subjects_unanswered() -> TestResult {
    let rig = Rig::start(Router::new()).await?;
    let worker = rig.provider.worker_id().clone();
    let request = serde_json::to_value(cleanup_request(&worker, &LeaseId::new(HELD))?)?;

    let silent = rig
        .unanswered(
            subjects::worker_cleanup(ProviderKind::Substrate, &worker),
            body(&request)?,
        )
        .await?;

    assert!(silent);
    assert_eq!(rig.control.delete_count(), 0);
    rig.finish().await
}
