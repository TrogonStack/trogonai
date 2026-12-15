//! Attach a running host to existing storage. A missing stream or bucket
//! must stop startup instead of replacing the history used for replay.

use std::sync::Arc;

use async_nats::jetstream::Context;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_nats::jetstream::ClaimBucket;
use trogon_session_store::{SessionFactCodec, SessionKey, SessionRuntime, SessionStreamProfile};

use crate::provider_connection::custody_inventory::ProviderCustodyInventory;
use crate::provider_connection::history::ProviderConnectionHistory;
use crate::provider_connection::settings_rpc::SettingsError;
use crate::provider_connection::validation::ProviderValidationReceipts;
use crate::provider_connection::validation::session::{
    ApprovedLaunch, JetStreamReadyEvidenceReader, PrimaryInvocationLedger, SessionProviderStores, SessionRoutes,
};

/// Workload identities stay with their respective owners. The relay needs
/// no access to either JetStream context.
pub struct SessionStorage {
    pub sessions: Context,
    pub profile: SessionStreamProfile,
    pub snapshots: String,
    pub providers: Context,
    pub connections_stream: String,
    pub connections_prefix: String,
    pub evidence: ClaimBucket,
}

impl SessionStorage {
    /// Keep the supplied admission policy and sealing authority for the entire
    /// attempt. Every read and write still checks live access independently.
    pub async fn attach<A, C: SessionFactCodec>(
        self,
        launch: ApprovedLaunch,
        admission: Arc<A>,
        codec: Arc<C>,
    ) -> Result<
        (
            Arc<SessionRoutes<JetStreamReadyEvidenceReader, ApprovedLaunch>>,
            Arc<SessionRuntime<impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static, A, C>>,
        ),
        SettingsError,
    > {
        self.attach_routes(launch, admission, codec, None).await
    }

    /// Install a single personal relay, with no direct credential fallback.
    pub async fn attach_personal<A, C: SessionFactCodec>(
        self,
        launch: ApprovedLaunch,
        admission: Arc<A>,
        codec: Arc<C>,
        oauth: crate::provider_connection::validation::session::oauth::PersonalOAuth,
    ) -> Result<
        (
            Arc<SessionRoutes<JetStreamReadyEvidenceReader, ApprovedLaunch>>,
            Arc<SessionRuntime<impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static, A, C>>,
        ),
        SettingsError,
    > {
        self.attach_routes(launch, admission, codec, Some(oauth)).await
    }

    pub(crate) async fn attach_routes<A, C: SessionFactCodec>(
        self,
        launch: ApprovedLaunch,
        admission: Arc<A>,
        codec: Arc<C>,
        oauth: Option<crate::provider_connection::validation::session::oauth::PersonalOAuth>,
    ) -> Result<
        (
            Arc<SessionRoutes<JetStreamReadyEvidenceReader, ApprovedLaunch>>,
            Arc<SessionRuntime<impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static, A, C>>,
        ),
        SettingsError,
    > {
        let tenant = launch.launch.tenant.clone();
        let namespace = launch.launch.key.namespace().clone();
        let store = self
            .profile
            .open_writer(self.sessions, &self.snapshots)
            .await
            .map_err(|_| SettingsError::History)?;
        let evidence =
            JetStreamReadyEvidenceReader::bind(&self.providers, self.evidence, tenant.clone(), namespace.clone())
                .await
                .map_err(|_| SettingsError::History)?;
        let stream = self
            .providers
            .get_stream(self.connections_stream)
            .await
            .map_err(|_| SettingsError::History)?;
        let stores = SessionProviderStores {
            history: ProviderConnectionHistory::new(stream, &self.connections_prefix)
                .map_err(|_| SettingsError::History)?,
            inventory: ProviderCustodyInventory::open(&self.providers)
                .await
                .map_err(|_| SettingsError::Inventory)?,
            receipts: ProviderValidationReceipts::open(&self.providers)
                .await
                .map_err(|_| SettingsError::History)?,
            invocations: PrimaryInvocationLedger::open(&self.providers)
                .await
                .map_err(|_| SettingsError::History)?,
        };
        let mut routes = SessionRoutes::new(tenant, namespace, stores, evidence, launch);
        if let Some(oauth) = oauth {
            routes = routes.with_personal_oauth(oauth);
        }
        Ok((
            Arc::new(routes),
            Arc::new(SessionRuntime::new(Arc::new(store), admission, codec)),
        ))
    }
}
