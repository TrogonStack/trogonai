mod support;

use support::*;
use trogon_sandbox_agent37_worker::{Agent37ApiError, Agent37ProviderError, ApiErrorCode, ExecOutput, FundingFlag};
use trogon_sandbox_contract::{LeaseId, ProviderCleanupResponse, ProviderDispatchReply, RunCommandRequest, TenantId};
use trogon_sandbox_protocol::{Provider, targeted_failure_reply};

const REASON: &str = "wallet cannot cover this instance";

async fn refused() -> Boxed<Env> {
    let env = Env::start().await?;
    env.fake.with(|state| state.create_status = Some(402));
    Ok(env)
}

fn dispatch(env: &Env, attempt: &str) -> Boxed<trogon_sandbox_contract::ProviderDispatchPayload> {
    dispatch_payload(env, "lease-1", Some(attempt), request_json())
}

#[test]
fn error_code_parses_both_envelope_shapes() {
    let nested = ApiErrorCode::parse(br#"{"error":{"code":"insufficient_balance","message":"secret"}}"#);
    assert_eq!(nested.as_ref().map(ApiErrorCode::as_str), Some("insufficient_balance"));
    let flat = ApiErrorCode::parse(br#"{"error":"instance_suspended"}"#);
    assert_eq!(flat.as_ref().map(ApiErrorCode::as_str), Some("instance_suspended"));
    assert!(ApiErrorCode::parse(br#"{"error":"Not A Code!"}"#).is_none());
}

#[tokio::test]
async fn refused_create_is_a_launch_failure_with_a_clear_reason() -> TestResult {
    let env = refused().await?;
    let error = env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await.err();
    let error = error.ok_or("the lease was granted")?;
    match targeted_failure_reply(&error) {
        ProviderDispatchReply::LaunchFailed { provider_error } => {
            assert!(provider_error.contains(REASON), "{provider_error}");
            assert!(!provider_error.contains("secret detail"));
        }
        other => return Err(format!("unexpected reply {other:?}").into()),
    }
    assert!(env.provider.is_unfunded());
    assert_eq!(env.fake.count("DELETE", ""), 0);
    assert_eq!(env.fake.count("GET", "/v1/instances"), 0);
    Ok(())
}

#[tokio::test]
async fn cleanup_of_a_refused_attempt_succeeds_without_a_search() -> TestResult {
    let env = refused().await?;
    let _ = env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await;
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "release")?;
    let response = env.provider.cleanup_dispatch(&cleanup).await;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(env.fake.count("GET", "/v1/instances"), 0);
    Ok(())
}

#[tokio::test]
async fn cleanup_of_a_refused_attempt_after_a_restart_needs_no_search() -> TestResult {
    let env = refused().await?;
    let _ = env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await;
    let env = env.restarted()?;
    let listed = env.fake.count("GET", "/v1/instances");
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "release")?;
    let response = env.provider.cleanup_dispatch(&cleanup).await;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(env.fake.count("GET", "/v1/instances"), listed);
    Ok(())
}

#[tokio::test]
async fn cleanup_after_a_restart_of_an_oversize_attempt_needs_no_search() -> TestResult {
    let env = Env::start().await?;
    let oversize = request_with(|wire| wire["spec"]["memory_mib"] = serde_json::json!(1_000_000))?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), serde_json::to_value(&oversize)?)?;
    assert!(env.provider.lease_dispatch(&payload).await.is_err());
    let env = env.restarted()?;
    let listed = env.fake.count("GET", "/v1/instances");
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "release")?;
    let response = env.provider.cleanup_dispatch(&cleanup).await;
    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert_eq!(env.fake.count("GET", "/v1/instances"), listed);
    assert_eq!(env.fake.count("POST", "/v1/instances"), 0);
    Ok(())
}

#[tokio::test]
async fn a_replayed_attempt_is_answered_while_the_wallet_is_empty() -> TestResult {
    let env = Env::start().await?;
    let granted = dispatch(&env, "attempt-1")?;
    env.provider.lease_dispatch(&granted).await?;
    env.fake.with(|state| state.create_status = Some(402));
    let next = dispatch_payload(&env, "lease-2", Some("attempt-2"), request_json())?;
    assert!(env.provider.lease_dispatch(&next).await.is_err());
    assert!(env.provider.is_unfunded());
    env.provider.lease_dispatch(&granted).await?;
    Ok(())
}

