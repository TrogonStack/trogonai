//! Binary startup. A requested issuer must join the broker's shutdown boundary.

#[cfg(feature = "connector-authority")]
use futures::FutureExt;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use trogon_std::{ReadFile, env::ReadEnv};

use super::{SecretsService, SecretsServiceError};
#[cfg(feature = "connector-authority")]
use crate::{NativeSessionLeaseIssuer, SessionInvalidationPublisher, SessionLeaseBootConfig};
use crate::{SessionLeaseStartup, broker};

impl SecretsService {
    /// Run the configured native services. Only the enabled issuer reads
    /// dedicated boot material. Startup failure never falls back to releases.
    pub async fn run_configured<F>(
        self,
        env: &impl ReadEnv,
        fs: Arc<F>,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        F: ReadFile + Send + Sync + 'static,
    {
        match &self.config.session_lease {
            SessionLeaseStartup::Disabled if self.config.journal_lease_boot_file.is_some() => {
                Err(SecretsServiceError::JournalLeaseStartupRequired)
            }
            SessionLeaseStartup::Disabled => {
                if self.config.broker.enabled {
                    let broker = broker::prepare(&self.config, &self.sources)
                        .await
                        .map_err(SecretsServiceError::BrokerStartup)?;
                    self.run_with_native_broker(broker, shutdown).await
                } else {
                    self.run(shutdown).await
                }
            }
            SessionLeaseStartup::Enabled(policy) => {
                #[cfg(not(feature = "connector-authority"))]
                {
                    let _ = (policy, env, fs);
                    Err(SecretsServiceError::SessionLeaseBrokerRequired)
                }
                #[cfg(feature = "connector-authority")]
                {
                    if !self.config.broker.enabled {
                        return Err(SecretsServiceError::SessionLeaseBrokerRequired);
                    }
                    let path = self
                        .config
                        .session_lease_boot_file
                        .as_deref()
                        .ok_or(SecretsServiceError::SessionLeaseBootRequired)?;
                    let boot = SessionLeaseBootConfig::load(path, fs.as_ref(), env)?;
                    if boot.issuer_public_key() == self.sources.sealer.public_key() {
                        return Err(SecretsServiceError::SessionLeaseSharedKey);
                    }
                    boot.require_separate_release(&self.config.nats)?;
                    let journals = self
                        .config
                        .journal_lease_boot_file
                        .as_deref()
                        .map(|path| {
                            let pair = crate::JournalLeaseBootConfig::load(path, policy.tenant(), fs.as_ref(), env)?;
                            pair.require_separate_release(&self.config.nats)?;
                            pair.require_separate_release_xkey(&self.sources.sealer.public_key())?;
                            pair.require_separate_session(&boot)?;
                            Ok::<_, SecretsServiceError>(pair)
                        })
                        .transpose()?;
                    let startup = async {
                        let broker = broker::prepare(&self.config, &self.sources).await?;
                        let authority = broker.connector_startup()?;
                        let journals = match journals {
                            Some(pair) => Some(
                                Box::pin(super::journal_startup::PreparedJournals::open(
                                    pair,
                                    policy.tenant(),
                                    &authority,
                                    fs.clone(),
                                ))
                                .await?,
                            ),
                            None => None,
                        };
                        let (issuer_client, monitor_client, key) = boot.connect().await?;
                        let publisher =
                            SessionInvalidationPublisher::bind(async_nats::jetstream::new(issuer_client.clone()))
                                .await?;
                        let custody = authority
                            .open_configured_session_generation_custody(policy, fs, publisher)
                            .await?;
                        let history = authority.retained_session_generations(&custody).await?;
                        let reconciliation = crate::SessionLeaseBackend::new(
                            custody.clone(),
                            trogon_key_custody::session_generation::SessionGenerationRegistry::bind(
                                async_nats::jetstream::new(issuer_client.clone()),
                            )
                            .await
                            .map_err(|error| {
                                SecretsServiceError::SessionLeaseIssuer(crate::NativeSessionLeaseIssuerError::Registry(
                                    error,
                                ))
                            })?,
                            history,
                        );
                        let issuer = NativeSessionLeaseIssuer::new(policy.clone(), custody, key, reconciliation)
                            .map_err(SecretsServiceError::SessionLeaseIssuer)?;
                        Ok::<_, SecretsServiceError>((broker, issuer, issuer_client, monitor_client, journals))
                    };
                    let (broker, issuer, client, monitor, journals) = tokio::select! {
                        biased;
                        () = shutdown.cancelled() => return Ok(()),
                        result = startup => result?,
                    };
                    match journals {
                        None => {
                            self.run_with_native_broker_and_session_lease_issuer(
                                broker, issuer, client, monitor, shutdown,
                            )
                            .await
                        }
                        Some(journals) => {
                            let limit = self.config.admission_limit;
                            journals
                                .serve(limit, shutdown, move |stop| {
                                    // Only the supervised callback may consume the opt-in setting.
                                    let mut service = self;
                                    service.config.journal_lease_boot_file = None;
                                    service
                                        .run_with_native_broker_and_session_lease_issuer(
                                            broker, issuer, client, monitor, stop,
                                        )
                                        .boxed()
                                })
                                .await
                        }
                    }
                }
            }
        }
    }
}
