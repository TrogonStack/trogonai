use super::*;

/// Holds every launch reply until the test opens the gate, as a worker
/// booting a slow sandbox would.
struct SlowLaunchBus {
    inner: CapturingBus,
    gate: Arc<tokio::sync::Semaphore>,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for SlowLaunchBus {
    async fn request(&self, subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        if serde_json::from_slice::<trogon_sandbox_contract::ProviderDispatchPayload>(&payload).is_ok() {
            self.gate.acquire().await?.forget();
        }
        self.inner.request(subject, payload).await
    }

    async fn publish(&self, subject: &str, payload: Bytes) -> anyhow::Result<()> {
        self.inner.publish(subject, payload).await
    }
}

/// A shared core that answers "still launching" after `wait`, and the gate
/// that releases its launches.
fn bounded_core(wait: Duration) -> anyhow::Result<(Arc<BrokerCore>, Arc<tokio::sync::Semaphore>)> {
    bounded(wait, false)
}

/// [`bounded_core`] that runs creates carrying an operation id as durable
/// operations.
fn bounded_durable_core(wait: Duration) -> anyhow::Result<(Arc<BrokerCore>, Arc<tokio::sync::Semaphore>)> {
    bounded(wait, true)
}

fn bounded(wait: Duration, durable: bool) -> anyhow::Result<(Arc<BrokerCore>, Arc<tokio::sync::Semaphore>)> {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let core = CoreParts {
        config: BrokerConfig {
            lease_acquire_wait: wait,
            ..default_config()
        },
        ..CoreParts::new(Arc::new(SlowLaunchBus {
            inner: CapturingBus::new(mock_provider_response()?),
            gate: Arc::clone(&gate),
        }))
    }
    .build()?;
    let core = Arc::new(if durable {
        core.with_operations(Arc::new(crate::operations::Operations::new(op_store(), "broker-a/1")))
    } else {
        core
    });
    core.bind_self();
    Ok((core, gate))
}

#[tokio::test]
async fn a_slow_launch_answers_still_launching_and_a_repeat_gets_the_grant() -> TestResult {
    let (core, gate) = bounded_core(Duration::from_millis(50))?;
    let request = make_request(vec![ProviderKind::Fly])?;

    let started = std::time::Instant::now();
    let LeaseResponse::Denied(LeaseError::LeaseLaunching {
        lease_id,
        retry_after_ms,
    }) = core.handle_repeatable_lease_request(request.clone()).await
    else {
        return Err("a launch slower than the acquire wait answers still launching".into());
    };
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the answer does not wait for the launch"
    );
    assert!(retry_after_ms > 0);

    let repeat = core.handle_repeatable_lease_request(request.clone()).await;
    assert!(
        matches!(&repeat, LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id: again, .. }) if *again == lease_id),
        "a repeat while the launch runs finds the same attempt: {repeat:?}"
    );

    gate.add_permits(1);
    settle_to_running(&core, &lease_id).await?;
    let LeaseResponse::Granted(granted) = core.handle_repeatable_lease_request(request).await else {
        return Err("a repeat after the launch gets the grant".into());
    };
    assert_eq!(granted.lease_id, lease_id);
    assert_eq!(granted.created, LeaseCreation::Existing);
    Ok(())
}

#[tokio::test]
async fn a_launch_inside_the_acquire_wait_is_granted_directly() -> TestResult {
    let (core, gate) = bounded_core(Duration::from_secs(10))?;
    gate.add_permits(1);
    let response = core
        .handle_repeatable_lease_request(make_request(vec![ProviderKind::Fly])?)
        .await;
    assert!(
        matches!(&response, LeaseResponse::Granted(granted) if granted.created.is_created()),
        "{response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_untargeted_launch_is_waited_for_since_a_repeat_could_not_find_it() -> TestResult {
    let (core, gate) = bounded_core(Duration::from_millis(20))?;
    let (response, ()) = tokio::join!(
        core.handle_repeatable_lease_request(make_request(vec![ProviderKind::Mock])?),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            gate.add_permits(1);
        }
    );
    assert!(matches!(response, LeaseResponse::Granted(_)), "{response:?}");
    Ok(())
}

#[tokio::test]
async fn a_slow_durable_create_answers_still_launching_and_its_repeat_replays_the_grant() -> TestResult {
    let (core, gate) = bounded_durable_core(Duration::from_millis(50))?;
    // An untargeted provider: the operation, not the attempt journal, is what
    // a repeat finds.
    let request = create_with(ProviderKind::Mock, "slow-create")?;
    let LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id, .. }) =
        core.handle_repeatable_lease_request(request.clone()).await
    else {
        return Err("a durable create slower than the acquire wait answers still launching".into());
    };
    gate.add_permits(1);
    let mut repeat = core.handle_repeatable_lease_request(request.clone()).await;
    for _ in 0..200 {
        if !matches!(repeat, LeaseResponse::Denied(LeaseError::LeaseLaunching { .. })) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        repeat = core.handle_repeatable_lease_request(request.clone()).await;
    }
    let LeaseResponse::Granted(granted) = repeat else {
        return Err(format!("the repeat replays the grant: {repeat:?}").into());
    };
    assert_eq!(granted.lease_id, lease_id);
    assert_eq!(granted.created, LeaseCreation::Existing);
    Ok(())
}

