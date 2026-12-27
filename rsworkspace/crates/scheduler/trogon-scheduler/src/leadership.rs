//! Holds the exclusive ownership a scheduler store needs.
//!
//! [`ExecutionRuntime`](crate::processor::execution::ExecutionRuntime) must have one owner at a
//! time. Every process that embeds it runs it through [`run_as_leader`].

use std::time::Duration;

use async_nats::jetstream::{self, kv};
use tokio::time::{Instant, sleep, timeout};
use trogon_nats::{
    LeaderElection, NatsKvLease, NatsKvLeaseConfig,
    lease::{EnsureLeaderError, LeaseError},
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum LeadershipError<E> {
    #[error("failed to open the scheduler lease: {0}")]
    Provision(#[source] LeaseError),
    #[error("scheduler lease failed: {0}")]
    Lease(#[source] EnsureLeaderError),
    #[error("scheduler lease release failed: {0}")]
    Release(#[source] kv::DeleteError),
    #[error("scheduler lease timed out")]
    TimedOut,
    #[error("scheduler lease deadline missed")]
    DeadlineMissed,
    #[error("scheduler lost the lease")]
    Lost,
    #[error(transparent)]
    Service(E),
}

/// Runs `service` for as long as this process holds the lease. `None` means another process holds
/// it and `service` never started.
///
/// `io_timeout` bounds each lease request. The service is dropped, including any startup it is
/// still doing, before the lease is released.
pub async fn run_as_leader<T, E>(
    js: &jetstream::Context,
    config: &NatsKvLeaseConfig,
    io_timeout: Duration,
    service: impl Future<Output = Result<T, E>>,
) -> Result<Option<T>, LeadershipError<E>> {
    let lease = NatsKvLease::provision(js, config)
        .await
        .map_err(LeadershipError::Provision)?;
    let mut election = LeaderElection::new(lease, Uuid::new_v4().to_string(), config.timing());
    let acquired = timeout(io_timeout, election.ensure_leader())
        .await
        .map_err(|_| LeadershipError::TimedOut)?
        .map_err(LeadershipError::Lease)?;
    if !acquired {
        return Ok(None);
    }
    let result = {
        let mut service = Box::pin(service);
        loop {
            let last = Instant::now();
            tokio::select! {
                biased;
                () = sleep(config.renew_interval()) => {
                    if last.elapsed() + io_timeout * 2 >= config.ttl() {
                        return Err(LeadershipError::DeadlineMissed);
                    }
                    let renewed = timeout(io_timeout, election.ensure_leader())
                        .await
                        .map_err(|_| LeadershipError::TimedOut)?
                        .map_err(LeadershipError::Lease)?;
                    if !renewed {
                        return Err(LeadershipError::Lost);
                    }
                }
                result = &mut service => break result,
            }
        }
    };
    timeout(io_timeout, election.release())
        .await
        .map_err(|_| LeadershipError::TimedOut)?
        .map_err(LeadershipError::Release)?;
    result.map(Some).map_err(LeadershipError::Service)
}

#[cfg(test)]
mod tests;
