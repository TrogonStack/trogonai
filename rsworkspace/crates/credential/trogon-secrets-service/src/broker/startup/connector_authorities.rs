use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_nats::jetstream::{self, Context, kv, stream};
use serde::Deserialize;
use trogon_connection_audit::{AuditReadError, ConnectionAuditReader, relay_journal::JetStreamRelayJournal};
use trogon_connector_control::authorization_attempts::{AuthorizationAttemptStore, AuthorizationAttemptStoreError};
use trogon_connector_control::connection_grants::{ConnectionGrantReadError, ConnectionGrantReader};
use trogon_connector_control::connection_permissions::{ConnectionPermissionReadError, ConnectionPermissionReader};
use trogon_connector_control::egress_permissions::{EgressPermissionHistoryError, JetStreamEgressPermissions};
use trogon_connector_control::operator_admission::ActionAuthority;
use trogon_decider_nats::{JetStreamStore, ProtectedHistoryError, SubjectScopeError, require_protected_history};
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_key_custody::{KeyCustodyRead, KeyCustodyStoreConfig, KeyCustodyStoreError};
use trogon_nats::{ConnectError, NatsAuth, NatsConfig, NatsSettings};
use trogon_secret_store::{OpenBaoChildTokens, OpenBaoNameError, OpenBaoPolicyName, OpenBaoTokenRole};
use trogon_std::ReadFile;
use trogon_std::env::ReadEnv;
use trogonai_proto::connections::types::v1alpha1::credential_resource_parent::Scope;
use trogonai_proto::connections::types::v1alpha1::{CredentialResourceParent, ProjectResourceParent};
use trogonai_proto::secrets::broker::v1alpha1::{AcquisitionRecipient, AcquisitionRef};
use trogonai_proto::secrets::credentials::state::v1alpha1::Credential;
use trogonai_proto::secrets::v1alpha1::SecretRef;

use crate::account_identity::history_authority::{
    AccountIdentityProbeWorkerRegistry, ConnectorAccountIdentityAuthority, ConnectorAccountIdentityHistory,
    RuntimeIdentityConnections,
};
use crate::account_identity::{AccountIdentityAuthority, AccountIdentityKeys, RegistryScope};
use crate::broker::NativeBrokerPorts;
use crate::broker::admission::{
    AccountBoundStanding, AdmissionError, AdmissionLeaseState, ConnectionAuditEvidence, ConnectionAuditHistory,
    ConnectionGrantHistory, ConnectionPermissionHistory, ConnectorStanding, EgressPolicySource, ExecutorRegistration,
    ExecutorRegistry, ProtectedSessionEgress, RelayCorrelationOpenError, RelayJournalCorrelation, ScopedEgressPolicy,
    SessionEgressContextSource,
};
use crate::broker::custody_admission::{
    CommittedCustodyAdmission, CustodyCredentialHistory, CustodyExecutorAuthority, CustodyExecutorQuery,
    DurableExecutor, ScopedCustodyCredentialHistory,
};
use crate::broker::executor_authority::ExecutorRegistrationAuthority;
use crate::broker::executor_authority::jetstream::{
    ExecutorRegistrationStoreError, JetStreamExecutorRegistrationOwner,
};
use crate::broker::ports::{BrokerAdmission, CustodyAdmission, CustodyMaterialRequest};
use crate::broker::store::{AcquisitionStore, RestoreFence};
use crate::broker_credential_history::{
    CREDENTIAL_HISTORY_SUBJECT_PREFIX, CredentialHistoryStore, CredentialHistorySubjects,
};
use crate::broker_material::{
    AuthoritativeOAuthBindings, BindingError, CredentialBindingSource, KvLiveTokenSetOwnerStore,
    LiveTokenSetOwnerError, LiveTokenSetOwnerRegistry, LiveTokenSetOwnerResolver, RecipientError, RecipientKeySource,
    RegisteredRecipient, SelectedCredential,
};
use crate::capsule::{CapsuleServiceRegistry, StaticCapsuleRegistry};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::stage_custody::StageStore;
use crate::stage_custody::history_authority::{ConnectorStageAuthority, ConnectorStageHistory};
use crate::{ReleaseCaller, StaticTenantOwners, TenantAccount};
use ConnectorAuthoritiesError::{MissingAccountIdentityAuthority, MissingStageAuthorities};

mod callbacks;
mod identity_keys;
mod oauth_keys;
mod oauth_recovery;
mod oauth_runtime;
mod projects;
mod sessions;
mod stage;
mod standing;
use callbacks::CallbackConfigWire;
pub use callbacks::{NativeCallbackCapsules, NativeConnectorCallbacks};
use identity_keys::{IdentityKeyRingFiles, IdentityKeyRingWire};
pub use oauth_recovery::{
    NativeOAuthRecovery, NativeOAuthRecoveryDeliveryError, NativeOAuthRecoveryError, NativeOAuthRecoveryProgress,
    NativeOAuthRecoveryWorker,
};
pub use oauth_runtime::{NativeStoredOAuthInputs, NativeStoredOAuthStartupInputs};
use projects::NativeProjectStanding;
pub(super) use sessions::ReadySessionHistory;
use sessions::ReadySessionHistoryWire;
use stage::{StagedOwnerAssignments, StagedOwnerWire};
use standing::{ConnectorHistoryLocation, NativeAccountClaims, NativeConnectorHistory};

