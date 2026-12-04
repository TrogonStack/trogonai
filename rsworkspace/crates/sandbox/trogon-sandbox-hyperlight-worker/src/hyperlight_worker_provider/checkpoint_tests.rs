use std::sync::Arc;

use serde_json::json;
use trogon_sandbox_contract::{LeaseError, LeaseId, LeaseRequest};
use trogon_sandbox_oci::{OciClient, OciClientConfig};
use trogon_sandbox_protocol::{AuthorityHost, Provider};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::HyperlightWorkerProvider;
use crate::{HyperlightRuntime, HypervisorError, WasmHypervisor};

fn counter_fixture() -> anyhow::Result<(
    tempfile::TempDir,
    HyperlightWorkerProvider<WasmHypervisor>,
    LeaseRequest,
)> {
    let root = tempfile::tempdir()?;
    std::fs::copy(
        SystemEnv.var("HYPERLIGHT_TEST_MODULE")?,
        root.path().join("counter.aot"),
    )?;
    let runtime = HyperlightRuntime::new(
        WasmHypervisor::default(),
        root.path().to_owned(),
        1,
        Arc::new(OciClient::new(OciClientConfig::default())?),
        String::new(),
    )?;
    let provider = HyperlightWorkerProvider::new(runtime, 2);
    let request: LeaseRequest = serde_json::from_value(json!({
        "tenant": "acme", "provider_pref": ["hyperlight"], "ttl_seconds": 60, "idempotency_key": "counter",
        "spec": { "image": {"kind":"registry","reference":{"registry":"","repository":"counter.aot"}},
                  "workspace":{"empty":{}}, "cpu_seconds":1, "memory_mib":64 }
    }))?;
    Ok((root, provider, request))
}

async fn add_to_counter(
    provider: &HyperlightWorkerProvider<WasmHypervisor>,
    lease: &LeaseId,
    value: i32,
) -> Result<i32, crate::HyperlightError> {
    provider
        .runtime
        .with_guest(lease, move |_, held| {
            Ok(held
                .guest
                .sandbox_mut()
                .call_guest_function::<i32>("add_to_counter", (value,))
                .map_err(HypervisorError::failed)?)
        })
        .await
}

#[tokio::test]
#[ignore = "requires KVM or WHP and HYPERLIGHT_TEST_MODULE"]
async fn resets_the_same_lease_to_named_and_granted_guest_memory() -> anyhow::Result<()> {
    let (_root, provider, request) = counter_fixture()?;
    let lease = LeaseId::new("counter");
    provider.lease(&request, &lease).await?;
    let authority = provider.held_leases().await?;
    let add = |value| add_to_counter(&provider, &lease, value);
    assert_eq!(add(7).await?, 7);
    let checkpoint = provider.checkpoint(&lease).await?;
    assert_eq!(add(11).await?, 18);
    provider.reset(&lease, Some(checkpoint.clone())).await?;
    assert_eq!(add(1).await?, 8);
    provider.reset(&lease, None).await?;
    assert_eq!(add(1).await?, 1);
    provider.reset(&lease, Some(checkpoint.clone())).await?;
    assert_eq!(add(0).await?, 7);
    assert_eq!(provider.held_leases().await?, authority);

    let other = LeaseId::new("other");
    provider.lease(&request, &other).await?;
    assert!(matches!(
        provider.reset(&other, Some(checkpoint.clone())).await,
        Err(LeaseError::CheckpointNotFound { .. })
    ));
    provider.cancel(&lease).await?;
    provider.lease(&request, &lease).await?;
    assert!(matches!(
        provider.reset(&lease, Some(checkpoint)).await,
        Err(LeaseError::CheckpointNotFound { .. })
    ));
    Ok(())
}

/// Reproduce the worker-local latency estimates in the capability profile. Keep grant, guest
/// mutations and cancellation outside the measured interval.
#[tokio::test]
#[ignore = "requires KVM or WHP and HYPERLIGHT_TEST_MODULE"]
async fn measure_lease_checkpoint_and_reset_p50() -> anyhow::Result<()> {
    use std::time::Instant;
    let (_root, provider, request) = counter_fixture()?;
    let lease = LeaseId::new("timing");
    let mut captures = Vec::new();
    let mut resets = Vec::new();
    for _ in 0..11 {
        provider.lease(&request, &lease).await?;
        for _ in 0..9 {
            add_to_counter(&provider, &lease, 1).await?;
            let start = Instant::now();
            let checkpoint = provider.checkpoint(&lease).await?;
            captures.push(start.elapsed());
            add_to_counter(&provider, &lease, 1).await?;
            let start = Instant::now();
            provider.reset(&lease, Some(checkpoint)).await?;
            resets.push(start.elapsed());
        }
        provider.cancel(&lease).await?;
    }
    captures.sort_unstable();
    resets.sort_unstable();
    println!(
        "checkpoint_p50_us={} reset_p50_us={}",
        captures[captures.len() / 2].as_micros(),
        resets[resets.len() / 2].as_micros()
    );
    Ok(())
}
