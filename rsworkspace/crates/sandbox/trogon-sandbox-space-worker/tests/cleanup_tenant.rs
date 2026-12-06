//! A targeted cleanup reaches the provider only once the shared serve loop has matched its signature to exactly the
//! assignment it names; the provider then cleans up only for the tenant that leased the attempt. One for another
//! tenant is refused and leaves the attempt and its sandbox alone.

mod support;

use support::{Rig, TestResult, cleanup_request};
use trogon_sandbox_contract::{ProviderCleanupResponse, TenantId};
use trogon_sandbox_protocol::INVALID_CLEANUP_SCOPE;

const LEASE: &str = "lease-1";
const ATTEMPT: &str = "attempt-1";
/// The tenant the fixture dispatch leases for.
const TENANT: &str = "acme";

#[tokio::test]
async fn a_cleanup_for_the_leasing_tenant_deletes_the_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_targeted(LEASE, ATTEMPT).await?;
    let request = cleanup_request(&rig, LEASE, ATTEMPT, "release")?;

    let response = rig
        .provider
        .cleanup_dispatch(&request, Some(&TenantId::new(TENANT)?))
        .await;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert!(rig.space.state().sandboxes.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_cleanup_for_another_tenant_is_refused_and_keeps_the_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_targeted(LEASE, ATTEMPT).await?;
    let request = cleanup_request(&rig, LEASE, ATTEMPT, "release")?;

    let response = rig
        .provider
        .cleanup_dispatch(&request, Some(&TenantId::new("another-tenant")?))
        .await;

    assert!(
        matches!(&response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE),
        "{response:?}"
    );
    assert_eq!(rig.space.state().sandboxes.len(), 1);
    assert_eq!(rig.provider.heartbeat().await.capacity.current_leases, 1);
    Ok(())
}