#[test]
fn a_clear_decided_before_a_newer_refusal_does_not_undo_it() {
    let flag = FundingFlag::default();
    flag.mark_unfunded();
    let before_billing_read = flag.generation();
    flag.mark_unfunded();
    flag.mark_funded_since(before_billing_read);
    assert!(flag.is_unfunded());
    flag.mark_funded_since(flag.generation());
    assert!(!flag.is_unfunded());
}

#[test]
fn an_exec_response_missing_a_documented_field_is_refused() {
    let whole = serde_json::json!({"exit_code": 0, "stdout": "", "stderr": "", "truncated": false});
    assert!(serde_json::from_value::<ExecOutput>(whole).is_ok());
    let cut = serde_json::json!({"exit_code": 0, "stdout": "", "stderr": ""});
    assert!(serde_json::from_value::<ExecOutput>(cut).is_err());
}

#[tokio::test]
async fn a_cleanup_signed_for_another_tenant_destroys_nothing() -> TestResult {
    let env = Env::start().await?;
    env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await?;
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "purge")?;
    let other: TenantId = serde_json::from_value(serde_json::json!("other"))?;
    let response = env.provider.cleanup_dispatch_as(&cleanup, &other).await;
    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert_eq!(env.fake.instances().len(), 1);
    Ok(())
}

#[tokio::test]
async fn unfunded_worker_advertises_no_free_capacity_and_skips_create() -> TestResult {
    let env = refused().await?;
    let _ = env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await;
    let capacity = env.provider.advertised_capacity().await;
    assert_eq!(capacity.current_leases, capacity.max_concurrent_leases);
    let creates = env.fake.count("POST", "/v1/instances");
    let next = dispatch_payload(&env, "lease-2", Some("attempt-2"), request_json())?;
    let error = env.provider.lease_dispatch(&next).await.err();
    assert!(matches!(
        error,
        Some(Agent37ProviderError::Api(Agent37ApiError::InsufficientBalance))
    ));
    assert!(env.provider.lease(&request()?, &LeaseId::new("other")).await.is_err());
    assert_eq!(env.fake.count("POST", "/v1/instances"), creates);
    Ok(())
}

#[tokio::test]
async fn funded_billing_restores_capacity_and_a_failed_read_does_not() -> TestResult {
    let env = refused().await?;
    let _ = env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await;
    env.fake.with(|state| state.billing_fails = true);
    env.provider.advertised_capacity().await;
    assert!(env.provider.is_unfunded());
    env.fake.with(|state| {
        state.billing_fails = false;
        state.past_due = true;
        state.balance_usd = 5.0;
    });
    env.provider.advertised_capacity().await;
    assert!(env.provider.is_unfunded());
    env.fake.with(|state| {
        state.past_due = false;
        state.create_status = None;
    });
    let capacity = env.provider.advertised_capacity().await;
    assert!(!env.provider.is_unfunded());
    assert_eq!(capacity.current_leases, 0);
    let fresh = dispatch_payload(&env, "lease-2", Some("attempt-3"), request_json())?;
    env.provider.lease_dispatch(&fresh).await?;
    assert_eq!(env.fake.instances().len(), 1);
    Ok(())
}

#[tokio::test]
async fn suspended_instance_exec_is_reported_clearly_and_flags_the_worker() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.fake.with(|state| state.exec_suspended = true);
    let run: RunCommandRequest = serde_json::from_value(
        serde_json::json!({"lease_id": lease.as_str(), "command": ["echo", "hi"], "timeout_seconds": 5}),
    )?;
    let error = env.provider.run_command(&run).await.err().ok_or("the command ran")?;
    assert!(
        matches!(error, Agent37ProviderError::Api(Agent37ApiError::InstanceSuspended)),
        "{error}"
    );
    assert!(env.provider.is_unfunded());
    Ok(())
}
