use trogon_sandbox_contract::{
    CancelLeaseResponse, CapabilityNeed, CapabilityRequirements, ExtendLeaseTimeoutResponse, LeaseCreation, LeaseError,
    LeaseName, LeaseResponse, NetworkPolicy, NetworkPolicyUpdateResponse, OperationId, SandboxTags,
    UpdateLeaseTagsResponse,
};

mod common;
mod lease_support;

use std::time::Duration;

use common::{MockBus, Reply, TestResult, client_replying, lease_id, tenant};
use lease_support::{sample_granted, sample_request, unix};
use trogon_sandbox_client::{ClientError, SandboxClient};

#[tokio::test]
async fn lease_returns_granted_when_broker_grants() -> TestResult {
    let granted = sample_granted();
    let (client, log) = client_replying(&LeaseResponse::Granted(granted.clone()))?;
    let got = client.lease(&sample_request()?, Duration::from_secs(5)).await?;
    assert_eq!(got.lease_id, granted.lease_id);
    assert_eq!(got.sandbox_id, granted.sandbox_id);
    let sent = log.only()?;
    assert_eq!(sent.subject, "sandbox.lease.request");
    assert_eq!(sent.timeout, Duration::from_secs(5));
    Ok(())
}

fn launching(retry_after_ms: u64) -> LeaseResponse {
    LeaseResponse::Denied(LeaseError::LeaseLaunching {
        lease_id: lease_id(),
        retry_after_ms,
    })
}

#[tokio::test]
async fn lease_asks_again_with_the_same_request_while_the_sandbox_launches() -> TestResult {
    let mut granted = sample_granted();
    granted.created = LeaseCreation::Existing;
    let bus = MockBus::scripted(vec![
        Reply::json(&launching(10))?,
        Reply::json(&launching(10))?,
        Reply::json(&LeaseResponse::Granted(granted.clone()))?,
    ]);
    let log = bus.log();
    let got = bus
        .into_client()
        .lease(&sample_request()?, Duration::from_secs(5))
        .await?;
    assert_eq!(got.lease_id, granted.lease_id);
    let sent = log.all();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|message| message.subject == "sandbox.lease.request"));
    assert!(
        sent.windows(2).all(|pair| pair[0].payload == pair[1].payload),
        "every ask repeats the same request, idempotency key included"
    );
    Ok(())
}

#[tokio::test]
async fn lease_reports_still_launching_when_its_timeout_runs_out() -> TestResult {
    let bus = MockBus::scripted(vec![Reply::json(&launching(60_000))?]);
    let log = bus.log();
    let result = bus
        .into_client()
        .lease(&sample_request()?, Duration::from_millis(50))
        .await;
    assert!(
        matches!(
            result,
            Err(ClientError::Denied(LeaseError::LeaseLaunching {
                retry_after_ms: 60_000,
                ..
            }))
        ),
        "{result:?}"
    );
    assert_eq!(log.all().len(), 1, "no second ask fits before the timeout");
    Ok(())
}

fn name_conflict() -> Result<LeaseResponse, Box<dyn std::error::Error>> {
    Ok(LeaseResponse::Denied(LeaseError::NameConflict {
        name: LeaseName::new("board-task-thr-1")?,
    }))
}

#[tokio::test]
async fn lease_asks_again_while_another_requests_lease_holds_the_name() -> TestResult {
    // A lost claim's lease holds the name while it is provisioned, then runs
    // and is handed to the next request under that name.
    let mut granted = sample_granted();
    granted.created = LeaseCreation::Existing;
    let bus = MockBus::scripted(vec![
        Reply::json(&name_conflict()?)?,
        Reply::json(&LeaseResponse::Granted(granted.clone()))?,
    ]);
    let log = bus.log();
    let result = bus
        .into_client()
        .lease(&sample_request()?, Duration::from_secs(5))
        .await;
    assert_eq!(
        result.map(|got| got.lease_id).map_err(|error| error.to_string()),
        Ok(granted.lease_id)
    );
    let sent = log.all();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0].payload, sent[1].payload,
        "the retry repeats the same request, idempotency key included"
    );
    Ok(())
}

#[tokio::test]
async fn a_name_still_held_when_the_timeout_runs_out_is_reported() -> TestResult {
    let bus = MockBus::scripted(vec![Reply::json(&name_conflict()?)?]);
    let log = bus.log();
    let result = bus
        .into_client()
        .lease(&sample_request()?, Duration::from_millis(100))
        .await;
    assert!(
        matches!(result, Err(ClientError::Denied(LeaseError::NameConflict { .. }))),
        "{result:?}"
    );
    assert_eq!(log.all().len(), 1, "no second ask fits before the timeout");
    Ok(())
}

