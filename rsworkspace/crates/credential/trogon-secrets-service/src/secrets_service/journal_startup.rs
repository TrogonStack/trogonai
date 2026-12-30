//! Gate configured release and Session traffic on both provider journal issuers.
use std::sync::Arc;

use async_nats::jetstream;
use futures::FutureExt;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::{
    CustodyKeyManagement, DefaultKeyStore, KvProjection, RegistrationStore, RepositoryRegistrationReader,
    journal_generation::{JournalStore, RetainedJournalHistory},
    journal_invalidation::JournalInvalidationPublisher,
};
use trogon_sealing::{DataKeyRef, SeriesId, ShareWraps};
use trogon_session_store::{OldestRetainedJournalGenerationError, OldestRetainedJournalGenerationReader};
use trogon_std::ReadFile;

use super::{SecretsServiceError, until_either_stops};
use crate::broker::startup::{ConfiguredKeyDataPlaneTokens, ConfiguredKeyDataPlaneTransport, NativeConnectorStartup};
use crate::broker_token_envelope::CustodyTokenSetKeySeries;
use crate::journal_lease_issuer::{JournalLeaseIssuerConnections, NativeJournalLeaseIssuer, NativeJournalLeaseIssuers};
use crate::{AdmissionLimit, JournalLeaseBootConfig, JournalLeaseStoreConnections, TenantAccount};

type Keys = CustodyTokenSetKeySeries<DefaultKeyStore, KvProjection, RepositoryRegistrationReader<RegistrationStore>>;
type Kms = CustodyKeyManagement<ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens>;

struct JournalHistory(OldestRetainedJournalGenerationReader);

impl RetainedJournalHistory for JournalHistory {
    type Error = OldestRetainedJournalGenerationError;

    fn series(&self) -> &SeriesId {
        self.0.series()
    }

    async fn oldest_retained(&self) -> Result<Option<(DataKeyRef, ShareWraps)>, Self::Error> {
        Ok(self
            .0
            .oldest_retained()
            .await?
            .map(|entry| (entry.key_ref().clone(), entry.wraps().clone())))
    }
}

pub(super) struct PreparedJournals {
    issuers: NativeJournalLeaseIssuers<Keys, Kms, JournalHistory>,
    primary: JournalLeaseIssuerConnections,
    recovery: JournalLeaseIssuerConnections,
}

impl PreparedJournals {
    pub(super) async fn open(
        boot: JournalLeaseBootConfig,
        tenant: &TenantAccount,
        authority: &NativeConnectorStartup,
        fs: Arc<dyn ReadFile + Send + Sync>,
    ) -> Result<Self, SecretsServiceError> {
        let pair = boot.connect().await?;
        let (left, primary) = open_store(
            pair.primary,
            JournalStore::PrimaryCompletions,
            tenant,
            authority,
            fs.clone(),
        )
        .await?;
        let (right, recovery) =
            open_store(pair.recoveries, JournalStore::SenderRecoveries, tenant, authority, fs).await?;
        Ok(Self {
            issuers: NativeJournalLeaseIssuers::new(left, right)?,
            primary,
            recovery,
        })
    }

    pub(super) async fn serve<F: Future<Output = Result<(), SecretsServiceError>>>(
        self,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        run: impl FnOnce(CancellationToken) -> F,
    ) -> Result<(), SecretsServiceError> {
        serve_after_ready(
            shutdown,
            move |stop, ready| {
                async move {
                    self.issuers
                        .serve(self.primary, self.recovery, limit, stop, move || {
                            let _ = ready.send(());
                        })
                        .await
                        .map_err(SecretsServiceError::JournalIssuer)
                }
                .boxed()
            },
            run,
        )
        .await
    }
}

async fn open_store(
    connected: JournalLeaseStoreConnections,
    store: JournalStore,
    tenant: &TenantAccount,
    authority: &NativeConnectorStartup,
    fs: Arc<dyn ReadFile + Send + Sync>,
) -> Result<
    (
        NativeJournalLeaseIssuer<Keys, Kms, JournalHistory>,
        JournalLeaseIssuerConnections,
    ),
    SecretsServiceError,
> {
    let JournalLeaseStoreConnections {
        issue,
        monitor,
        history,
        xkey,
        inventory,
    } = connected;
    let publisher = JournalInvalidationPublisher::bind(jetstream::new(issue.clone()), store).await?;
    let custody = authority
        .open_configured_journal_generation_custody(tenant, store, fs, publisher)
        .await?;
    let reader = OldestRetainedJournalGenerationReader::open(jetstream::new(history), custody.series().clone())
        .await
        .map_err(|_| SecretsServiceError::JournalHistory)?;
    let issuer = NativeJournalLeaseIssuer::new(inventory, custody, xkey, JournalHistory(reader))?;
    Ok((issuer, JournalLeaseIssuerConnections { issue, monitor }))
}

async fn serve_after_ready<S, R>(
    shutdown: CancellationToken,
    serve: impl FnOnce(CancellationToken, oneshot::Sender<()>) -> S,
    run: impl FnOnce(CancellationToken) -> R,
) -> Result<(), SecretsServiceError>
where
    S: Future<Output = Result<(), SecretsServiceError>>,
    R: Future<Output = Result<(), SecretsServiceError>>,
{
    let (ready, started) = oneshot::channel();
    let (issuers, services) = until_either_stops(
        &shutdown,
        |stop| serve(stop, ready),
        |stop| async move {
            tokio::select! {
                biased;
                () = stop.cancelled() => return Ok(()),
                signal = started => signal.map_err(|_| SecretsServiceError::JournalLeaseStartupRequired)?,
            }
            run(stop).await
        },
    )
    .await;
    issuers.and(services)
}

#[cfg(test)]
mod tests;
