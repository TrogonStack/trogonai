//! A targeted cleanup reaches the provider only once the shared serve loop has matched its signature to exactly the
//! assignment it names; the provider then cleans up only for the tenant that leased the attempt. One for another
//! tenant is refused and leaves the attempt and its Machine alone.

mod support;

use support::*;
use trogon_sandbox_contract::{ProviderCleanupResponse, TenantId};
use trogon_sandbox_protocol::INVALID_CLEANUP_SCOPE;

const LEASE: &str = "signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant the fixture dispatch leases for.
const TENANT: &str = "test";

/// An env holding `LEASE` through `ATTEMPT`'s Machine.
async fn leased() -> Boxed<Env> {
    let env = Env::start().await?;
    let dispatch = dispatch_payload(&env, LEASE, Some(ATTEMPT), request_json(), vec![])?;
    env.provider.lease_dispatch(&dispatch).await?;
    assert_eq!(env.fly.machines().len(), 1);
    Ok(env)
}

#[tokio::test]
async fn a_cleanup_for_the_leasing_tenant_destroys_the_machine() -> TestResult {
    let env = leased().await?;
    let request = cleanup_request(&env, LEASE, ATTEMPT, "release")?;

    let response = env
        .provider
        .cleanup_dispatch(&request, Some(&TenantId::new(TENANT)?))
        .await;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert!(env.fly.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_cleanup_for_another_tenant_is_refused_and_keeps_the_machine() -> TestResult {
    let env = leased().await?;
    let request = cleanup_request(&env, LEASE, ATTEMPT, "release")?;

    let response = env
        .provider
        .cleanup_dispatch(&request, Some(&TenantId::new("another-tenant")?))
        .await;

    assert!(
        matches!(&response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE),
        "{response:?}"
    );
    assert_eq!(env.fly.machines().len(), 1);
    Ok(())
}
