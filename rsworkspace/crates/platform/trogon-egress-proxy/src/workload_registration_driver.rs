use async_nats::jetstream;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use trogon_workload_identity::{IdentityStore, RegistrationError};
use trogon_workload_registration::{LiveReadBackoff, LiveReadError, LiveRegistrationReader};

use crate::constants::LIVE_POLICY_REQUEST_TIMEOUT;
use crate::workload_identity_config::WorkloadIdentityConfig;

#[derive(Debug, thiserror::Error)]
pub enum RegistrationSourceError {
    #[error(transparent)]
    Read(#[from] LiveReadError),
    #[error("registration authority cannot be applied")]
    Authority(#[source] RegistrationError),
}

impl RegistrationSourceError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Read(error) => error.reason(),
            Self::Authority(_) => "authority",
        }
    }
}

/// Keeps this proxy's registration in its [`IdentityStore`] equal to the snapshot the registration producer last
/// published for its scope, through the [`LiveRegistrationReader`] the credential broker also reads with.
///
/// Any failure withdraws the registration, so the proxy stops presenting authenticated material; a later good read
/// restores it. Failures back off and each kind of failure is logged once until it changes or clears.
pub struct RegistrationDriver {
    reader: LiveRegistrationReader,
    identity: IdentityStore,
    backoff: LiveReadBackoff,
}

impl RegistrationDriver {
    /// The caller must authenticate both this NATS server and the scoped reader.
    /// The runtime checks transport configuration before creating the client.
    pub async fn open(
        client: async_nats::Client,
        config: WorkloadIdentityConfig,
        identity: IdentityStore,
    ) -> Result<Self, RegistrationSourceError> {
        timeout(LIVE_POLICY_REQUEST_TIMEOUT, client.flush())
            .await
            .map_err(|_| LiveReadError::Timeout)?
            .map_err(|_| LiveReadError::Disconnected)?;
        Self::open_with(jetstream::new(client), config, identity).await
    }

    pub(crate) async fn open_with(
        jetstream: jetstream::Context,
        config: WorkloadIdentityConfig,
        identity: IdentityStore,
    ) -> Result<Self, RegistrationSourceError> {
        identity.withdraw_registration();
        if identity.config().local() != config.identity().local()
            || identity.config().recovery_fence() != config.identity().recovery_fence()
            || identity.config().endpoint().as_uri() != config.identity().endpoint().as_uri()
        {
            return Err(RegistrationSourceError::Authority(RegistrationError::Scope));
        }
        let mut driver = Self {
            reader: LiveRegistrationReader::new(jetstream, config.live().clone()),
            identity,
            backoff: LiveReadBackoff::new(),
        };
        driver.refresh().await?;
        Ok(driver)
    }

    async fn refresh(&mut self) -> Result<(), RegistrationSourceError> {
        let result = match self.reader.read().await {
            Ok(Some(registration)) => self
                .identity
                .replace_registration(registration)
                .map_err(RegistrationSourceError::Authority),
            Ok(None) => Ok(()),
            Err(error) => Err(error.into()),
        };
        if result.is_err() {
            self.reader.invalidate();
            self.identity.withdraw_registration();
        }
        result
    }

    pub async fn run(mut self, shutdown: CancellationToken) {
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                () = sleep(self.backoff.delay()) => match self.refresh().await {
                    Ok(()) => {
                        if self.backoff.succeeded() {
                            tracing::info!("workload registration restored");
                        }
                    }
                    Err(error) => {
                        if self.backoff.failed(error.reason()) {
                            tracing::warn!(reason = error.reason(), "workload registration unavailable");
                        }
                    }
                },
            }
        }
    }
}

impl Drop for RegistrationDriver {
    fn drop(&mut self) {
        self.identity.withdraw_registration();
    }
}

#[cfg(test)]
mod tests;
