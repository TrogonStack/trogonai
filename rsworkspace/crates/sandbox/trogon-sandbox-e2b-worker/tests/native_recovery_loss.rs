//! A restart that finds a granted sandbox gone, or another sandbox answering for it, starts without adopting the
//! lease and leaves it to the broker's signed cleanup.
#![cfg(target_os = "linux")]

mod authority_support;
mod ensure_support;
mod native_access_support;
mod native_command_support;
mod native_process_support;
mod native_recovery_response_support;
mod restart_support;
mod worker_process_support;

use std::sync::atomic::Ordering;

use trogon_sandbox_contract::ProviderCleanupResponse;

use ensure_support::Boxed;
use native_recovery_response_support::{Facade, Fault};
use restart_support::{Fixture, Lease, counters, snapshot};

const ASSIGNMENTS: &str = "sandbox-e2b-assignments";

/// Restarts the worker with `fault` in place of the native answer, then releases the lease with the native answer
/// back. Returns whether the release deleted the sandbox.
async fn released_after_loss(fault: Fault) -> Result<bool, Boxed> {
    let fixture = Fixture::start("native-loss-fixture", 97).await?;
    let facade = Facade::start(&fixture.api.url).await?;
    let (mut producer, healthy) = fixture.boot(&facade.url, &fixture.native.url).await?;
    let lease = Lease::new(&healthy, "native-loss", &[])?;
    lease.grant(&fixture).await?;
    let assignments = snapshot(&fixture.context, ASSIGNMENTS).await?;
    producer.kill()?;
    fixture.api.control.recovered_access.store(true, Ordering::SeqCst);
    let before = counters(&fixture.api.control);
    facade.set_fault(Some(fault));

    let (mut restarted, _) = fixture.boot(&facade.url, &fixture.native.url).await?;
    let mut expected = before;
    expected[4] += 1;
    assert!(
        restarted.is_alive()? && facade.counts().injected == 1 && counters(&fixture.api.control) == expected,
        "the restart must look the sandbox up once and start without touching it"
    );
    assert!(
        snapshot(&fixture.context, ASSIGNMENTS).await? == assignments,
        "a lost lease must keep its exact assignment for the cleanup"
    );

    facade.set_fault(None);
    let released = lease.release(&fixture).await?;
    assert!(
        matches!(released, ProviderCleanupResponse::Cleaned { .. }),
        "the signed cleanup of a lost lease must confirm: {released:?}"
    );
    let deleted = fixture.api.control.product_removed.load(Ordering::SeqCst);
    restarted.stop()?;
    facade.shutdown().await;
    fixture.finish().await?;
    Ok(deleted)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_found_gone_on_restart_is_released_without_a_delete() -> Result<(), Boxed> {
    assert!(!released_after_loss(Fault::NotFound).await?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_another_identity_answers_for_on_restart_is_deleted_by_its_release() -> Result<(), Boxed> {
    assert!(released_after_loss(Fault::ForeignIdentity).await?);
    Ok(())
}
