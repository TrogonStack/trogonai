//! The provider conformance suite against the worker with a real guest.

use std::sync::Arc;

use trogon_sandbox_conformance::{Target, assert_conforms};
use trogon_sandbox_contract::ProviderKind;
use trogon_sandbox_protocol::DispatchSigner;

use crate::host_program::real;
use crate::support::{Fixture, TestResult};

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn the_worker_conforms() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let isolation = &worker.beat.profile.isolation;
    let mut target = Target::new(nats.client.clone(), ProviderKind::Wasmkernel).for_worker(&worker.beat)?;
    target.image = "alpine".into();
    target.strict_unknown_command_exit = true;
    target.graceful_stop = isolation.supports_graceful_stop.is_supported();
    target.file_ops = isolation.supports_file_ops.is_supported();
    target.checkpoint_running_unsupported = true;
    target.redispatch_idempotent = true;
    // The egress check also wants a lease with an open network to compare with, which this worker refuses.
    target.denied_connect_fails = false;
    target.signer = Some(Arc::new(DispatchSigner::new("wasmkernel-worker-test", [42; 32])));
    assert_conforms(&target).await?;
    nats.wait_for_held(0).await?;
    assert!(nats.lease_folders()?.is_empty() && worker.hosts().await?.is_empty());
    Ok(())
}
