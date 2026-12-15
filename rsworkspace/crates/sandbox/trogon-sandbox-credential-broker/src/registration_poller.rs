use async_nats::jetstream;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use trogon_workload_registration::{LiveReadBackoff, LiveReadError, LiveRegistration, LiveRegistrationReader};

use crate::WorkloadRegistrations;

/// Keeps one scope's set in [`WorkloadRegistrations`] equal to the snapshot the registration producer last published
/// to its live bucket (ADR#0098), through the [`LiveRegistrationReader`] the egress proxy also reads with.
///
/// Any failure withdraws the scope, so attestation fails closed; a later good read restores it. Failures back off, so
/// a bucket that appears after the broker starts is not asked for every second, and each kind of failure is logged
/// once until it changes or clears.
pub(crate) struct RegistrationPoller {
    reader: LiveRegistrationReader,
    scope: String,
    registrations: WorkloadRegistrations,
    backoff: LiveReadBackoff,
}

impl RegistrationPoller {
    pub(crate) fn new(
        jetstream: jetstream::Context,
        live: LiveRegistration,
        registrations: WorkloadRegistrations,
    ) -> Self {
        let scope = live.key();
        Self {
            reader: LiveRegistrationReader::new(jetstream, live),
            scope,
            registrations,
            backoff: LiveReadBackoff::new(),
        }
    }

    pub(crate) async fn run(mut self, shutdown: CancellationToken) {
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                () = sleep(self.backoff.delay()) => match self.refresh().await {
                    Ok(()) => {
                        if self.backoff.succeeded() {
                            tracing::info!(scope = %self.scope, "grant registrations restored");
                        }
                    }
                    Err(error) => {
                        if self.backoff.failed(error.reason()) {
                            tracing::warn!(scope = %self.scope, reason = error.reason(), %error, "grant registrations unavailable");
                        }
                    }
                },
            }
        }
        self.registrations.withdraw(&self.scope);
    }

    pub(crate) async fn refresh(&mut self) -> Result<(), LiveReadError> {
        let result = match self.reader.read().await {
            Ok(Some(set)) => {
                if self.registrations.replace(&self.scope, set) {
                    Ok(())
                } else {
                    Err(LiveReadError::Rollback)
                }
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.reader.invalidate();
            self.registrations.withdraw(&self.scope);
        }
        result
    }
}

#[cfg(test)]
mod tests;