#[tokio::test]
async fn a_durable_create_reports_a_held_name_without_asking_again() -> TestResult {
    // A durable create's operation keeps its NameConflict answer, so asking
    // again under the same operation id would only replay it.
    let bus = MockBus::scripted(vec![Reply::json(&name_conflict()?)?]);
    let log = bus.log();
    let result = bus
        .into_client()
        .lease_with_operation(
            &sample_request()?,
            Some(OperationId::new("create-1")?),
            Duration::from_secs(5),
        )
        .await;
    assert!(
        matches!(result, Err(ClientError::Denied(LeaseError::NameConflict { .. }))),
        "{result:?}"
    );
    assert_eq!(log.all().len(), 1);
    Ok(())
}

#[tokio::test]
async fn lease_asks_again_while_the_names_lease_wakes() -> TestResult {
    // A suspended named lease starts waking when a create asks for its name;
    // once it runs, the next ask gets it back.
    let mut granted = sample_granted();
    granted.created = LeaseCreation::Existing;
    let bus = MockBus::scripted(vec![
        Reply::json(&LeaseResponse::Denied(LeaseError::LeaseWaking {
            lease_id: lease_id(),
            retry_after_ms: 10,
        }))?,
        Reply::json(&LeaseResponse::Granted(granted.clone()))?,
    ]);
    let log = bus.log();
    let got = bus
        .into_client()
        .lease(&sample_request()?, Duration::from_secs(5))
        .await?;
    assert_eq!(got.lease_id, granted.lease_id);
    let sent = log.all();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].payload, sent[1].payload);
    Ok(())
}

#[tokio::test]
async fn strict_lease_leaves_a_grant_it_waited_for_under_a_held_name() -> TestResult {
    // The lease that held the name belongs to another request, so a strict
    // request that gets it without the CPU limit refuses it but does not
    // cancel it.
    let mut request = sample_request()?;
    request.required_capabilities = Some(CapabilityRequirements {
        needs_cpu_time_limit: CapabilityNeed::Required,
        ..Default::default()
    });
    let mut grant = sample_granted();
    grant.created = LeaseCreation::Existing;
    let bus = MockBus::scripted(vec![
        Reply::json(&name_conflict()?)?,
        Reply::json(&LeaseResponse::Granted(grant))?,
    ]);
    let log = bus.log();
    let result = bus.into_client().lease(&request, Duration::from_secs(5)).await;
    assert!(
        matches!(
            result,
            Err(ClientError::Denied(LeaseError::NoWorkerSatisfiesCapabilities { .. }))
        ),
        "{result:?}"
    );
    assert!(
        log.all()
            .iter()
            .all(|message| message.subject == "sandbox.lease.request")
    );
    Ok(())
}

#[tokio::test]
async fn strict_lease_cancels_a_grant_it_started_even_when_a_retry_reads_it_as_existing() -> TestResult {
    let mut request = sample_request()?;
    request.required_capabilities = Some(CapabilityRequirements {
        needs_cpu_time_limit: CapabilityNeed::Required,
        ..Default::default()
    });
    let mut grant = sample_granted();
    grant.created = LeaseCreation::Existing;
    let bus = MockBus::scripted(vec![
        Reply::json(&launching(10))?,
        Reply::json(&LeaseResponse::Granted(grant.clone()))?,
        Reply::json(&CancelLeaseResponse::Cancelled)?,
    ]);
    let log = bus.log();
    let result = bus.into_client().lease(&request, Duration::from_secs(5)).await;
    assert!(matches!(result,
        Err(ClientError::Transport(trogon_sandbox_client::TransportError::UnconfirmedCapabilityCleanup { lease_id }))
        if lease_id == grant.lease_id
    ));
    assert_eq!(log.all()[2].subject, format!("sandbox.lease.cancel.{}", grant.lease_id));
    Ok(())
}

