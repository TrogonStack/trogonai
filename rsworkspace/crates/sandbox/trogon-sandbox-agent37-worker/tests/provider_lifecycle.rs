mod support;

use serde_json::json;
use support::*;
use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_protocol::Provider;

#[tokio::test]
async fn lease_creates_one_instance_with_ownership_metadata() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    assert!(env.provider.holds_lease(&lease).await);
    assert_eq!(env.provider.current_leases().await, 1);
    let create = env
        .fake
        .calls()
        .into_iter()
        .find(|call| call.method == "POST" && call.path == "/v1/instances")
        .ok_or("no create call")?;
    assert!(create.body["metadata"].is_object());
    assert_eq!(env.fake.instances().len(), 1);
    Ok(())
}

#[tokio::test]
async fn cancel_deletes_the_instance() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.cancel(&lease).await?;
    assert!(env.fake.instances().is_empty());
    assert!(!env.provider.holds_lease(&lease).await);
    Ok(())
}

#[tokio::test]
async fn lease_over_the_limit_is_refused() -> TestResult {
    let env = Env::start().await?;
    env.provider.lease(&request()?, &LeaseId::new("a")).await?;
    env.provider.lease(&request()?, &LeaseId::new("b")).await?;
    assert!(env.provider.lease(&request()?, &LeaseId::new("c")).await.is_err());
    assert_eq!(env.fake.instances().len(), 2);
    Ok(())
}

#[tokio::test]
async fn create_failure_leaves_no_lease() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.create_status = Some(402));
    let lease = LeaseId::new("lease-1");
    assert!(env.provider.lease(&request()?, &lease).await.is_err());
    assert!(!env.provider.holds_lease(&lease).await);
    Ok(())
}

#[tokio::test]
async fn instance_without_echoed_metadata_is_deleted() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.echo_metadata = false);
    assert!(env.provider.lease(&request()?, &LeaseId::new("l")).await.is_err());
    assert!(env.fake.instances().is_empty());
    Ok(())
}

#[tokio::test]
async fn exposed_port_without_https_url_is_destroyed() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.public_scheme = "http");
    let request = request_with(|wire| wire["spec"]["exposed_ports"] = json!([8080]))?;
    assert!(env.provider.lease(&request, &LeaseId::new("l")).await.is_err());
    assert!(env.fake.instances().is_empty());
    Ok(())
}

#[tokio::test]
async fn recover_deletes_owned_instances_after_restart() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    let env = env.restarted()?;
    assert_eq!(env.provider.recover().await?, 1);
    assert!(!env.provider.holds_lease(&lease).await);
    assert!(env.fake.instances().is_empty());
    Ok(())
}

#[tokio::test]
async fn pause_sleeps_and_thaw_starts() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.pause(&lease).await?;
    assert_eq!(env.fake.count("POST", "/sleep"), 1);
    env.provider.thaw(&lease).await?;
    assert_eq!(env.fake.count("POST", "/start"), 1);
    Ok(())
}

#[tokio::test]
async fn pause_retries_while_the_instance_is_busy() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.fake.with(|state| state.sleep_errors = vec![(409, "try_again")]);
    env.provider.pause(&lease).await?;
    assert_eq!(env.fake.count("POST", "/sleep"), 2);
    Ok(())
}

#[tokio::test]
async fn pause_fails_when_memory_cannot_be_saved() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.fake
        .with(|state| state.sleep_errors = vec![(502, "memory_not_saved")]);
    assert!(matches!(
        env.provider.pause(&lease).await,
        Err(trogon_sandbox_contract::LeaseError::Backend { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn a_second_pause_still_reports_that_the_memory_was_not_saved() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.fake
        .with(|state| state.sleep_errors = vec![(502, "memory_not_saved")]);
    assert!(env.provider.pause(&lease).await.is_err());
    // The instance now sleeps without its memory, and Agent37 answers a repeated sleep with success.
    assert!(matches!(
        env.provider.pause(&lease).await,
        Err(trogon_sandbox_contract::LeaseError::Backend { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn release_is_idempotent() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.release(&lease).await?;
    env.provider.release(&lease).await?;
    assert!(env.fake.instances().is_empty());
    Ok(())
}

#[tokio::test]
async fn domain_comes_from_the_public_port_without_credentials() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    let request = request_with(|wire| wire["spec"]["exposed_ports"] = json!([8080]))?;
    env.provider.lease(&request, &lease).await?;
    let response = serde_json::to_string(&env.provider.get_domain(&lease, 8080).await)?;
    assert!(response.contains("example.test"));
    assert!(!response.contains(KEY));
    let unexposed = serde_json::to_string(&env.provider.get_domain(&lease, 9999).await)?;
    assert!(!unexposed.contains("example.test"));
    Ok(())
}
