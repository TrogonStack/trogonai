#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "test assertions may fail loudly"
)]

mod support;

use serde_json::json;
use support::*;
use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_protocol::Provider;

#[tokio::test]
async fn lease_creates_one_machine_from_the_configured_template() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    assert!(env.provider.holds_lease(&lease).await);
    assert_eq!(env.provider.current_leases().await, 1);
    let create = env
        .fake
        .calls()
        .into_iter()
        .find(|call| call.method == "POST" && call.path == "/v1/machines")
        .ok_or("no create call")?;
    assert_eq!(create.body["templateId"], TEMPLATE);
    assert_eq!(create.body["vcpus"], 2);
    assert_eq!(create.body["memMiB"], 4096);
    assert!(create.body["metadata"].is_object());
    assert_eq!(env.fake.machines().len(), 1);
    Ok(())
}

#[tokio::test]
async fn cancel_deletes_the_machine() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.cancel(&lease).await?;
    assert!(env.fake.machines().is_empty());
    assert!(!env.provider.holds_lease(&lease).await);
    Ok(())
}

#[tokio::test]
async fn lease_over_the_limit_is_refused() -> TestResult {
    let env = Env::start().await?;
    env.provider.lease(&request()?, &LeaseId::new("a")).await?;
    env.provider.lease(&request()?, &LeaseId::new("b")).await?;
    assert!(env.provider.lease(&request()?, &LeaseId::new("c")).await.is_err());
    assert_eq!(env.fake.machines().len(), 2);
    Ok(())
}

#[tokio::test]
async fn create_failure_leaves_no_lease() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.create_status = Some(429));
    let lease = LeaseId::new("lease-1");
    assert!(env.provider.lease(&request()?, &lease).await.is_err());
    assert!(!env.provider.holds_lease(&lease).await);
    Ok(())
}

#[tokio::test]
async fn machine_without_echoed_metadata_is_deleted() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.echo_metadata = false);
    assert!(env.provider.lease(&request()?, &LeaseId::new("l")).await.is_err());
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn recover_deletes_owned_machines_after_restart() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    let env = env.restarted()?;
    assert_eq!(env.provider.recover().await?, 1);
    assert!(!env.provider.holds_lease(&lease).await);
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn pause_suspends_and_resume_wakes_the_machine() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.pause(&lease).await?;
    assert_eq!(env.fake.count("POST", "/suspend"), 1);
    env.provider.resume(&lease).await?;
    assert_eq!(env.fake.count("POST", "/resume"), 1);
    Ok(())
}

#[tokio::test]
async fn pause_and_resume_can_be_repeated() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.pause(&lease).await?;
    env.provider.pause(&lease).await?;
    env.provider.resume(&lease).await?;
    env.provider.resume(&lease).await?;
    assert_eq!(env.fake.machines().len(), 1);
    Ok(())
}

#[tokio::test]
async fn pause_failure_is_reported() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.fake.with(|state| state.suspend_status = Some(409));
    assert!(env.provider.pause(&lease).await.is_err());
    Ok(())
}

#[tokio::test]
async fn resume_failure_is_reported() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.pause(&lease).await?;
    env.fake.with(|state| state.resume_status = Some(503));
    assert!(env.provider.resume(&lease).await.is_err());
    Ok(())
}

#[tokio::test]
async fn resume_without_process_preservation_is_reported() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.pause(&lease).await?;
    env.fake.with(|state| state.resume_processes_preserved = Some(false));
    let error = env
        .provider
        .resume(&lease)
        .await
        .expect_err("a fresh boot is not a memory-preserving resume");
    assert!(matches!(error, trogon_sandbox_contract::LeaseError::Backend { .. }));
    Ok(())
}

#[tokio::test]
async fn release_is_idempotent() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.release(&lease).await?;
    env.provider.release(&lease).await?;
    assert!(env.fake.machines().is_empty());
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

#[tokio::test]
async fn exposed_port_without_https_url_is_destroyed() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.public_scheme = "http");
    let request = request_with(|wire| wire["spec"]["exposed_ports"] = json!([8080]))?;
    assert!(env.provider.lease(&request, &LeaseId::new("l")).await.is_err());
    assert!(env.fake.machines().is_empty());
    Ok(())
}
