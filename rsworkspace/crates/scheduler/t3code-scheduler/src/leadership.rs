use std::convert::Infallible;

use anyhow::{Context, Result};
use async_nats::jetstream;
use trogon_nats::{LeaseRenewInterval, LeaseTtl, NatsKvLeaseConfig};
use trogon_scheduler::leadership::run_as_leader;
use trogon_std::signal::shutdown_signal;

use crate::constants::{IO_TIMEOUT, LEASE_BUCKET, LEASE_KEY, LEASE_SECONDS, RENEW_SECONDS};

pub(super) async fn run(js: &jetstream::Context, service: impl Future<Output = Result<()>>) -> Result<()> {
    let config = NatsKvLeaseConfig::new(
        LEASE_BUCKET,
        LEASE_KEY,
        LeaseTtl::from_secs(LEASE_SECONDS)?,
        LeaseRenewInterval::from_secs(RENEW_SECONDS)?,
    )?;
    let service = async {
        tokio::select! {
            biased;
            () = shutdown_signal() => Ok::<_, Infallible>(Ok(())),
            result = service => Ok(result),
        }
    };
    run_as_leader(js, &config, IO_TIMEOUT, service)
        .await?
        .context("another scheduler owns this NATS account")?
}
