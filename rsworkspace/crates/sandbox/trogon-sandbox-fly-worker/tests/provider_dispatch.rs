//! What a targeted dispatch gets when the broker sends it again, or sends a new attempt for a released lease.

mod support;

use serde_json::json;
use support::*;
use trogon_sandbox_contract::{LeaseId, ProviderCleanupResponse};
use trogon_sandbox_fly_worker::FlyProviderError;
use trogon_sandbox_protocol::{Provider, SizedResource};

#[tokio::test]
async fn a_repeated_targeted_dispatch_returns_the_same_receipt_without_a_second_machine() -> TestResult {
    let env = Env::start().await?;
    let dispatch = dispatch_payload(&env, "repeated", Some("attempt-a"), request_json(), vec![])?;

    let first = env.provider.lease_dispatch(&dispatch).await?;
    let second = env.provider.lease_dispatch(&dispatch).await?;

    assert_eq!(first, second);
    assert_eq!(env.fly.count("POST", "/machines"), 1);
    assert_eq!(env.fly.machines().len(), 1);
    Ok(())
}

/// The ledger gives a lease id one attempt per worker, so an old attempt can never gain authority over a later
/// machine for the same lease.
#[tokio::test]
async fn a_new_attempt_for_a_released_lease_is_refused_without_a_machine() -> TestResult {
    let env = Env::start().await?;
    let first = dispatch_payload(&env, "reused", Some("attempt-a"), request_json(), vec![])?;
    env.provider.lease_dispatch(&first).await?;
    let release = cleanup_request(&env, "reused", "attempt-a", "release")?;
    assert!(matches!(
        env.provider.cleanup_dispatch(&release, None).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));

    let second = dispatch_payload(&env, "reused", Some("attempt-b"), request_json(), vec![])?;
    let outcome = env.provider.lease_dispatch(&second).await;

    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(env.fly.count("POST", "/machines"), 1);
    assert!(env.fly.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_size_outside_the_advertised_ranges_is_refused_by_the_shared_check() -> TestResult {
    let env = Env::start().await?;
    for (field, value, resource) in [
        ("vcpu_millis", 64_000, SizedResource::VcpuMillis),
        ("disk_mib", 2048, SizedResource::DiskMib),
    ] {
        let sized = request_with(|wire| wire["spec"][field] = json!(value))?;
        let mut payload = dispatch_payload(&env, "sized", None, request_json(), vec![])?;
        payload.request = sized;
        let denied = env.provider.lease_dispatch(&payload).await;
        assert!(
            matches!(&denied, Err(FlyProviderError::Resource(refusal)) if refusal.resource() == resource),
            "{field}={value}: {denied:?}"
        );
        assert!(env.fly.calls().is_empty());
    }
    // A request below one core is rounded up to a whole shared CPU rather than refused.
    let small = request_with(|wire| wire["spec"]["vcpu_millis"] = json!(500))?;
    env.provider.lease(&small, &LeaseId::new("small")).await?;
    assert_eq!(env.fly.machines().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_for_another_guest_platform_is_refused_by_the_shared_check() -> TestResult {
    let env = Env::start().await?;
    let mut payload = dispatch_payload(&env, "foreign", None, request_json(), vec![])?;
    payload.request = request_with(|wire| {
        wire["spec"]["platform"] = json!({"guest": {"os": "linux", "architecture": "arm64"}});
    })?;
    let denied = env.provider.lease_dispatch(&payload).await;
    assert!(matches!(denied, Err(FlyProviderError::Guest(_))), "{denied:?}");
    assert!(env.fly.calls().is_empty());
    Ok(())
}