#[tokio::test]
async fn a_caller_inside_the_broker_waits_for_a_slow_launch() -> TestResult {
    // The prewarm controller does not repeat a request, so it must get the
    // grant, not "still launching".
    let (core, gate) = bounded_core(Duration::from_millis(20))?;
    let (response, ()) = tokio::join!(
        core.handle_lease_request(make_request(vec![ProviderKind::Fly])?),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            gate.add_permits(1);
        }
    );
    assert!(
        matches!(&response, LeaseResponse::Granted(granted) if granted.created.is_created()),
        "{response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_pending_attempt_with_no_journaled_dispatch_is_not_launching() -> TestResult {
    let (core, _gate) = bounded_core(Duration::from_millis(50))?;
    let request = make_request(vec![ProviderKind::Fly])?;
    let LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id, .. }) =
        core.handle_repeatable_lease_request(request.clone()).await
    else {
        return Err("a slow launch answers still launching".into());
    };
    // As if the broker stopped before journaling the dispatch: nothing will
    // re-send it, so a repeat must not be told to keep waiting.
    let journaled = core
        .idempotency
        .get_attempt(&request.tenant, &request.idempotency_key)
        .await?
        .ok_or("attempt missing")?;
    let mut unsent = journaled.clone();
    if let Some(attempt) = unsent.dispatch_attempt.as_mut() {
        attempt.pending_dispatch = None;
    }
    core.idempotency
        .replace_attempt(&request.tenant, &request.idempotency_key, &journaled, &unsent)
        .await?;
    let repeat = core.handle_repeatable_lease_request(request).await;
    assert!(
        !matches!(repeat, LeaseResponse::Denied(LeaseError::LeaseLaunching { .. })),
        "lease {lease_id}: {repeat:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_repeat_during_a_named_launch_keeps_the_name_and_snapshot_pin() -> TestResult {
    let (core, gate) = bounded_core(Duration::from_millis(50))?;
    let mut request = make_request(vec![ProviderKind::Fly])?;
    request.name = Some(LeaseName::new("workspace")?);
    let LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id, .. }) =
        core.handle_repeatable_lease_request(request.clone()).await
    else {
        return Err("a slow named launch answers still launching".into());
    };
    // The repeat finds the journaled attempt before it claims anything, so
    // its "still launching" answer releases nothing the launch holds.
    let repeat = core.handle_repeatable_lease_request(request.clone()).await;
    assert!(
        matches!(repeat, LeaseResponse::Denied(LeaseError::LeaseLaunching { .. })),
        "{repeat:?}"
    );
    assert_eq!(
        core.named_leases.get(&request.tenant, "workspace").await?,
        Some(lease_id.clone()),
        "the launching lease keeps its name"
    );

    gate.add_permits(1);
    settle_to_running(&core, &lease_id).await?;
    let LeaseResponse::Granted(granted) = core.handle_repeatable_lease_request(request.clone()).await else {
        return Err("the repeat after the launch gets the grant".into());
    };
    assert_eq!(granted.lease_id, lease_id);
    assert_eq!(
        core.named_leases.get(&request.tenant, "workspace").await?,
        Some(lease_id)
    );
    Ok(())
}

#[tokio::test]
async fn a_repeat_during_a_launch_never_writes_its_pending_record_over_the_index() -> TestResult {
    let (core, _gate) = bounded_core(Duration::from_millis(50))?;
    let request = make_request(vec![ProviderKind::Fly])?;
    let LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id, .. }) =
        core.handle_repeatable_lease_request(request.clone()).await
    else {
        return Err("a slow launch answers still launching".into());
    };
    // As if the launch stored Running in the index between the repeat reading
    // the journal and answering: the repeat must not put Pending back.
    let mut running = core.active_leases.get(&lease_id).await?.ok_or("index record missing")?;
    running.status = LeaseStatus::Running;
    running.sandbox_id = "sandbox-launched".into();
    core.active_leases.put(&running).await?;
    let repeat = core.handle_repeatable_lease_request(request).await;
    assert!(
        matches!(repeat, LeaseResponse::Denied(LeaseError::LeaseLaunching { .. })),
        "{repeat:?}"
    );
    let stored = core.active_leases.get(&lease_id).await?.ok_or("index record missing")?;
    assert_eq!(stored.status, LeaseStatus::Running);
    assert_eq!(stored.sandbox_id, "sandbox-launched");
    Ok(())
}
