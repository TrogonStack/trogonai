//! A targeted attempt journals itself before its VM is cloned, so an attempt that failed before then asked Proxmox
//! for nothing, and its cleanup is confirmed without a destroy rather than refused on every retry.

mod support;

use axum::http::Method;
use serde_json::{Value, json};
use support::*;
use trogon_sandbox_contract::{LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload};
use trogon_sandbox_protocol::Provider;
use trogon_sandbox_proxmox_worker::ProxmoxProviderError;

fn target_json(env: &Env, attempt: &str) -> Value {
    json!({"worker_id": env.provider.dispatch_ledger().worker_id().as_str(), "attempt_id": attempt})
}

fn dispatch_payload(env: &Env, lease: &str, attempt: &str) -> Boxed<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": lease,
        "request": request_json(),
        "target": target_json(env, attempt),
    }))?)
}

fn release_request(env: &Env, lease: &str, attempt: &str) -> Boxed<ProviderCleanupRequest> {
    Ok(serde_json::from_value(json!({
        "identity": {"lease_id": lease, "provider": "proxmox", "target": target_json(env, attempt)},
        "intent": "release",
    }))?)
}

fn calls_matching(env: &Env, matches: impl Fn(&Call) -> bool) -> usize {
    env.fake.calls().iter().filter(|call| matches(call)).count()
}

fn deletes(env: &Env) -> usize {
    calls_matching(env, |call| call.method == Method::DELETE)
}

fn clones(env: &Env) -> usize {
    calls_matching(env, |call| call.path.ends_with("/clone"))
}

fn attempt_journal(env: &Env, attempt: &str) -> std::path::PathBuf {
    env.state_dir().join("attempts").join(format!("{attempt}.json"))
}

#[tokio::test]
async fn a_cleanup_of_an_attempt_refused_before_its_journal_is_confirmed_without_a_destroy() -> TestResult {
    let env = Env::start().await?;
    env.provider.lease(&request()?, &LeaseId::new("one")).await?;
    env.provider.lease(&request()?, &LeaseId::new("two")).await?;

    let refused = env
        .provider
        .lease_dispatch(&dispatch_payload(&env, "three", "attempt-a")?)
        .await;
    assert!(matches!(refused, Err(ProxmoxProviderError::Capacity)), "{refused:?}");
    assert!(!attempt_journal(&env, "attempt-a").exists());

    let response = env
        .provider
        .cleanup_dispatch(&release_request(&env, "three", "attempt-a")?, None)
        .await;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(deletes(&env), 0);
    assert!(env.provider.holds_lease(&LeaseId::new("one")).await);
    assert!(env.provider.holds_lease(&LeaseId::new("two")).await);
    Ok(())
}

/// The attempt's journal is written first, so a failure writing the lease's journal leaves an attempt that never
/// reached its clone and that the lease does not name.
#[tokio::test]
async fn a_cleanup_of_an_attempt_that_failed_writing_the_lease_journal_is_confirmed_without_a_destroy() -> TestResult {
    let env = Env::start().await?;
    std::fs::create_dir_all(env.journal("unjournaled"))?;

    let failed = env
        .provider
        .lease_dispatch(&dispatch_payload(&env, "unjournaled", "attempt-b")?)
        .await;
    assert!(failed.is_err(), "{failed:?}");
    assert!(attempt_journal(&env, "attempt-b").exists());
    assert_eq!(clones(&env), 0);
    std::fs::remove_dir(env.journal("unjournaled"))?;

    let response = env
        .provider
        .cleanup_dispatch(&release_request(&env, "unjournaled", "attempt-b")?, None)
        .await;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(deletes(&env), 0);
    assert_eq!(clones(&env), 0);
    assert!(!attempt_journal(&env, "attempt-b").exists());
    assert_eq!(env.provider.current_leases().await, 0);
    Ok(())
}
