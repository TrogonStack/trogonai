use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{EgressEnforcementLevel, ProviderKind, WorkerCapabilities, WorkerId};
use trogon_sandbox_protocol::subjects::worker_heartbeat;

use super::{build_heartbeat, spawn_heartbeat_after_intake};
use crate::{IsolationBackendKind, PROFILE, profile_for_backend};

#[test]
fn the_heartbeat_carries_the_advertised_profile() -> Result<(), Box<dyn Error>> {
    let heartbeat = build_heartbeat(&WorkerId::new("w")?, 4, 1, &PROFILE);
    assert_eq!(heartbeat.provider, ProviderKind::Subprocess);
    assert_eq!(heartbeat.capacity.max_concurrent_leases, 4);
    assert_eq!(heartbeat.capacity.current_leases, 1);
    assert_eq!(heartbeat.profile, *PROFILE);
    assert_eq!(heartbeat.capacity.capabilities, WorkerCapabilities::from(&*PROFILE));
    Ok(())
}

#[test]
fn an_unisolated_backend_advertises_no_egress_enforcement() -> Result<(), Box<dyn Error>> {
    let profile = profile_for_backend(IsolationBackendKind::None);
    let heartbeat = build_heartbeat(&WorkerId::new("w")?, 4, 0, &profile);
    assert_eq!(
        heartbeat.profile.isolation.egress_enforcement,
        EgressEnforcementLevel::None
    );
    assert!(!heartbeat.profile.isolation.supports_domain_allowlist.is_supported());
    Ok(())
}

#[tokio::test]
async fn no_heartbeat_is_published_until_intake_is_open() -> Result<(), Box<dyn Error>> {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let worker_id = WorkerId::new("heartbeat-order")?;
    let mut heartbeats = client
        .subscribe(worker_heartbeat(ProviderKind::Subprocess, &worker_id))
        .await?;
    client.flush().await?;
    let cancel = CancellationToken::new();
    let (intake_ready, intake_open) = tokio::sync::oneshot::channel();
    let heartbeat_task = spawn_heartbeat_after_intake(
        intake_open,
        client.clone(),
        worker_id,
        4,
        Arc::new(|| 0),
        PROFILE.clone(),
        cancel.clone(),
    );

    let early = tokio::time::timeout(Duration::from_millis(500), heartbeats.next()).await;
    assert!(early.is_err(), "a heartbeat went out before intake opened: {early:?}");

    intake_ready
        .send(())
        .map_err(|()| "the heartbeat task dropped its receiver")?;
    let first = tokio::time::timeout(Duration::from_secs(10), heartbeats.next()).await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(10), heartbeat_task)
        .await
        .map_err(|_| "the heartbeat task did not stop after cancel")??;
    assert!(
        matches!(first, Ok(Some(_))),
        "no heartbeat followed the intake signal: {first:?}"
    );
    Ok(())
}