type InvocationEvidence = ConnectionAuditEvidence<
    ConnectionAuditHistory<
        ConnectionAuditReader,
        ConnectionGrantReader,
        RelayJournalCorrelation<JetStreamRelayJournal>,
    >,
>;

/// Protected Connector readers opened from the native Broker configuration.
pub struct ConnectorAuthorities {
    invocations: InvocationEvidence,
    grants: ConnectionGrantHistory<ConnectionGrantReader>,
    permits: ConnectionPermissionHistory<ConnectionPermissionReader>,
    executors: NativeExecutorRegistry,
    credentials: NativeCredentialHistory,
    live_token_set_owners: Option<Box<LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>>>,
    session_egress: Option<Box<JetStreamEgressPermissions>>,
    connections: NativeConnectorHistory,
    account_claims: NativeAccountClaims,
    projects: NativeProjectStanding,
    tenants: StaticTenantOwners,
}

/// Read-only inputs used by native credential material selection and delivery.
#[derive(Clone)]
pub struct ConnectorCustodyReaders {
    connections: NativeConnectorHistory,
    credentials: NativeCredentialHistory,
    owners: LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>,
    recipients: NativeExecutorRegistry,
}

type ScopedCredentialHistory = ScopedCustodyCredentialHistory<JetStreamStore<CredentialHistorySubjects>>;
type ConnectorOAuthBindings = AuthoritativeOAuthBindings<
    NativeConnectorHistory,
    ScopedCredentialHistory,
    LiveTokenSetOwnerResolver<KvLiveTokenSetOwnerStore, ScopedCredentialHistory>,
>;

impl CredentialBindingSource for ConnectorCustodyReaders {
    async fn select(&self, request: &CustodyMaterialRequest) -> Result<SelectedCredential, BindingError> {
        self.oauth_bindings()?.select(request).await
    }
}

impl RecipientKeySource for ConnectorCustodyReaders {
    async fn resolve_recipient(
        &self,
        acquisition: &AcquisitionRef,
        recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        self.recipients.resolve_recipient(acquisition, recipient).await
    }
}

impl ConnectorCustodyReaders {
    fn oauth_bindings(&self) -> Result<ConnectorOAuthBindings, BindingError> {
        let credentials = self.credentials.0.as_ref().ok_or(BindingError::Unavailable)?;
        Ok(AuthoritativeOAuthBindings::new(
            self.connections.clone(),
            credentials.as_ref().clone(),
            LiveTokenSetOwnerResolver::new(self.owners.clone(), credentials.as_ref().clone()),
        ))
    }

    pub fn credential_history(
        &self,
        parent: CredentialResourceParent,
    ) -> Result<CredentialHistoryStore<JetStreamStore<CredentialHistorySubjects>>, AdmissionError> {
        Ok(self
            .credentials
            .0
            .as_ref()
            .ok_or(AdmissionError::Unavailable)?
            .for_parent(parent))
    }
}

impl ConnectorAuthorities {
    /// Shares the protected release and ProviderApp reader with code-exchange profile resolution.
    pub fn exchange_profile_history(
        &self,
    ) -> Result<crate::broker::admission::ConnectorRuntimeHistory, ConnectorAuthoritiesError> {
        self.connections
            .history()
            .cloned()
            .map_err(|_| ConnectorAuthoritiesError::MissingExchangeProfileHistory)
    }

    pub fn custody_readers(&self) -> Result<ConnectorCustodyReaders, ConnectorAuthoritiesError> {
        let owners = self
            .live_token_set_owners
            .as_deref()
            .ok_or(ConnectorAuthoritiesError::MissingLiveTokenSetOwners)?;
        Ok(ConnectorCustodyReaders {
            connections: self.connections.clone(),
            credentials: self.credentials.clone(),
            owners: owners.clone(),
            recipients: self.executors.clone(),
        })
    }

    /// Composes Broker admission and committed custody from the same live policy histories.
    pub fn into_configured_native_ports<S, M, K>(
        mut self,
        acquisitions: AcquisitionStore,
        sessions: S,
        material: M,
        key_policy: K,
    ) -> Result<
        NativeBrokerPorts<impl BrokerAdmission<Lease = AdmissionLeaseState>, impl CustodyAdmission, M, K>,
        ConnectorAuthoritiesError,
    >
    where
        S: SessionEgressContextSource,
    {
        let permissions = self
            .session_egress
            .take()
            .ok_or(ConnectorAuthoritiesError::MissingSessionEgress)?;
        Ok(self.into_native_ports(
            acquisitions,
            ScopedEgressPolicy::new(ProtectedSessionEgress::new(sessions, permissions)),
            material,
            key_policy,
        ))
    }

    pub(super) fn into_native_ports<E, M, K>(
        self,
        acquisitions: AcquisitionStore,
        egress: E,
        material: M,
        key_policy: K,
    ) -> NativeBrokerPorts<impl BrokerAdmission<Lease = AdmissionLeaseState>, impl CustodyAdmission, M, K>
    where
        E: EgressPolicySource,
    {
        let recipients = self.executors.clone();
        let owners = AccountBoundStanding::new(self.projects, self.account_claims);
        let standing = ConnectorStanding::new(self.connections, owners);
        CommittedCustodyAdmission::new(
            acquisitions,
            self.invocations,
            self.executors,
            self.grants,
            self.permits,
            egress,
            standing,
            recipients,
            self.credentials,
            self.tenants,
        )
        .into_native_ports(material, key_policy)
    }
}

