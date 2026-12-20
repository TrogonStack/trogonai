use super::cpu_limit_tests::CountingEngine;
use super::*;
use trogon_sandbox_contract::{GuestArchitecture, GuestRuntime, SandboxSpec};
use trogon_sandbox_protocol::GuestUnsupportedError;

use crate::support_tests::{lease_request_with, spec_parts};

/// Leases a spec that names an `amd64` guest on a worker whose daemon runs `host`, and counts the containers asked for.
/// The engine refuses every create, so the lease fails either way.
async fn lease_amd64_on(host: GuestArchitecture) -> Result<(anyhow::Error, usize), Box<dyn Error>> {
    let nats = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let engine = Arc::new(CountingEngine::default());
    let (provider, _) = provider_with(&api, nats.client().await, engine.clone()).await?;
    let provider = provider.with_guest(Some(GuestRuntime::native_linux(host)));
    let mut parts = spec_parts()?;
    parts.platform = serde_json::from_value(serde_json::json!({
        "guest": { "os": "linux", "architecture": "amd64" },
    }))?;
    let req = lease_request_with("guest-lease", SandboxSpec::new(parts)?)?;
    let refused = provider
        .lease_locked(&req, &LeaseId::new("guest-lease"))
        .await
        .err()
        .ok_or("the engine refuses every create")?;
    api.shutdown().await?;
    Ok((refused, engine.creates.load(Ordering::SeqCst)))
}

#[tokio::test]
async fn a_lease_for_another_guest_platform_is_refused_before_a_container_is_created() -> Result<(), Box<dyn Error>> {
    let (error, creates) = lease_amd64_on(GuestArchitecture::Arm64).await?;
    let advertised = error
        .downcast_ref::<GuestUnsupportedError>()
        .ok_or_else(|| format!("{error:?}"))?
        .advertised();
    assert_eq!(advertised, Some(GuestRuntime::native_linux(GuestArchitecture::Arm64)));
    assert_eq!(creates, 0);
    Ok(())
}

#[tokio::test]
async fn a_lease_for_the_guest_platform_of_the_worker_reaches_the_engine() -> Result<(), Box<dyn Error>> {
    let (error, creates) = lease_amd64_on(GuestArchitecture::Amd64).await?;
    assert!(error.downcast_ref::<GuestUnsupportedError>().is_none(), "{error:?}");
    assert_eq!(creates, 1);
    Ok(())
}
