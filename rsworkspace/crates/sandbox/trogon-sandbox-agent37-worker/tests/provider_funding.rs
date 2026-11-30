mod support;

use support::*;
use trogon_sandbox_agent37_worker::{Agent37ApiError, Agent37ProviderError, ApiErrorCode};
use trogon_sandbox_contract::{LeaseId, ProviderDispatchReply, RunCommandRequest};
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
    let response = format!("{:?}", env.provider.cleanup_dispatch(&cleanup).await);
    assert!(!response.contains("mbiguous"), "{response}");
    assert_eq!(env.fake.count("GET", "/v1/instances"), 0);
    Ok(())
}

#[tokio::test]
async fn unfunded_worker_advertises_no_free_capacity_and_skips_create() -> TestResult {
    let env = refused().await?;
    let _ = env.provider.lease_dispatch(&dispatch(&env, "attempt-1")?).await;
    let capacity = env.provider.advertised_capacity().await;
    assert_eq!(capacity.current_leases, capacity.max_concurrent_leases);
    let creates = env.fake.count("POST", "/v1/instances");
    let error = env.provider.lease_dispatch(&dispatch(&env, "attempt-2")?).await.err();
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