#[tokio::test]
async fn strict_lease_refuses_unproven_grants_and_cancels_only_created_leases() -> TestResult {
    let mut request = sample_request()?;
    request.required_capabilities = Some(CapabilityRequirements {
        needs_cpu_time_limit: CapabilityNeed::Required,
        ..Default::default()
    });
    for created in [LeaseCreation::Existing, LeaseCreation::Created] {
        let mut grant = sample_granted();
        grant.created = created;
        let bus = MockBus::scripted(vec![
            Reply::json(&LeaseResponse::Granted(grant.clone()))?,
            Reply::json(&CancelLeaseResponse::Cancelled)?,
        ]);
        let log = bus.log();
        let result = bus.into_client().lease(&request, Duration::from_secs(1)).await;
        if created.is_created() {
            assert!(matches!(result,
                Err(ClientError::Transport(trogon_sandbox_client::TransportError::UnconfirmedCapabilityCleanup { lease_id }))
                if lease_id == grant.lease_id
            ));
            assert_eq!(log.all().len(), 2);
            assert_eq!(log.all()[1].subject, format!("sandbox.lease.cancel.{}", grant.lease_id));
            let bus = MockBus::scripted(vec![
                Reply::json(&LeaseResponse::Granted(grant.clone()))?,
                Reply::Timeout,
            ]);
            let err = bus
                .into_client()
                .lease(&request, Duration::from_secs(1))
                .await
                .err()
                .ok_or("unconfirmed capability cleanup should return an error")?;
            assert!(
                matches!(err, ClientError::Transport(trogon_sandbox_client::TransportError::UnconfirmedCapabilityCleanup { lease_id }) if lease_id == grant.lease_id)
            );
        } else {
            assert!(matches!(
                result,
                Err(ClientError::Denied(LeaseError::NoWorkerSatisfiesCapabilities { .. }))
            ));
            assert_eq!(log.only()?.subject, "sandbox.lease.request");
        }
        grant.capabilities.push("cpu_time_limit".into());
        let (client, log) = client_replying(&LeaseResponse::Granted(grant.clone()))?;
        assert_eq!(client.lease(&request, Duration::from_secs(1)).await?, grant);
        assert_eq!(log.only()?.subject, "sandbox.lease.request");
    }
    Ok(())
}

