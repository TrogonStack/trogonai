use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use tokio::time::{Instant, sleep, timeout};
use trogon_nats::{LeaderElection, LeaseRenewInterval, LeaseTtl, NatsKvLease, NatsKvLeaseConfig};
use trogon_std::signal::shutdown_signal;
use uuid::Uuid;

use crate::constants::{IO_TIMEOUT, LEASE_BUCKET, LEASE_KEY, LEASE_SECONDS, RENEW_SECONDS};

pub(super) async fn run(js: &jetstream::Context, service: impl Future<Output = Result<()>>) -> Result<()> {
    let config = NatsKvLeaseConfig::new(
        LEASE_BUCKET,
        LEASE_KEY,
        LeaseTtl::from_secs(LEASE_SECONDS)?,
        LeaseRenewInterval::from_secs(RENEW_SECONDS)?,
    )?;
    let lease = NatsKvLease::provision(js, &config).await?;
    let mut election = LeaderElection::new(lease, Uuid::new_v4().to_string(), config.timing());
    let acquired = timeout(IO_TIMEOUT, election.ensure_leader())
        .await
        .context("scheduler lease timed out")??;
    ensure!(acquired, "another scheduler owns this NATS account");

    // Drop the entire service, including startup and projection catch-up, before releasing.
    let result = {
        let mut service = Box::pin(service);
        let mut shutdown = Box::pin(shutdown_signal());
        loop {
            let last = Instant::now();
            tokio::select! {
                biased;
                () = &mut shutdown => break Ok(()),
                () = sleep(config.renew_interval()) => {
                    ensure!(last.elapsed() + IO_TIMEOUT * 2 < config.ttl(), "scheduler lease deadline missed");
                    let renewed = timeout(IO_TIMEOUT, election.ensure_leader())
                        .await.context("scheduler lease renewal timed out")??;
                    ensure!(renewed, "scheduler lost the lease");
                }
                result = &mut service => break result,
            }
        }
    };
    timeout(IO_TIMEOUT, election.release())
        .await
        .context("scheduler lease release timed out")??;
    result
}
