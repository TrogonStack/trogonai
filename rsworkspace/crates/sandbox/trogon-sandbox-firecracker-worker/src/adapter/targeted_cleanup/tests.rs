//! A targeted cleanup reaches the provider only once the shared serve loop has matched its signature to exactly the
//! attempt it names; the provider then cleans up only for the tenant that leased the attempt. One for another tenant
//! is refused and leaves the attempt as it was.

use std::sync::Arc;

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, TenantId,
};
use trogon_sandbox_oci::OciImageRef;
use trogon_sandbox_protocol::{AttemptPhase, INVALID_CLEANUP_SCOPE};

use crate::FirecrackerConfig;
use crate::adapter::FirecrackerProvider;
use crate::adapter::test_support::TestResult;
use crate::config::{BaseRootfs, FirecrackerBinary, KernelImage, StateDir};
use crate::process::DirectLauncher;

const LEASE: &str = "signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant the fixture request leases for.
const TENANT: &str = "t";

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

/// A provider holding `LEASE`'s `ATTEMPT` for `TENANT` in its ledger, failed before any VM was made.
async fn attempted(state: &std::path::Path) -> Boxed<(FirecrackerProvider, LeaseAttemptIdentity)> {
    let mut config = FirecrackerConfig::new(
        FirecrackerBinary::new("false"),
        KernelImage::new("/k"),
        BaseRootfs::new(state.join("base")),
        StateDir::new(state),
    );
    config.default_image = OciImageRef::parse_unqualified("guest:1");
    let launcher = Arc::new(DirectLauncher::new(config.binary.clone()));
    let provider = FirecrackerProvider::new(config, launcher)?;
    let identity = attempt_identity(&provider, ATTEMPT).await?;
    let ledger = provider.dispatch_ledger().await?;
    let failed = ledger
        .dispatch(&identity, &TenantId::new(TENANT)?, || async {
            provider.resources.begin(&identity).await?;
            Err::<trogon_sandbox_contract::ProviderLease, _>(anyhow::anyhow!("refused before any VM was made"))
        })
        .await;
    assert!(failed.is_err(), "{failed:?}");
    Ok((provider, identity))
}

async fn attempt_identity(provider: &FirecrackerProvider, attempt: &str) -> Boxed<LeaseAttemptIdentity> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new(LEASE),
        provider: ProviderKind::Firecracker,
        target: DispatchTarget {
            worker_id: provider.dispatch_ledger().await?.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(attempt)?,
            epoch: Some(LeaseEpoch::new(1)?),
        },
    })
}

/// The release of `identity`.
fn release(identity: &LeaseAttemptIdentity) -> ProviderCleanupRequest {
    ProviderCleanupRequest {
        identity: identity.clone(),
        intent: CancelIntent::Release,
    }
}

async fn phase(provider: &FirecrackerProvider) -> Boxed<AttemptPhase> {
    let states = provider.dispatch_ledger().await?.try_states().await?;
    Ok(states.first().ok_or("no attempt")?.phase)
}

#[tokio::test]
async fn a_cleanup_for_the_leasing_tenant_is_confirmed() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;

    let response = provider
        .cleanup_dispatch(&release(&identity), Some(&TenantId::new(TENANT)?))
        .await;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cleanup_for_another_tenant_is_refused_and_leaves_the_attempt() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;
    let before = phase(&provider).await?;

    let response = provider
        .cleanup_dispatch(&release(&identity), Some(&TenantId::new("another-tenant")?))
        .await;

    assert!(
        matches!(&response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE),
        "{response:?}"
    );
    assert_eq!(phase(&provider).await?, before);
    Ok(())
}