#[derive(Clone)]
struct NativeExecutorRegistry(
    Option<Arc<ExecutorRegistrationAuthority<JetStreamExecutorRegistrationOwner, StaticTenantOwners>>>,
);

impl ExecutorRegistry for NativeExecutorRegistry {
    async fn registration(&self, caller: &ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        let authority = self.0.as_ref().ok_or(AdmissionError::Unavailable)?;
        authority.registration(caller).await
    }
}

impl CustodyExecutorAuthority for NativeExecutorRegistry {
    async fn resolve(&self, query: CustodyExecutorQuery) -> Result<DurableExecutor, AdmissionError> {
        let authority = self.0.as_ref().ok_or(AdmissionError::Unavailable)?;
        authority.resolve(query).await
    }
}

impl RecipientKeySource for NativeExecutorRegistry {
    async fn resolve_recipient(
        &self,
        acquisition: &AcquisitionRef,
        recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        let authority = self.0.as_ref().ok_or(RecipientError::Unavailable)?;
        authority.resolve_recipient(acquisition, recipient).await
    }
}

#[derive(Clone)]
struct NativeCredentialHistory(Option<Arc<ScopedCustodyCredentialHistory<JetStreamStore<CredentialHistorySubjects>>>>);

impl CustodyCredentialHistory for NativeCredentialHistory {
    type Error = AdmissionError;

    async fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> Result<Option<Credential>, Self::Error> {
        let history = self.0.as_ref().ok_or(AdmissionError::Unavailable)?;
        history
            .load(parent, secret_ref)
            .await
            .map_err(|_| AdmissionError::Unavailable)
    }
}

#[derive(Clone)]
pub(super) struct ConnectorAuthorityConfig {
    history: NatsConfig,
    relay_restore: NatsConfig,
    key_custody: Option<NatsConfig>,
    key_custody_data_plane: Option<KeyCustodyDataPlaneConfig>,
    ready_sessions: Option<ReadySessionHistory>,
    locations: AuthorityLocations,
    personal_project_authority: Option<Arc<dyn ActionAuthority>>,
    token_set_material: Option<TokenSetMaterialScopes>,
    callbacks: Option<NativeConnectorCallbacks>,
    account_identity_keys: BTreeMap<RegistryScope, IdentityKeyRingFiles>,
}

