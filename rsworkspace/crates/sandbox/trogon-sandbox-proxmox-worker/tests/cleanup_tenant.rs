//! A targeted cleanup reaches the provider only once the shared serve loop has matched its signature to exactly the
//! assignment it names; the provider then cleans up only for the tenant that leased the attempt. One for another
//! tenant is refused and leaves the attempt and its VM alone.

mod support;

use serde_json::{Value, json};
use support::*;
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse, TenantId};
use trogon_sandbox_protocol::INVALID_CLEANUP_SCOPE;

const LEASE: &str = "signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant the fixture dispatch leases for.
const TENANT: &str = "test";

fn target_json(env: &Env) -> Value {
    json!({"worker_id": env.provider.dispatch_ledger().worker_id().as_str(), "attempt_id": ATTEMPT})
}

/// An env holding `LEASE` through `ATTEMPT`'s VM.
async fn leased() -> Boxed<Env> {
    let env = Env::start().await?;
    let dispatch = serde_json::from_value(json!({
        "lease_id": LEASE,
        "request": request_json(),
        "target": target_json(&env),
    }))?;
    env.provider.lease_dispatch(&dispatch).await?;
    assert!(env.fake.clone_exists());
    Ok(env)
}

/// The release of `LEASE`'s `ATTEMPT`.
fn release(env: &Env) -> Boxed<ProviderCleanupRequest> {
    Ok(serde_json::from_value(json!({
        "identity": {"lease_id": LEASE, "provider": "proxmox", "target": target_json(env)},
        "intent": "release",
    }))?)
}

#[tokio::test]
async fn a_cleanup_for_the_leasing_tenant_destroys_the_vm() -> TestResult {
    let env = leased().await?;

    let response = env
        .provider
        .cleanup_dispatch(&release(&env)?, Some(&TenantId::new(TENANT)?))
        .await;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert!(!env.fake.clone_exists());
    Ok(())
}

#[tokio::test]
async fn a_cleanup_for_another_tenant_is_refused_and_keeps_the_vm() -> TestResult {
    let env = leased().await?;

    let response = env
        .provider
        .cleanup_dispatch(&release(&env)?, Some(&TenantId::new("another-tenant")?))
        .await;

    assert!(
        matches!(&response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE),
        "{response:?}"
    );
    assert!(env.fake.clone_exists());
    Ok(())
}