#[tokio::test]
async fn lease_returns_denied_when_broker_denies_quota_exceeded() -> TestResult {
    let error = LeaseError::QuotaExceeded { tenant: tenant()? };
    let (client, _) = client_replying(&LeaseResponse::Denied(error))?;
    let result = client.lease(&sample_request()?, Duration::from_secs(5)).await;
    assert!(matches!(
        result,
        Err(ClientError::Denied(LeaseError::QuotaExceeded { .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn lease_returns_timeout_when_bus_does_not_reply() -> TestResult {
    let client = MockBus::timing_out().into_client();
    let result = client.lease(&sample_request()?, Duration::from_millis(50)).await;
    assert!(matches!(result, Err(ClientError::Timeout(_))));
    Ok(())
}

#[tokio::test]
async fn lease_returns_transport_error_when_bus_fails() -> TestResult {
    let client = MockBus::failing().into_client();
    let result = client.lease(&sample_request()?, Duration::from_secs(1)).await;
    assert!(matches!(result, Err(ClientError::Transport(_))));
    Ok(())
}

#[tokio::test]
async fn lease_returns_transport_error_when_the_reply_is_not_a_lease_response() -> TestResult {
    let client = MockBus::replying("not json".into()).into_client();
    let result = client.lease(&sample_request()?, Duration::from_secs(1)).await;
    assert!(matches!(result, Err(ClientError::Transport(_))));
    Ok(())
}

#[tokio::test]
async fn cancel_succeeds_even_when_bus_drops_message() -> TestResult {
    let bus = MockBus::timing_out();
    let log = bus.log();
    let client = bus.into_client();
    client.cancel(&lease_id()).await?;
    let sent = log.only()?;
    assert_eq!(sent.subject, "sandbox.lease.cancel.lease-1");
    assert_eq!(sent.timeout, Duration::from_secs(2));
    Ok(())
}

#[tokio::test]
async fn api_key_propagated_as_authorization_header() -> TestResult {
    let bus = MockBus::replying_json(&LeaseResponse::Granted(sample_granted()))?;
    let log = bus.log();
    let client = SandboxClient::from_bus(Box::new(bus)).with_api_key("my-secret-key".to_string());
    client.lease(&sample_request()?, Duration::from_secs(5)).await?;
    assert_eq!(log.only()?.authorization().as_deref(), Some("Bearer my-secret-key"));
    Ok(())
}

#[tokio::test]
async fn no_api_key_sends_no_authorization_header() -> TestResult {
    let (client, log) = client_replying(&LeaseResponse::Granted(sample_granted()))?;
    client.lease(&sample_request()?, Duration::from_secs(5)).await?;
    assert!(log.only()?.headers.is_none());
    Ok(())
}

#[tokio::test]
async fn lease_with_operation_sends_the_operation_id_only_when_given() -> TestResult {
    let granted = LeaseResponse::Granted(sample_granted());
    let (client, log) = client_replying(&granted)?;
    client
        .lease_with_operation(
            &sample_request()?,
            Some(OperationId::new("create-1")?),
            Duration::from_secs(1),
        )
        .await?;
    assert_eq!(log.only()?.json()?["operation_id"], "create-1");

    let (client, log) = client_replying(&granted)?;
    client
        .lease_with_operation(&sample_request()?, None, Duration::from_secs(1))
        .await?;
    assert!(log.only()?.json()?.get("operation_id").is_none());
    Ok(())
}

#[tokio::test]
async fn update_tags_applies_and_maps_denial_and_timeout() -> TestResult {
    let (client, log) = client_replying(&UpdateLeaseTagsResponse::Applied)?;
    client.update_tags(&lease_id(), SandboxTags::default()).await?;
    let sent = log.only()?;
    assert_eq!(sent.subject, "sandbox.lease.tags.update.lease-1");
    assert_eq!(sent.timeout, Duration::from_secs(2));

    let denied = UpdateLeaseTagsResponse::Denied(LeaseError::LeaseNotFound { lease_id: lease_id() });
    let (client, _) = client_replying(&denied)?;
    let result = client.update_tags(&lease_id(), SandboxTags::default()).await;
    assert!(matches!(
        result,
        Err(ClientError::Denied(LeaseError::LeaseNotFound { .. }))
    ));

    let client = MockBus::timing_out().into_client();
    let result = client.update_tags(&lease_id(), SandboxTags::default()).await;
    assert!(matches!(result, Err(ClientError::Timeout(_))));
    Ok(())
}

#[tokio::test]
async fn update_network_policy_succeeds_when_broker_applies() -> TestResult {
    let (client, _) = client_replying(&NetworkPolicyUpdateResponse::Applied)?;
    client
        .update_network_policy(&lease_id(), NetworkPolicy::DenyAll)
        .await?;
    Ok(())
}

#[tokio::test]
async fn update_network_policy_returns_denied_when_broker_denies() -> TestResult {
    let error = LeaseError::LeaseNotRunning { lease_id: lease_id() };
    let (client, _) = client_replying(&NetworkPolicyUpdateResponse::Denied(error))?;
    let result = client.update_network_policy(&lease_id(), NetworkPolicy::DenyAll).await;
    assert!(matches!(
        result,
        Err(ClientError::Denied(LeaseError::LeaseNotRunning { .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn extend_timeout_returns_new_deadline_when_applied() -> TestResult {
    let new_deadline = unix(600);
    let (client, _) = client_replying(&ExtendLeaseTimeoutResponse::Extended { new_deadline })?;
    assert_eq!(client.extend_timeout(&lease_id(), 300).await?, new_deadline);
    Ok(())
}

#[tokio::test]
async fn extend_timeout_returns_denied_when_broker_denies() -> TestResult {
    let error = LeaseError::LeaseNotRunning { lease_id: lease_id() };
    let (client, _) = client_replying(&ExtendLeaseTimeoutResponse::Denied(error))?;
    let result = client.extend_timeout(&lease_id(), 300).await;
    assert!(matches!(
        result,
        Err(ClientError::Denied(LeaseError::LeaseNotRunning { .. }))
    ));
    Ok(())
}

#[tokio::test]
async fn a_scripted_timeout_then_a_reply_is_served_in_order() -> TestResult {
    let bus = MockBus::scripted(vec![
        Reply::Timeout,
        Reply::json(&LeaseResponse::Granted(sample_granted()))?,
    ]);
    let client = bus.into_client();
    let first = client.lease(&sample_request()?, Duration::from_secs(1)).await;
    assert!(matches!(first, Err(ClientError::Timeout(_))));
    client.lease(&sample_request()?, Duration::from_secs(1)).await?;
    Ok(())
}

#[tokio::test]
async fn legacy_cancelled_ack_does_not_confirm_strict_cpu_cleanup() -> TestResult {
    strict_cpu_cleanup_remains_unconfirmed(trogon_sandbox_contract::CancelLeaseResponse::Cancelled).await
}

#[tokio::test]
async fn cancel_refusal_does_not_confirm_strict_cpu_cleanup() -> TestResult {
    strict_cpu_cleanup_remains_unconfirmed(trogon_sandbox_contract::CancelLeaseResponse::Denied(
        LeaseError::Backend {
            message: "fixture cancellation refused".into(),
        },
    ))
    .await
}

async fn strict_cpu_cleanup_remains_unconfirmed(cancel: trogon_sandbox_contract::CancelLeaseResponse) -> TestResult {
    let mut request = sample_request()?;
    request.required_capabilities = Some(CapabilityRequirements {
        needs_cpu_time_limit: CapabilityNeed::Required,
        ..Default::default()
    });
    let mut grant = sample_granted();
    grant.created = LeaseCreation::Created;
    let bus = MockBus::scripted(vec![
        Reply::json(&LeaseResponse::Granted(grant.clone()))?,
        Reply::json(&cancel)?,
    ]);
    let log = bus.log();
    let result = bus.into_client().lease(&request, Duration::from_secs(1)).await;
    assert!(
        matches!(result,
            Err(ClientError::Transport(trogon_sandbox_client::TransportError::UnconfirmedCapabilityCleanup { lease_id }))
            if lease_id == grant.lease_id
        ),
        "a cancellation acknowledgement is not terminal release proof"
    );
    assert_eq!(log.all().len(), 2);
    assert_eq!(log.all()[1].subject, format!("sandbox.lease.cancel.{}", grant.lease_id));
    Ok(())
}