#[derive(Clone)]
pub(super) struct TokenSetMaterialScopes {
    pub read: OpenBaoChildTokens,
    pub write: OpenBaoChildTokens,
    pub create: Option<OpenBaoChildTokens>,
    pub destroy: Option<OpenBaoChildTokens>,
    staged_owners: StagedOwnerAssignments,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenSetMaterialWire {
    read: TokenSetChildScope,
    write: TokenSetChildScope,
    create: Option<TokenSetChildScope>,
    destroy: Option<TokenSetChildScope>,
    #[serde(default)]
    staged_owners: Vec<StagedOwnerWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenSetChildScope {
    role: String,
    policy: String,
}

impl TokenSetChildScope {
    fn into_scope(self) -> Result<OpenBaoChildTokens, OpenBaoNameError> {
        Ok(OpenBaoChildTokens::new(
            OpenBaoTokenRole::new(self.role)?,
            OpenBaoPolicyName::new(self.policy)?,
        ))
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorityLocations {
    grants: HistoryLocation,
    permits: HistoryLocation,
    relay: HistoryLocation,
    audit_stream: String,
    executor_registrations: Option<ScopedHistoryLocation>,
    credential_history: Option<ScopedHistoryLocation>,
    live_token_set_owners_bucket: Option<String>,
    session_egress: Option<HistoryLocation>,
    connections: Option<ConnectorHistoryLocation>,
    authorization_attempts: Option<HistoryLocation>,
    provider_account_claims: Option<HistoryLocation>,
    projects: Option<HistoryLocation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorityWire {
    history_nats: AuthorityNats,
    relay_restore_nats: AuthorityNats,
    key_custody_nats: Option<AuthorityNats>,
    key_custody_data_plane: Option<KeyCustodyDataPlaneConfig>,
    ready_session_history: Option<ReadySessionHistoryWire>,
    locations: AuthorityLocations,
    token_set_material: Option<TokenSetMaterialWire>,
    oauth_callbacks: Option<CallbackConfigWire>,
    #[serde(default)]
    account_identity_keys: Vec<IdentityKeyRingWire>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyCustodyDataPlaneConfig {
    pub workload_jwt_file: PathBuf,
    pub timeout_ms: NonZeroU64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorityNats {
    url: String,
    creds: Option<String>,
    ca: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryLocation {
    events_stream: String,
    snapshots_bucket: String,
    subject_prefix: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedHistoryLocation {
    events_stream: String,
    snapshots_bucket: String,
}

impl ConnectorAuthorityConfig {
    /// Checks the configuration that every onboarding composition must have
    /// before it opens a protected history or starts a route.
    ///
    /// This is intentionally structural. Per-tenant files and key material
    /// are still opened by their scoped constructors, which keeps a caller
    /// from accidentally treating an unselected tenant as configured.
    pub(super) fn require_onboarding_configuration(&self) -> Result<(), ConnectorAuthoritiesError> {
        let callbacks = self.oauth_callbacks()?;
        if callbacks.probe_workers.is_empty() {
            return Err(ConnectorAuthoritiesError::InvalidIdentityProbeWorker);
        }
        if self.locations.authorization_attempts.is_none() {
            return Err(ConnectorAuthoritiesError::MissingAuthorizationAttempts);
        }
        if self.locations.connections.is_none()
            || self.locations.provider_account_claims.is_none()
            || self.locations.credential_history.is_none()
        {
            return Err(ConnectorAuthoritiesError::MissingStageAuthorities);
        }
        if self.locations.live_token_set_owners_bucket.is_none() {
            return Err(ConnectorAuthoritiesError::MissingLiveTokenSetOwners);
        }
        if self.token_set_material.is_none() {
            return Err(ConnectorAuthoritiesError::MissingStageAuthorities);
        }
        if self.key_custody.is_none() {
            return Err(ConnectorAuthoritiesError::MissingKeyCustodyNats);
        }
        if self.account_identity_keys.is_empty() {
            return Err(ConnectorAuthoritiesError::MissingAccountIdentityKeys);
        }
        Ok(())
    }

    pub(super) fn load(path: &Path, fs: &impl ReadFile, env: &impl ReadEnv) -> Result<Self, ConnectorAuthoritiesError> {
        let document = fs.read_to_string(path).map_err(ConnectorAuthoritiesError::ReadFile)?;
        let wire: AuthorityWire = toml::from_str(&document).map_err(|_| ConnectorAuthoritiesError::Parse)?;
        if wire.locations.live_token_set_owners_bucket.is_some()
            && (wire.locations.connections.is_none() || wire.locations.credential_history.is_none())
        {
            return Err(ConnectorAuthoritiesError::MissingOAuthBindingHistories);
        }
        if let (Some(connections), Some(attempts)) =
            (&wire.locations.connections, &wire.locations.authorization_attempts)
            && connections.shares_attempt_storage(attempts)
        {
            return Err(ConnectorAuthoritiesError::SharedAuthorizationAttempts);
        }
        let token_set_material = wire
            .token_set_material
            .map(|scopes| -> Result<_, ConnectorAuthoritiesError> {
                let token_scope = |scope: TokenSetChildScope| {
                    scope
                        .into_scope()
                        .map_err(ConnectorAuthoritiesError::TokenSetChildScope)
                };
                Ok(TokenSetMaterialScopes {
                    read: token_scope(scopes.read)?,
                    write: token_scope(scopes.write)?,
                    create: scopes.create.map(token_scope).transpose()?,
                    destroy: scopes.destroy.map(token_scope).transpose()?,
                    staged_owners: StagedOwnerAssignments::from_wire(scopes.staged_owners)?,
                })
            })
            .transpose()?;
        let callbacks = wire
            .oauth_callbacks
            .map(CallbackConfigWire::into_callbacks)
            .transpose()?;
        let mut account_identity_keys = BTreeMap::new();
        for key_ring in wire.account_identity_keys {
            let (scope, ring) = IdentityKeyRingFiles::from_wire(key_ring)?;
            if account_identity_keys.insert(scope, ring).is_some() {
                return Err(ConnectorAuthoritiesError::InvalidAccountIdentityKeys);
            }
        }
        Ok(Self {
            history: wire.history_nats.resolve(env)?,
            relay_restore: wire.relay_restore_nats.resolve(env)?,
            key_custody: wire.key_custody_nats.map(|nats| nats.resolve(env)).transpose()?,
            key_custody_data_plane: wire.key_custody_data_plane,
            ready_sessions: wire
                .ready_session_history
                .map(|session| session.resolve(env))
                .transpose()?,
            locations: wire.locations,
            personal_project_authority: None,
            token_set_material,
            callbacks,
            account_identity_keys,
        })
    }

    pub(super) fn oauth_callbacks(&self) -> Result<NativeConnectorCallbacks, ConnectorAuthoritiesError> {
        self.callbacks
            .clone()
            .ok_or(ConnectorAuthoritiesError::MissingOAuthCallbacks)
    }

    pub(super) async fn open_account_identity_keys(
        &self,
        scope: RegistryScope,
        fence: RestoreFence,
        fs: &(dyn ReadFile + Sync),
    ) -> Result<impl AccountIdentityKeys + use<>, ConnectorAuthoritiesError> {
        let keys = self
            .account_identity_keys
            .get(&scope)
            .ok_or(ConnectorAuthoritiesError::MissingAccountIdentityKeys)?;
        keys.open(scope, fence, fs).await
    }

    pub(super) fn token_set_material(&self) -> Option<&TokenSetMaterialScopes> {
        self.token_set_material.as_ref()
    }

    pub(super) fn key_custody_data_plane(&self) -> Option<&KeyCustodyDataPlaneConfig> {
        self.key_custody_data_plane.as_ref()
    }

    pub(super) fn ready_session_history(&self) -> Result<&ReadySessionHistory, ConnectorAuthoritiesError> {
        self.ready_sessions
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingReadySessionHistory)
    }

    pub(super) async fn staged_assignment(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        owners: &StaticTenantOwners,
    ) -> Result<
        (
            crate::stage_custody::StageCallerIdentity,
            impl crate::stage_custody::StagedStoreAssignmentSource + use<>,
        ),
        ConnectorAuthoritiesError,
    > {
        let assignments = &self
            .token_set_material()
            .ok_or(ConnectorAuthoritiesError::MissingStageStoreOwner)?
            .staged_owners;
        let callers = self.oauth_callbacks()?.services;
        let assignment = assignments.for_project(tenant, parent, owners, &callers).await?;
        Ok((assignment.caller.clone(), assignment))
    }

    pub(super) async fn open_key_custody(&self) -> Result<KeyCustodyRead, ConnectorAuthoritiesError> {
        let nats = self
            .key_custody
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingKeyCustodyNats)?;
        let js = trogon_nats::connect(nats, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::KeyCustodyConnect)?;
        let reader = KeyCustodyRead::open(js, KeyCustodyStoreConfig::default());
        let reader = Box::pin(reader);
        Ok(reader.await?)
    }

    pub(super) async fn open_authorization_attempts(
        &self,
        parent: &ProjectResourceParent,
    ) -> Result<AuthorizationAttemptStore, ConnectorAuthoritiesError> {
        let history = self.connect_history().await?;
        self.authorization_attempts_in(&history, parent).await
    }

    pub(super) async fn open_exchange_histories(
        &self,
        parent: &ProjectResourceParent,
    ) -> Result<
        (
            crate::broker::admission::ConnectorRuntimeHistory,
            AuthorizationAttemptStore,
        ),
        ConnectorAuthoritiesError,
    > {
        let location = self
            .locations
            .connections
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingExchangeProfileHistory)?;
        let history = self.connect_history().await?;
        let attempts = self.authorization_attempts_in(&history, parent).await?;
        let runtime = location.open_runtime(&history).await?;
        Ok((
            crate::broker::admission::ConnectorRuntimeHistory::new(runtime),
            attempts,
        ))
    }

    pub(super) async fn open_stage_authority(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
    ) -> Result<ConnectorStageAuthority<ConnectorStageHistory, StaticCapsuleRegistry>, ConnectorAuthoritiesError> {
        let callers = self.oauth_callbacks()?.services;
        callers
            .connections_service(&tenant)
            .await
            .map_err(|_| MissingStageAuthorities)?;
        let connections = self.locations.connections.as_ref().ok_or(MissingStageAuthorities)?;
        let claims = self
            .locations
            .provider_account_claims
            .clone()
            .ok_or(MissingStageAuthorities)?;
        let history = self.connect_history().await?;
        let attempts = self.authorization_attempts_in(&history, &parent).await?;
        let connections = connections.open_runtime(&history).await?;
        let claims = NativeAccountClaims::open(&history, claims)
            .await?
            .for_project(&parent)
            .map_err(|_| MissingStageAuthorities)?;
        Ok(ConnectorStageAuthority::new(
            attempts,
            connections,
            claims,
            tenant,
            parent,
            callers,
        ))
    }

    pub(crate) async fn open_promotion_owners(
        &self,
        js: &Context,
    ) -> Result<LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>, ConnectorAuthoritiesError> {
        open_live_token_set_owners(js, self.locations.live_token_set_owners_bucket.as_deref())
            .await?
            .map(|owners| *owners)
            .ok_or(ConnectorAuthoritiesError::MissingLiveTokenSetOwners)
    }

    pub(super) async fn open_custody_stage_store(
        &self,
        js: &Context,
        parent: CredentialResourceParent,
    ) -> Result<StageStore<JetStreamStore<CredentialHistorySubjects>>, ConnectorAuthoritiesError> {
        let history = self
            .locations
            .credential_history
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingStageAuthorities)?
            .open_credentials(js)
            .await?;
        Ok(StageStore::new(history.for_parent(parent)))
    }

    pub(super) async fn open_account_identity_authority<S>(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        stage: StageStore<S>,
    ) -> Result<impl AccountIdentityAuthority + use<S>, ConnectorAuthoritiesError>
    where
        S: StreamRead<str> + StreamAppend<str> + 'static,
    {
        if !matches!(stage.resource_parent().scope.as_ref(), Some(Scope::Project(project)) if **project == parent) {
            return Err(MissingAccountIdentityAuthority);
        }
        let callbacks = self.oauth_callbacks()?;
        callbacks
            .probe_workers
            .probe_worker(&tenant)
            .await
            .map_err(|_| MissingAccountIdentityAuthority)?;
        let location = self
            .locations
            .connections
            .as_ref()
            .ok_or(MissingAccountIdentityAuthority)?;
        let history = self.connect_history().await?;
        let attempts = self.authorization_attempts_in(&history, &parent);
        let attempts = Box::pin(attempts);
        let attempts = attempts.await?;
        let connections = location.open_runtime(&history);
        let connections = Box::pin(connections);
        let connections = connections.await?;
        let history = ConnectorAccountIdentityHistory::new(
            attempts,
            RuntimeIdentityConnections(connections.clone()),
            connections,
            stage,
        );
        Ok(ConnectorAccountIdentityAuthority::from_history(
            tenant,
            parent,
            callbacks.services,
            callbacks.probe_workers,
            history,
        ))
    }

    async fn connect_history(&self) -> Result<jetstream::Context, ConnectorAuthoritiesError> {
        Box::pin(trogon_nats::connect(&self.history, NATS_CONNECT_TIMEOUT))
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::HistoryConnect)
    }

    async fn authorization_attempts_in(
        &self,
        history: &jetstream::Context,
        parent: &ProjectResourceParent,
    ) -> Result<AuthorizationAttemptStore, ConnectorAuthoritiesError> {
        let location = self
            .locations
            .authorization_attempts
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingAuthorizationAttempts)?;
        let (events, snapshots) = location.open(history).await?;
        standing::require_local_history(&events)?;
        Ok(AuthorizationAttemptStore::new(
            history.clone(),
            events,
            snapshots,
            &location.subject_prefix,
            parent,
        )?)
    }

    pub(super) fn open(
        self,
        broker_restore: RestoreFence,
        tenants: StaticTenantOwners,
    ) -> impl Future<Output = Result<ConnectorAuthorities, ConnectorAuthoritiesError>> + Send {
        Box::pin(self.open_histories(broker_restore, tenants))
    }

    async fn open_histories(
        self,
        broker_restore: RestoreFence,
        tenants: StaticTenantOwners,
    ) -> Result<ConnectorAuthorities, ConnectorAuthoritiesError> {
        let history = self.connect_history().await?;
        let restore = trogon_nats::connect(&self.relay_restore, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::RestoreConnect)?;
        let locations = self.locations;
        let (invocations, grants, permits) = Box::pin(open_admission_histories(&history, &restore, &locations)).await?;
        let executors = Box::pin(open_executor_registry(
            &history,
            locations.executor_registrations.as_ref(),
            broker_restore,
            &tenants,
        ))
        .await?;
        let credentials = match locations.credential_history {
            Some(credentials) => Some(Arc::new(Box::pin(credentials.open_credentials(&history)).await?)),
            None => None,
        };
        let live_token_set_owners = Box::pin(open_live_token_set_owners(
            &history,
            locations.live_token_set_owners_bucket.as_deref(),
        ))
        .await?;
        let session_egress = Box::pin(open_session_egress(&history, locations.session_egress.as_ref())).await?;
        let connections = match locations.connections {
            Some(location) => Box::pin(NativeConnectorHistory::open(&history, location)).await?,
            None => NativeConnectorHistory::default(),
        };
        let account_claims = match locations.provider_account_claims {
            Some(location) => Box::pin(NativeAccountClaims::open(&history, location)).await?,
            None => NativeAccountClaims::default(),
        };
        let projects = match locations.projects {
            Some(location) => {
                Box::pin(NativeProjectStanding::open(
                    &history,
                    location,
                    self.personal_project_authority,
                ))
                .await?
            }
            None => NativeProjectStanding::default(),
        };
        Ok(ConnectorAuthorities {
            invocations,
            grants,
            permits,
            executors,
            credentials: NativeCredentialHistory(credentials),
            live_token_set_owners,
            session_egress,
            connections,
            account_claims,
            projects,
            tenants,
        })
    }
}

async fn open_admission_histories(
    history: &Context,
    restore: &Context,
    locations: &AuthorityLocations,
) -> Result<
    (
        InvocationEvidence,
        ConnectionGrantHistory<ConnectionGrantReader>,
        ConnectionPermissionHistory<ConnectionPermissionReader>,
    ),
    ConnectorAuthoritiesError,
> {
    let (stream, snapshots) = locations.grants.open(history).await?;
    let grants = ConnectionGrantReader::new(history.clone(), stream, snapshots, &locations.grants.subject_prefix)?;
    let (stream, snapshots) = locations.permits.open(history).await?;
    let permits =
        ConnectionPermissionReader::new(history.clone(), stream, snapshots, &locations.permits.subject_prefix)?;
    let audit = ConnectionAuditReader::open(history, &locations.audit_stream)
        .await
        .map_err(ConnectorAuthoritiesError::Audit)?;
    let correlation = RelayJournalCorrelation::open(
        history,
        &locations.relay.events_stream,
        &locations.relay.snapshots_bucket,
        &locations.relay.subject_prefix,
        restore,
    )
    .await
    .map_err(ConnectorAuthoritiesError::Correlation)?;
    Ok((
        ConnectionAuditEvidence::new(ConnectionAuditHistory::with_correlation_proof(
            audit,
            grants.clone(),
            correlation,
        )),
        ConnectionGrantHistory::new(grants),
        ConnectionPermissionHistory::new(permits),
    ))
}

async fn open_executor_registry(
    history: &Context,
    location: Option<&ScopedHistoryLocation>,
    restore_fence: RestoreFence,
    tenants: &StaticTenantOwners,
) -> Result<NativeExecutorRegistry, ConnectorAuthoritiesError> {
    let Some(location) = location else {
        return Ok(NativeExecutorRegistry(None));
    };
    let owner = JetStreamExecutorRegistrationOwner::open(
        history,
        &location.events_stream,
        &location.snapshots_bucket,
        restore_fence,
    )
    .await
    .map_err(ConnectorAuthoritiesError::Executor)?;
    Ok(NativeExecutorRegistry(Some(Arc::new(
        ExecutorRegistrationAuthority::new(owner, tenants.clone()),
    ))))
}

async fn open_live_token_set_owners(
    history: &Context,
    bucket: Option<&str>,
) -> Result<Option<Box<LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>>>, ConnectorAuthoritiesError> {
    let Some(bucket) = bucket else {
        return Ok(None);
    };
    LiveTokenSetOwnerRegistry::open(history, bucket)
        .await
        .map(Box::new)
        .map(Some)
        .map_err(ConnectorAuthoritiesError::LiveTokenSetOwners)
}

async fn open_session_egress(
    history: &Context,
    location: Option<&HistoryLocation>,
) -> Result<Option<Box<JetStreamEgressPermissions>>, ConnectorAuthoritiesError> {
    let Some(location) = location else {
        return Ok(None);
    };
    let (events, snapshots) = location.open(history).await?;
    JetStreamEgressPermissions::new(history.clone(), events, snapshots, &location.subject_prefix)
        .map(Box::new)
        .map(Some)
        .map_err(ConnectorAuthoritiesError::SessionEgress)
}

impl ScopedHistoryLocation {
    async fn open_credentials(
        &self,
        history: &Context,
    ) -> Result<ScopedCustodyCredentialHistory<JetStreamStore<CredentialHistorySubjects>>, ConnectorAuthoritiesError>
    {
        let (events, snapshots) = open_history(history, &self.events_stream, &self.snapshots_bucket).await?;
        let config = &events.cached_info().config;
        require_protected_history(config).map_err(ConnectorAuthoritiesError::CredentialHistory)?;
        if config.subjects != [format!("{CREDENTIAL_HISTORY_SUBJECT_PREFIX}.>")]
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
        {
            return Err(ConnectorAuthoritiesError::CredentialHistoryScope);
        }
        let subjects = CredentialHistorySubjects::new().map_err(ConnectorAuthoritiesError::CredentialSubject)?;
        let store = JetStreamStore::builder(history.clone(), events, snapshots).with_subject_resolver(subjects);
        Ok(ScopedCustodyCredentialHistory::new(store))
    }
}

impl AuthorityNats {
    fn resolve(self, env: &impl ReadEnv) -> Result<NatsConfig, ConnectorAuthoritiesError> {
        if self.url.split(',').any(|server| server.trim().is_empty()) {
            return Err(ConnectorAuthoritiesError::MissingNatsServer);
        }
        let credentials_configured = self.creds.is_some();
        let config = NatsSettings {
            url: Some(self.url),
            creds: self.creds,
            ca: self.ca,
            ..Default::default()
        }
        .resolve(env);
        if credentials_configured && !matches!(config.auth, NatsAuth::Credentials(_)) {
            return Err(ConnectorAuthoritiesError::InvalidCredentialsReference);
        }
        Ok(config)
    }
}

impl HistoryLocation {
    async fn open(&self, js: &Context) -> Result<(stream::Stream, kv::Store), ConnectorAuthoritiesError> {
        open_history(js, &self.events_stream, &self.snapshots_bucket).await
    }
}

async fn open_history(
    js: &Context,
    events_stream: &str,
    snapshots_bucket: &str,
) -> Result<(stream::Stream, kv::Store), ConnectorAuthoritiesError> {
    let stream = js
        .get_stream(events_stream)
        .await
        .map_err(ConnectorAuthoritiesError::Events)?;
    let snapshots = js
        .get_key_value(snapshots_bucket)
        .await
        .map_err(ConnectorAuthoritiesError::Snapshots)?;
    Ok((stream, snapshots))
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectorAuthoritiesError {
    #[error("the stored OAuth key policy cannot be composed from the configured authorities")]
    StoredOAuthPolicy(#[from] crate::broker_material::KeyPolicyError),
    #[error("the Connector authority configuration file could not be read")]
    ReadFile(#[source] std::io::Error),
    #[error("the Connector authority configuration is invalid")]
    Parse,
    #[error("the Connector authority NATS configuration must specify a server")]
    MissingNatsServer,
    #[error("the Connector authority credentials must name a credentials file")]
    InvalidCredentialsReference,
    #[error("could not connect to the protected Connector history NATS")]
    HistoryConnect(#[source] ConnectError),
    #[error("the native Broker requires a configured Key Custody NATS reader")]
    MissingKeyCustodyNats,
    #[error("could not connect to the Key Custody NATS reader")]
    KeyCustodyConnect(#[source] ConnectError),
    #[error("could not open the pre-provisioned Key Custody stores")]
    KeyCustodyStores(#[from] KeyCustodyStoreError),
    #[error("could not connect to the independently governed relay restore NATS")]
    RestoreConnect(#[source] ConnectError),
    #[error("could not open the Connector event history")]
    Events(#[source] jetstream::context::GetStreamError),
    #[error("could not open the Connector snapshot bucket")]
    Snapshots(#[source] jetstream::context::KeyValueError),
    #[error("native Connector code exchange requires a configured authorization-attempt history")]
    MissingAuthorizationAttempts,
    #[error("native stage custody requires a registered tenant and configured Connector and account-claim histories")]
    MissingStageAuthorities,
    #[error("native account identity requires the project's custody history and a registered probe worker")]
    MissingAccountIdentityAuthority,
    #[error("a native account-identity probe-worker registration is invalid or duplicated")]
    InvalidIdentityProbeWorker,
    #[error("the account-identity scope has no configured lookup key ring")]
    MissingAccountIdentityKeys,
    #[error("the account-identity lookup key configuration or material is invalid")]
    InvalidAccountIdentityKeys,
    #[error("could not read the account-identity lookup key file")]
    ReadAccountIdentityKey(#[source] std::io::Error),
    #[error("could not read the independent account-identity restore fence")]
    AccountIdentityRestoreFence(#[source] crate::broker::store::RestoreFenceError),
    #[error("the account-identity lookup key ring does not match the current independent restore fence")]
    StaleAccountIdentityKeys,
    #[error("a staged token-set owner assignment is invalid or duplicated")]
    InvalidStageStoreOwner,
    #[error("no staged token-set owner assigned to this tenant and project is held by the tenant")]
    MissingStageStoreOwner,
    #[error("native Connector code exchange requires configured OAuth callbacks and service registrations")]
    MissingOAuthCallbacks,
    #[error("native stored OAuth requires configured protected Ready Session history")]
    MissingReadySessionHistory,
    #[error("the Ready Session reader, tenant, namespace or storage configuration is invalid")]
    InvalidReadySessionHistory,
    #[error("could not connect to the protected Session reader NATS")]
    ReadySessionConnect(#[source] ConnectError),
    #[error("the existing Session storage does not match the configured protected profile")]
    ReadySessionStorage(#[from] trogon_session_store::SessionNativeError),
    #[error("the Session owners must use the configured namespace")]
    ReadySessionOwners(#[from] trogon_session_plan::PlanOwnerConfigError),
    #[error("the Ready Session runtime requires configured protected Agent configuration artifacts")]
    MissingAgentConfigurationArtifacts,
    #[error("could not connect to the protected Agent configuration reader NATS")]
    AgentConfigurationArtifactsConnect(#[source] ConnectError),
    #[error("could not attach to the protected Agent configuration artifacts")]
    AgentConfigurationArtifacts(#[from] trogon_session_plan::AgentConfigurationArtifactStoreError),
    #[error("the Ready Session runtime requires a configured protected Agent revision history")]
    MissingAgentRevisionHistory,
    #[error("could not connect to the protected Agent revision reader NATS")]
    AgentRevisionConnect(#[source] ConnectError),
    #[error("the protected Agent revision history profile is invalid")]
    AgentRevisionHistory(#[from] trogon_session_plan::AgentRevisionHistoryError),
    #[error("could not attach to the protected Agent revision history")]
    AgentRevisionReader(#[from] trogon_session_plan::AgentRevisionReadError),
    #[error("the native Connector OAuth callback or service registration configuration is invalid")]
    InvalidOAuthCallbacks,
    #[error("the tenant has no configured OAuth callback recipient key")]
    MissingCallbackKeys,
    #[error("could not read the OAuth callback recipient key")]
    ReadCallbackRecipientKey(#[source] std::io::Error),
    #[error("could not read the OAuth callback service key")]
    ReadCallbackServiceKey(#[source] crate::ReleaseSourcesError),
    #[error("OAuth callback keys must match the registered Broker and service identities")]
    InvalidCallbackKeys,
    #[error("no OAuth state key ring is configured for the tenant and app callback")]
    MissingOAuthStateRing,
    #[error("could not read a configured OAuth state signing key file")]
    ReadOAuthStateKey(#[source] std::io::Error),
    #[error("a configured OAuth state signing key is invalid")]
    InvalidOAuthStateKey,
    #[error("the configured OAuth state signing ring is invalid")]
    OAuthStateRing(#[from] crate::oauth_state::OAuthStateError),
    #[error("authorization-attempt history must use storage separate from the Connection history")]
    SharedAuthorizationAttempts,
    #[error("could not open the protected authorization-attempt history")]
    AuthorizationAttempts(#[from] AuthorizationAttemptStoreError),
    #[error("native Connector code exchange requires the protected release and ProviderApp history")]
    MissingExchangeProfileHistory,
    #[error("the protected ConnectionGrant reader could not be assembled")]
    Grant(#[from] ConnectionGrantReadError),
    #[error("the protected ConnectionPermission reader could not be assembled")]
    Permit(#[from] ConnectionPermissionReadError),
    #[error("the protected ConnectionAudit reader could not be assembled")]
    Audit(#[source] AuditReadError),
    #[error("the protected relay correlation reader could not be assembled")]
    Correlation(#[source] RelayCorrelationOpenError),
    #[error("the protected executor registration history could not be assembled")]
    Executor(#[source] ExecutorRegistrationStoreError),
    #[error("credential history does not preserve its events")]
    CredentialHistory(#[source] ProtectedHistoryError),
    #[error("credential history has an unexpected subject scope or source")]
    CredentialHistoryScope,
    #[error("the credential history subject is invalid")]
    CredentialSubject(#[source] SubjectScopeError),
    #[error("live token-set owner lookup requires the protected Connection and credential histories")]
    MissingOAuthBindingHistories,
    #[error("the protected live token-set owner registry could not be opened")]
    LiveTokenSetOwners(#[source] LiveTokenSetOwnerError),
    #[error("the configured material runtime requires the protected live token-set owner registry")]
    MissingLiveTokenSetOwners,
    #[error("the configured Broker runtime requires the protected Session egress history")]
    MissingSessionEgress,
    #[error("the protected Session egress history could not be opened")]
    SessionEgress(#[source] EgressPermissionHistoryError),
    #[error("the OpenBao token-set child role or policy name is invalid")]
    TokenSetChildScope(#[source] OpenBaoNameError),
    #[error("the Connector projection bucket could not be opened")]
    Projections(#[source] jetstream::context::KeyValueError),
    #[error("the protected Connector history could not be assembled")]
    ConnectorHistory(#[from] trogon_connector_control::runtime::RuntimeError),
    #[error("the protected Connector history has a mirror, source, or republish rule")]
    ConnectorHistorySources,
    #[error("the account claim history does not preserve its events")]
    AccountClaimHistory(#[source] ProtectedHistoryError),
    #[error("the account claim history subject scope is invalid")]
    AccountClaimScope(#[source] SubjectScopeError),
    #[error("the account claim stream does not cover its configured subject scope")]
    AccountClaimSubjects,
    #[error("personal connection authority requires protected project history")]
    MissingPersonalProjectHistory,
    #[error("the project history does not preserve its events")]
    ProjectHistory(#[source] ProtectedHistoryError),
    #[error("the project history subject scope is invalid")]
    ProjectScope(#[source] SubjectScopeError),
    #[error("the project history has an unexpected subject scope or source")]
    ProjectSubjects,
}

#[cfg(test)]
mod tests;
