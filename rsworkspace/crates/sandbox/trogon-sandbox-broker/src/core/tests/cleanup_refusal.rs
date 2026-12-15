use super::*;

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
