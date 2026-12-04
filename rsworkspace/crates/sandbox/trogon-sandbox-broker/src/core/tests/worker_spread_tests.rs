use super::*;

/// Three idle targeted Fly workers whose heartbeats will not change during the
/// test, so only the broker's own picks can tell them apart.
async fn three_idle_fly_workers() -> anyhow::Result<Arc<InMemoryWorkerRegistry>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    for worker in ["fly-a", "fly-b", "fly-c"] {
        let mut heartbeat = worker_heartbeat(worker, ProviderKind::Fly, default_capability_profile())?;
        heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
        heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
        registry.inject(heartbeat).await;
    }
    Ok(registry)
}

#[tokio::test]
async fn a_burst_of_leases_inside_one_heartbeat_interval_spreads_across_workers() -> TestResult {
    let mut core = make_core_with_registry(mock_provider_response()?, three_idle_fly_workers().await?, false)?;
    core.bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let requests = (0..6)
        .map(|index| {
            let mut request = make_request(vec![ProviderKind::Fly])?;
            request.idempotency_key = LeaseRequestKey::new(format!("burst-{index}"))?;
            Ok(request)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let responses =
        futures::future::join_all(requests.into_iter().map(|request| core.handle_lease_request(request))).await;

    let mut per_worker: HashMap<String, usize> = HashMap::new();
    for response in responses {
        let LeaseResponse::Granted(granted) = response else {
            return Err(format!("burst lease denied: {response:?}").into());
        };
        let record = core
            .active_leases
            .get(&granted.lease_id)
            .await?
            .ok_or("record missing")?;
        let worker = record.worker_id.ok_or("targeted lease without a worker")?;
        *per_worker.entry(worker.as_str().to_owned()).or_default() += 1;
    }
    assert_eq!(
        per_worker,
        HashMap::from([("fly-a".into(), 2), ("fly-b".into(), 2), ("fly-c".into(), 2)]),
        "heartbeats lag the picks, so each pick must count toward its worker"
    );
    Ok(())
}

#[tokio::test]
async fn a_dispatch_left_pending_keeps_counting_toward_its_worker() -> TestResult {
    // An unrecognized reply is a denial, not a refusal: the worker may have
    // launched the attempt, so its pick must keep counting.
    let core = make_core_with_registry(
        Bytes::from_static(br#"{"unexpected":true}"#),
        three_idle_fly_workers().await?,
        false,
    )?;
    for index in 0..3 {
        let mut request = make_request(vec![ProviderKind::Fly])?;
        request.idempotency_key = LeaseRequestKey::new(format!("pending-{index}"))?;
        let response = core.handle_lease_request(request).await;
        assert!(
            matches!(response, LeaseResponse::Denied(LeaseError::Backend { .. })),
            "{response:?}"
        );
    }
    let mut workers: Vec<String> = core
        .active_leases
        .all()
        .await?
        .into_iter()
        .filter_map(|record| record.worker_id.map(|worker| worker.as_str().to_owned()))
        .collect();
    workers.sort();
    assert_eq!(workers, ["fly-a", "fly-b", "fly-c"]);
    Ok(())
}
