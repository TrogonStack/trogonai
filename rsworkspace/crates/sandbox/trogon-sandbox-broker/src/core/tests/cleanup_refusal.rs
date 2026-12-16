use super::*;
use trogon_sandbox_contract::{DispatchTarget, ProviderCleanupResponse};

/// What a worker's verified subscription sends in place of a response it refuses to serve.
const REFUSAL: &str = r#"{"error":"dispatch_auth","message":"dispatch is not signed"}"#;

/// A core with one targeted lease it granted, whose worker then refuses every request on authority grounds.
async fn granted_then_refusing() -> anyhow::Result<(BrokerCore, LeaseRecord)> {
    let mut core = make_core(mock_provider_response()?)?;
    core.bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let mut request = make_request(vec![ProviderKind::Fly])?;
    request.spec = running_source_record(&request.tenant, &LeaseId::new("template"))?.spec;
    let grant = match core.handle_lease_request(request).await {
        LeaseResponse::Granted(grant) => grant,
        denied => anyhow::bail!("fixture denied: {denied:?}"),
    };
    let record = core
        .active_leases
        .get(&grant.lease_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("lease record"))?;
    core.bus = Arc::new(MockBus {
        provider_response: Bytes::from_static(REFUSAL.as_bytes()),
    });
    Ok((core, record))
}

#[tokio::test]
async fn a_refused_cleanup_surfaces_the_workers_reason_and_leaves_the_lease_cancelling() -> TestResult {
    let (core, record) = granted_then_refusing().await?;

    let error = core
        .cancel_targeted(&record, CancelIntent::Release, LeaseReleasedReason::Failed)
        .await
        .err()
        .ok_or("a refused cleanup must not succeed")?;

    assert!(
        matches!(
            &error,
            DispatchTransactionError::CleanupRefused { code, message }
                if code == "dispatch_auth" && message == "dispatch is not signed"
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "worker refused the cleanup (dispatch_auth): dispatch is not signed"
    );
    // Nothing was torn down, so nothing is released: the lease stays Cancelling for the reconciler's next
    // signed attempt, and its quota is still held.
    let current = core.active_leases.get(&record.lease_id).await?.ok_or("lease record")?;
    assert_eq!(current.status, LeaseStatus::Cancelling);
    assert_eq!(core.quota.active_lease_count(&record.tenant).await?, 1);
    Ok(())
}

#[test]
fn a_refused_dispatch_reports_the_workers_reason_and_is_not_a_provider_denial() {
    let error = decode_dispatch_reply(ProviderKind::Fly, REFUSAL.as_bytes()).err();

    // Not a denial of the attempt, so the attempt stays pending and is sent again signed.
    assert_eq!(
        error,
        Some(LeaseError::Backend {
            message: "worker refused the dispatch (dispatch_auth): dispatch is not signed".into()
        })
    );
}

/// The identity `cancel_targeted` asks the worker to clean up for `record`'s attempt.
fn attempt_identity(record: &LeaseRecord) -> anyhow::Result<trogon_sandbox_contract::LeaseAttemptIdentity> {
    let attempt = record
        .dispatch_attempt
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("dispatch attempt"))?;
    Ok(trogon_sandbox_contract::LeaseAttemptIdentity {
        lease_id: record.lease_id.clone(),
        provider: record.provider,
        target: DispatchTarget {
            worker_id: record
                .worker_id
                .clone()
                .ok_or_else(|| anyhow::anyhow!("target worker"))?,
            attempt_id: attempt.id.clone(),
            epoch: attempt.epoch,
        },
    })
}

async fn cancel_answered_with(
    core: &mut BrokerCore,
    record: &LeaseRecord,
    reply: ProviderCleanupResponse,
) -> Result<DispatchTransactionError, Box<dyn Error>> {
    core.bus = Arc::new(MockBus {
        provider_response: Bytes::from(serde_json::to_vec(&reply)?),
    });
    core.cancel_targeted(record, CancelIntent::Release, LeaseReleasedReason::Failed)
        .await
        .err()
        .ok_or_else(|| "an unconfirmed cleanup must not succeed".into())
}

#[tokio::test]
async fn a_failed_cleanup_surfaces_the_workers_message_and_leaves_the_lease_cancelling() -> TestResult {
    let (mut core, record) = granted_then_refusing().await?;
    let identity = attempt_identity(&record)?;

    let error = cancel_answered_with(
        &mut core,
        &record,
        ProviderCleanupResponse::Failed {
            identity,
            message: "INVALID_CLEANUP_SCOPE".into(),
        },
    )
    .await?;

    assert!(
        matches!(&error, DispatchTransactionError::CleanupFailed { message } if message == "INVALID_CLEANUP_SCOPE"),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "worker failed the cleanup: INVALID_CLEANUP_SCOPE");
    let current = core.active_leases.get(&record.lease_id).await?.ok_or("lease record")?;
    assert_eq!(current.status, LeaseStatus::Cancelling);
    assert_eq!(core.quota.active_lease_count(&record.tenant).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_answer_for_another_attempt_stays_unconfirmed() -> TestResult {
    let (mut core, record) = granted_then_refusing().await?;
    let mut other = attempt_identity(&record)?;
    other.target.worker_id = WorkerId::new("another-worker")?;

    let failed = cancel_answered_with(
        &mut core,
        &record,
        ProviderCleanupResponse::Failed {
            identity: other.clone(),
            message: "not ours".into(),
        },
    )
    .await?;
    assert!(
        matches!(failed, DispatchTransactionError::TeardownUnconfirmed),
        "{failed:?}"
    );

    let cleaned = cancel_answered_with(
        &mut core,
        &record,
        ProviderCleanupResponse::Cleaned {
            identity: other,
            intent: CancelIntent::Release,
        },
    )
    .await?;
    assert!(
        matches!(cleaned, DispatchTransactionError::TeardownUnconfirmed),
        "{cleaned:?}"
    );
    Ok(())
}
