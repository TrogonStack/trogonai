//! Attach a running host to existing storage. A missing stream or bucket
//! must stop startup instead of replacing the history used for replay.

use std::sync::Arc;

use async_nats::jetstream::Context;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_nats::jetstream::ClaimBucket;
#[cfg(any(test, feature = "trusted-acp-peer"))]
use trogon_session_plan::ManagedReadyPlanIdentity;
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};
#[cfg(any(test, feature = "trusted-acp-peer"))]
use trogon_session_store::ReadyPlanAuthority;
use trogon_session_store::{SessionAdmissionLease, SessionFactCodec, SessionKey, SessionRuntime, SessionStreamProfile};

#[cfg(any(test, feature = "trusted-acp-peer"))]
use super::SessionWorker;
use super::{BoundHost, ManagedSessionWorker};
use crate::provider_connection::custody_inventory::ProviderCustodyInventory;
use crate::provider_connection::history::ProviderConnectionHistory;
use crate::provider_connection::session_writer::{ManagedSessionFactCodec, ManagedSessionWriter};
use crate::provider_connection::settings_rpc::SettingsError;
#[cfg(test)]
use crate::provider_connection::transport::ProviderTransport;
use crate::provider_connection::validation::ProviderValidationReceipts;
#[cfg(any(test, feature = "trusted-acp-peer"))]
use crate::provider_connection::validation::session::ApprovedPrimaryAccess;
use crate::provider_connection::validation::session::{
    ApprovedLaunch, AttemptApprovals, JetStreamReadyEvidenceReader, PrimaryAccessPins, PrimaryInvocationLedger,
    ReadyLaunch, SessionProviderStores, SessionRoutes, SupervisedSessionScope, TurnHost,
};
use trogon_secrets_client::SessionInvalidationWatermark;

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

/// Deployment-owned capabilities for one approved managed Session.
pub struct ManagedAssignment<O> {
    pub scope: SupervisedSessionScope,
    /// Independent inventory pins. The worker reads both grants itself.
    pub launch: ReadyLaunch,
    pub access: PrimaryAccessPins,
    pub approvals: AttemptApprovals,
    pub owners: Arc<O>,
    pub host: TurnHost,
    pub guest: BoundHost,
    /// Test-only one-shot TLS transport installed onto Session routes at attach.
    #[cfg(test)]
    pub(crate) turn_transport: Option<ProviderTransport>,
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

    /// Assemble a ready-to-run Session owner from independently supplied approvals.
    ///
    /// Attaches existing storage, pins both approval generations with
    /// `review_lease`, then reuses the Ready and primary checks used at install
    /// time. Does not mint approvals, credentials or Team assignments.
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub async fn attach_approved_worker<A, C>(
        self,
        launch: ApprovedLaunch,
        access: ApprovedPrimaryAccess,
        admission: Arc<A>,
        codec: Arc<C>,
        host: TurnHost,
        guest: BoundHost,
    ) -> Result<
        SessionWorker<
            impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
            A,
            C,
            JetStreamReadyEvidenceReader,
            ApprovedLaunch,
        >,
        SettingsError,
    >
    where
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
    {
        let (routes, runtime) = self.attach(launch, admission, codec).await?;
        let lease = routes.review_lease(&access).map_err(|_| SettingsError::Policy)?;
        routes
            .authorize_worker(&runtime, &access, &host, guest.component.digest().as_bytes())
            .await
            .map_err(|_| SettingsError::Policy)?;
        lease.require_live().map_err(|_| SettingsError::Policy)?;
        Ok(SessionWorker {
            routes,
            runtime,
            access: Arc::new(access),
            host,
            guest,
        })
    }

    /// Bind authenticated execution and lease identities to the existing
    /// Session. Launch, primary access and individual turns require separate grants.
    pub async fn attach_managed_worker<O, W>(
        self,
        assignment: ManagedAssignment<O>,
        writer: &ManagedSessionWriter<W>,
    ) -> Result<
        ManagedSessionWorker<
            impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static + use<O, W>,
            O,
            ManagedSessionFactCodec<W>,
            JetStreamReadyEvidenceReader,
            ApprovedLaunch,
        >,
        SettingsError,
    >
    where
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
        W: SessionInvalidationWatermark,
    {
        let ManagedAssignment {
            scope,
            launch,
            access,
            approvals,
            owners,
            host,
            guest,
            #[cfg(test)]
            turn_transport,
        } = assignment;
        if scope.tenant != access.tenant || scope.key != access.key {
            return Err(SettingsError::Policy);
        }
        let (launch, access) = approvals
            .watch_worker(launch, access)
            .await
            .map_err(|_| SettingsError::Policy)?;
        let runtime = writer
            .open(scope, &self.profile, self.sessions.clone(), &self.snapshots, owners)
            .await
            .map_err(|_| SettingsError::History)?;
        let routes = Arc::new(self.provider_routes(launch).await?);
        #[cfg(test)]
        if let Some(transport) = turn_transport {
            routes.set_turn_transport(transport);
        }
        let (_, lease) = routes
            .authorize_managed_worker(&runtime, &access, &host, guest.component.digest().as_bytes())
            .await
            .map_err(|_| SettingsError::Policy)?;
        lease.require_live().map_err(|_| SettingsError::Policy)?;
        Ok(ManagedSessionWorker {
            routes,
            runtime,
            access: Arc::new(access),
            approvals,
            host,
            guest,
        })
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
        let store = self
            .profile
            .open_writer(self.sessions.clone(), &self.snapshots)
            .await
            .map_err(|_| SettingsError::History)?;
        let mut routes = self.provider_routes(launch).await?;
        if let Some(oauth) = oauth {
            routes = routes.with_personal_oauth(oauth);
        }
        Ok((
            Arc::new(routes),
            Arc::new(SessionRuntime::new(Arc::new(store), admission, codec)),
        ))
    }

    async fn provider_routes(
        self,
        launch: ApprovedLaunch,
    ) -> Result<SessionRoutes<JetStreamReadyEvidenceReader, ApprovedLaunch>, SettingsError> {
        let tenant = launch.launch.tenant.clone();
        let namespace = launch.launch.key.namespace().clone();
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
        Ok(SessionRoutes::new(tenant, namespace, stores, evidence, launch))
    }
}
