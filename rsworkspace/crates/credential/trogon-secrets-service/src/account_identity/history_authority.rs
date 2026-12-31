//! Contract-backed [`AccountIdentityAuthority`] for native Connector OAuth.
//!
//! The adapter first resolves the caller from its registered service or
//! probe-worker class. Only then does it read the protected authorization
//! attempt, staged credential, ConnectorRelease, ProviderApp and Connection.
//! Every value that reaches [`AuthorizedAttempt`] is either checked against
//! those authoritative reads or derived from them. The public request selects
//! an attempt and stage; it never supplies tenant, owner, issuer, app,
//! resource, digest, probe shape or worker key material.
//!
//! Probe-worker admission uses a separate registry for the worker service id
//! and its registered xkey.

#![cfg(feature = "connector-authority")]

use std::collections::BTreeSet;
use std::error::Error;
use std::future::Future;
use std::time::SystemTime;

use buffa::{Enumeration as _, Message as _};
use sha2::{Digest as _, Sha256};
use trogon_connector_control::ConsentRuntime;
use trogon_connector_control::authorization_attempts::{AttemptStore, ConsentConnection, post_exchange_correlation};
use trogon_connector_control::consent_redirect::ConsentRedirectAuthority;
use trogon_connector_control::runtime::ConnectorRuntime;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectorReleaseRef, CredentialResourceParent,
    ProjectResourceParent, ProviderAppRef, ProviderSubjectKind, credential_resource_parent,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{
    AuthorizationAttemptPhase, AuthorizationRequest, AuthorizationTarget,
};
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, ProviderAccountAttribute,
};
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1::{ConnectionLifecycle, authentication};
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1::{ProviderAppLifecycle, ProviderAppOrigin, provider_app_kind};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_exchange_proto::v1alpha1::AttemptRef;

use super::authority::{
    AccountIdentityAuthority, AccountIdentityAuthorityOwner, AccountIdentityCaller, AuthorityError, AuthorizedAttempt,
    AuthorizedProbeWorker,
};
use super::framing::{AuthorizedBoundary, FingerprintBoundary, IdentityComponentRequirements};
use crate::capsule::{CapsuleRegistryError, CapsuleServiceRegistry, RegisteredCapsuleService};
use crate::stage_custody::{StageStore, StagedLifecycle, staged_secret_ref_for_attempt};
use crate::{RequesterXkey, TenantAccount};

/// The non-secret staged facts the identity boundary needs.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountIdentityStage {
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub connection_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionId,
    pub resource_parent: CredentialResourceParent,
    pub written_at: SystemTime,
    pub lifecycle: StagedLifecycle,
    pub protected: bool,
}

/// One coherent set of live facts read after caller admission.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountIdentityHistorySnapshot {
    pub attempt: AuthorizationAttempt,
    pub connection: Connection,
    pub stage: AccountIdentityStage,
    pub release: ConnectorRelease,
    pub provider_app: ProviderApp,
}

/// The authoritative source for the attempt, stage, release, app and
/// connection facts. Implementations must scope every read to the supplied
/// project and return `Ok(None)` when any required fact is absent.
pub trait AccountIdentityHistory: Send + Sync {
    fn load(
        &self,
        parent: &ProjectResourceParent,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
    ) -> impl Future<Output = Result<Option<AccountIdentityHistorySnapshot>, AccountIdentityHistoryError>> + Send;
}

#[derive(Debug, thiserror::Error)]
pub enum AccountIdentityHistoryError {
    #[error("authorization attempt history is unavailable")]
    Attempt(#[source] Box<dyn Error + Send + Sync>),
    #[error("connection history is unavailable")]
    Connection(#[source] Box<dyn Error + Send + Sync>),
    #[error("staged credential history is unavailable")]
    Stage(#[source] Box<dyn Error + Send + Sync>),
    #[error("connector release history is unavailable")]
    Release(#[source] Box<dyn Error + Send + Sync>),
    #[error("provider app history is unavailable")]
    ProviderApp(#[source] Box<dyn Error + Send + Sync>),
    #[error("staged credential history has no authoritative write timestamp")]
    StageTimestampMissing,
    #[error("account identity authority is unavailable: {0:?}")]
    Unavailable(AccountIdentityAuthorityOwner),
}

impl AccountIdentityHistoryError {
    pub const fn owner(&self) -> AccountIdentityAuthorityOwner {
        match self {
            Self::Attempt(_) | Self::Connection(_) | Self::Stage(_) | Self::StageTimestampMissing => {
                AccountIdentityAuthorityOwner::AuthorizationAttemptSource
            }
            Self::Release(_) | Self::ProviderApp(_) => AccountIdentityAuthorityOwner::ProviderAppAndReleaseSource,
            Self::Unavailable(owner) => *owner,
        }
    }
}

/// Production history adapter over the protected Connector readers and the
/// custody stage reader.
#[derive(Clone)]
pub struct ConnectorAccountIdentityHistory<A, C, R, S> {
    attempts: A,
    connections: C,
    catalog: R,
    stage: StageStore<S>,
}

impl<A, C, R, S> ConnectorAccountIdentityHistory<A, C, R, S> {
    pub fn new(attempts: A, connections: C, catalog: R, stage: StageStore<S>) -> Self {
        Self {
            attempts,
            connections,
            catalog,
            stage,
        }
    }
}

impl<S> ConnectorAccountIdentityHistory<ConsentRuntime, ConsentRuntime, ConnectorRuntime, S> {
    pub fn from_consent_runtime(runtime: &ConsentRuntime, stage: StageStore<S>) -> Self {
        Self::new(runtime.clone(), runtime.clone(), runtime.connections().clone(), stage)
    }
}

pub trait AccountIdentityConnectionReader: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn load_identity_connection(
        &self,
        parent: &ProjectResourceParent,
        connection_id: &str,
    ) -> impl Future<Output = Result<Option<Connection>, Self::Error>> + Send;
}

impl<T: ConsentConnection + Send + Sync> AccountIdentityConnectionReader for T {
    type Error = T::Error;

    async fn load_identity_connection(
        &self,
        parent: &ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<Connection>, Self::Error> {
        self.load_connection(parent, connection_id)
            .await
            .map(|entry| entry.map(|(connection, _revision)| connection))
    }
}

pub(crate) struct RuntimeIdentityConnections(pub ConnectorRuntime);

impl AccountIdentityConnectionReader for RuntimeIdentityConnections {
    type Error = trogon_connector_control::runtime::RuntimeError;

    async fn load_identity_connection(
        &self,
        parent: &ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<Connection>, Self::Error> {
        let (state, _revision) = self.0.load_connection(parent, connection_id).await?;
        Ok(state.present().cloned())
    }
}

impl<A, C, R, S> AccountIdentityHistory for ConnectorAccountIdentityHistory<A, C, R, S>
where
    A: AttemptStore + Send + Sync,
    C: AccountIdentityConnectionReader,
    R: ConsentRedirectAuthority + Send + Sync,
    S: StreamRead<str> + StreamAppend<str>,
{
    async fn load(
        &self,
        parent: &ProjectResourceParent,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
    ) -> Result<Option<AccountIdentityHistorySnapshot>, AccountIdentityHistoryError> {
        let Some(attempt_id) = attempt_ref.attempt_id.as_option() else {
            return Ok(None);
        };
        if attempt_id.value.is_empty() || attempt_ref.resource_parent.as_option() != Some(parent) {
            return Ok(None);
        }
        let (attempt_state, _) = self
            .attempts
            .load_attempt(parent, &attempt_id.value)
            .await
            .map_err(|error| AccountIdentityHistoryError::Attempt(Box::new(error)))?;
        let Some(attempt) = attempt_state.present().cloned() else {
            return Ok(None);
        };
        if attempt.attempt_id.as_option() != Some(attempt_id) || attempt.resource_parent.as_option() != Some(parent) {
            return Ok(None);
        }
        let Some(target) = attempt.target.as_option() else {
            return Ok(None);
        };
        if target.resource_parent.as_option() != Some(parent) {
            return Ok(None);
        }
        let Some(connection_id) = target.connection_id.as_option() else {
            return Ok(None);
        };

        let stage_snapshot = self
            .stage
            .load_by_attempt(attempt_ref)
            .await
            .map_err(|error| AccountIdentityHistoryError::Stage(Box::new(error)))?;
        let Some(staged) = stage_snapshot.present() else {
            return Ok(None);
        };
        if staged.current_version() != *staged_bundle_ref {
            return Ok(None);
        }
        let Some(genesis) = stage_snapshot.events.first() else {
            return Err(AccountIdentityHistoryError::StageTimestampMissing);
        };
        let stage = AccountIdentityStage {
            attempt_ref: staged.attempt_ref.clone(),
            staged_bundle_ref: staged.current_version(),
            connection_id: staged.connection_id.clone(),
            resource_parent: staged.resource_parent.clone(),
            written_at: SystemTime::from(genesis.recorded_at),
            lifecycle: staged.lifecycle,
            protected: staged.protection.is_some(),
        };

        let Some(connection) = self
            .connections
            .load_identity_connection(parent, &connection_id.value)
            .await
            .map_err(|error| AccountIdentityHistoryError::Connection(Box::new(error)))?
        else {
            return Ok(None);
        };

        let Some(release_ref) = target.connector_release.as_option() else {
            return Ok(None);
        };
        let Some(release_parent) = release_ref.resource_parent.as_option() else {
            return Ok(None);
        };
        let Some(release_id) = release_ref.release_id.as_option() else {
            return Ok(None);
        };
        let Some((release, _)) = self
            .catalog
            .load_release(release_parent, &release_id.value)
            .await
            .map_err(|error| AccountIdentityHistoryError::Release(Box::new(error)))?
        else {
            return Ok(None);
        };

        let Some(app_ref) = target.provider_app.as_option() else {
            return Ok(None);
        };
        let Some(app_parent) = app_ref.resource_parent.as_option() else {
            return Ok(None);
        };
        let Some(app_id) = app_ref.provider_app_id.as_option() else {
            return Ok(None);
        };
        let Some((provider_app, _)) = self
            .catalog
            .load_app(app_parent, &app_id.value)
            .await
            .map_err(|error| AccountIdentityHistoryError::ProviderApp(Box::new(error)))?
        else {
            return Ok(None);
        };

        Ok(Some(AccountIdentityHistorySnapshot {
            attempt,
            connection,
            stage,
            release,
            provider_app,
        }))
    }
}

/// Narrow one-operation view of the existing capsule service registry.
pub trait AccountIdentityCallerRegistry: Send + Sync + 'static {
    fn connections_service(
        &self,
        tenant: &TenantAccount,
    ) -> impl Future<Output = Result<RegisteredCapsuleService, CapsuleRegistryError>> + Send;
}

impl<T> AccountIdentityCallerRegistry for T
where
    T: CapsuleServiceRegistry,
{
    async fn connections_service(
        &self,
        tenant: &TenantAccount,
    ) -> Result<RegisteredCapsuleService, CapsuleRegistryError> {
        CapsuleServiceRegistry::connections_service(self, tenant).await
    }
}

/// The registered identity-probe worker class and the xkey it seals with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredAccountIdentityProbeWorker {
    service: trogon_credential_domain::RuntimeServiceId,
    xkey: RequesterXkey,
}

impl RegisteredAccountIdentityProbeWorker {
    pub fn new(service: trogon_credential_domain::RuntimeServiceId, xkey: RequesterXkey) -> Self {
        Self { service, xkey }
    }

    pub fn service(&self) -> &trogon_credential_domain::RuntimeServiceId {
        &self.service
    }

    pub fn xkey(&self) -> &RequesterXkey {
        &self.xkey
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AccountIdentityProbeWorkerRegistryError {
    #[error("no identity-probe worker is registered for the caller")]
    NotFound,
    #[error("the identity-probe worker registry is unavailable")]
    Unavailable,
}

/// The authoritative binding between a probe-worker service id and its xkey.
///
/// Probe workers have their own registrations and service authorization.
pub trait AccountIdentityProbeWorkerRegistry: Send + Sync + 'static {
    fn probe_worker(
        &self,
        tenant: &TenantAccount,
    ) -> impl Future<Output = Result<RegisteredAccountIdentityProbeWorker, AccountIdentityProbeWorkerRegistryError>> + Send;
}

/// Fail-closed stand-in for the missing probe-worker registry.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableAccountIdentityProbeWorkerRegistry;

impl AccountIdentityProbeWorkerRegistry for UnavailableAccountIdentityProbeWorkerRegistry {
    async fn probe_worker(
        &self,
        _tenant: &TenantAccount,
    ) -> Result<RegisteredAccountIdentityProbeWorker, AccountIdentityProbeWorkerRegistryError> {
        Err(AccountIdentityProbeWorkerRegistryError::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AdmissionMode {
    Probe,
    Receipt,
}

/// Contract-backed native Connector OAuth [`AccountIdentityAuthority`].
#[derive(Clone)]
pub struct ConnectorAccountIdentityAuthority<H, C, W> {
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    history: H,
    callers: C,
    workers: W,
}

impl<H, C, W> ConnectorAccountIdentityAuthority<H, C, W> {
    pub fn from_history(
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        callers: C,
        workers: W,
        history: H,
    ) -> Self {
        Self {
            tenant,
            parent,
            history,
            callers,
            workers,
        }
    }
}

impl<S, C, W>
    ConnectorAccountIdentityAuthority<
        ConnectorAccountIdentityHistory<ConsentRuntime, ConsentRuntime, ConnectorRuntime, S>,
        C,
        W,
    >
{
    pub fn from_consent_runtime(
        runtime: &ConsentRuntime,
        stage: StageStore<S>,
        tenant: TenantAccount,
        callers: C,
        workers: W,
    ) -> Self {
        let parent = runtime.parent().clone();
        let history = ConnectorAccountIdentityHistory::from_consent_runtime(runtime, stage);
        Self::from_history(tenant, parent, callers, workers, history)
    }
}

impl<H, C, W> ConnectorAccountIdentityAuthority<H, C, W>
where
    H: AccountIdentityHistory + 'static,
    C: AccountIdentityCallerRegistry + 'static,
    W: AccountIdentityProbeWorkerRegistry + 'static,
{
    async fn admit_attempt(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
        mode: AdmissionMode,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        if caller.tenant() != &self.tenant {
            return Err(AuthorityError::Denied);
        }
        let attempt_ref = attempt.attempt.as_option().ok_or(AuthorityError::Denied)?;
        let staged_bundle_ref = attempt.staged_bundle_ref.as_option().ok_or(AuthorityError::Denied)?;
        let parent = attempt_ref.resource_parent.as_option().ok_or(AuthorityError::Denied)?;
        if parent != &self.parent {
            return Err(AuthorityError::Denied);
        }
        let attempt_id = attempt_ref.attempt_id.as_option().ok_or(AuthorityError::Denied)?;
        if attempt_id.value.is_empty()
            || staged_bundle_ref.version != 1
            || staged_bundle_ref.secret.as_option() != Some(&staged_secret_ref_for_attempt(attempt_id))
            || correlation_id != &post_exchange_correlation(attempt_id)
        {
            return Err(AuthorityError::Denied);
        }

        let snapshot = self
            .history
            .load(parent, attempt_ref, staged_bundle_ref)
            .await
            .map_err(|error| AuthorityError::Unavailable(error.owner()))?
            .ok_or(AuthorityError::Denied)?;
        self.verify(snapshot, attempt_ref, staged_bundle_ref, correlation_id, mode)
    }

    fn verify(
        &self,
        snapshot: AccountIdentityHistorySnapshot,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &AuditCorrelationId,
        mode: AdmissionMode,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        let attempt = &snapshot.attempt;
        let attempt_id = attempt_ref.attempt_id.as_option().ok_or(AuthorityError::Denied)?;
        if attempt.attempt_id.as_option() != Some(attempt_id)
            || attempt.resource_parent.as_option() != Some(&self.parent)
        {
            return Err(AuthorityError::Denied);
        }
        let target = attempt.target.as_option().ok_or(AuthorityError::Denied)?;
        let request = attempt.request.as_option().ok_or(AuthorityError::Denied)?;
        if target.resource_parent.as_option() != Some(&self.parent) {
            return Err(AuthorityError::Denied);
        }
        let phase = attempt.phase.as_known().ok_or(AuthorityError::Denied)?;
        if !matches!(
            phase,
            AuthorizationAttemptPhase::Exchanging | AuthorizationAttemptPhase::OutcomeUnknown
        ) {
            return Err(AuthorityError::Denied);
        }
        let expires_at = attempt.expires_at.as_option().cloned().ok_or(AuthorityError::Denied)?;
        let attempt_expires_at = SystemTime::try_from(expires_at).map_err(|_| AuthorityError::Denied)?;
        if attempt_expires_at <= SystemTime::UNIX_EPOCH {
            return Err(AuthorityError::Denied);
        }

        let connection_id = target
            .connection_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(AuthorityError::Denied)?;
        let owner = target.owner.as_option().ok_or(AuthorityError::Denied)?;
        let release_ref = target.connector_release.as_option().ok_or(AuthorityError::Denied)?;
        let app_ref = target.provider_app.as_option().ok_or(AuthorityError::Denied)?;
        if let Some(reconnect) = target.reconnect.as_option()
            && (reconnect.expected_authorization_generation == 0
                || reconnect
                    .expected_fingerprint
                    .as_option()
                    .is_none_or(|fingerprint| fingerprint.generation == 0 || fingerprint.value.len() != 32))
        {
            return Err(AuthorityError::Denied);
        }

        match mode {
            AdmissionMode::Probe => {
                if attempt.captured.is_set()
                    || snapshot.stage.lifecycle != StagedLifecycle::Staged
                    || snapshot.stage.protected
                {
                    return Err(AuthorityError::Denied);
                }
            }
            AdmissionMode::Receipt => {
                if let Some(captured) = attempt.captured.as_option()
                    && (captured.resource_parent.as_option() != Some(&self.parent)
                        || captured.staged_bundle_ref.as_option() != Some(staged_bundle_ref)
                        || captured.provider_account.as_option().is_none())
                {
                    return Err(AuthorityError::Denied);
                }
                if snapshot.stage.lifecycle != StagedLifecycle::Staged && !snapshot.stage.protected {
                    return Err(AuthorityError::Denied);
                }
            }
        }
        if snapshot.stage.attempt_ref != *attempt_ref
            || snapshot.stage.staged_bundle_ref != *staged_bundle_ref
            || snapshot.stage.connection_id != *connection_id
            || snapshot.stage.resource_parent != credential_parent(&self.parent)
        {
            return Err(AuthorityError::Denied);
        }

        let definition = verified_definition(&snapshot.release, release_ref, target.reconnect.is_set())?;
        verify_authentication_method(definition, target, request)?;
        let (subject_kind, identity_requirements) = identity_requirements(definition)?;
        verify_provider_app(
            &snapshot.provider_app,
            app_ref,
            &snapshot.release,
            request,
            &self.parent,
        )?;
        verify_connection(&snapshot.connection, target, request, attempt_id, subject_kind, mode)?;
        if let Some(captured) = attempt.captured.as_option()
            && let Some(authorization) = snapshot.connection.authorization.as_option()
            && authorization.provider_account.as_option() != captured.provider_account.as_option()
        {
            return Err(AuthorityError::Denied);
        }

        let canonical_resource = match request.resource.as_option() {
            Some(resource) if !resource.value.is_empty() => Some(resource.value.clone()),
            Some(_) => return Err(AuthorityError::Denied),
            None => None,
        };
        if target.own_grant.is_set() && canonical_resource.is_some() {
            return Err(AuthorityError::Denied);
        }
        let project_id = self
            .parent
            .project_id
            .as_option()
            .map(|project| project.value.clone())
            .filter(|project| !project.is_empty())
            .ok_or(AuthorityError::Denied)?;
        let issuer = snapshot
            .provider_app
            .issuer
            .as_option()
            .map(|issuer| issuer.value.clone())
            .ok_or(AuthorityError::Denied)?;
        let boundary = FingerprintBoundary::from_authorized_state(AuthorizedBoundary {
            tenant: self.tenant.clone(),
            custody_project_id: project_id,
            owner: owner.clone(),
            connector_release: release_ref.clone(),
            provider_app: app_ref.clone(),
            exact_issuer: issuer,
            canonical_resource,
            subject_kind,
        })
        .map_err(|_| AuthorityError::Denied)?;

        Ok(AuthorizedAttempt {
            tenant: self.tenant.clone(),
            attempt_ref: attempt_ref.clone(),
            staged_bundle_ref: staged_bundle_ref.clone(),
            correlation_id: correlation_id.clone(),
            attempt_expires_at,
            stage_written_at: snapshot.stage.written_at,
            connector_definition_digest: release_ref
                .definition_digest
                .as_option()
                .cloned()
                .ok_or(AuthorityError::Denied)?,
            subject_kind,
            identity_requirements,
            boundary,
            probe_supported: true,
        })
    }
}

impl<H, C, W> AccountIdentityAuthority for ConnectorAccountIdentityAuthority<H, C, W>
where
    H: AccountIdentityHistory + 'static,
    C: AccountIdentityCallerRegistry + 'static,
    W: AccountIdentityProbeWorkerRegistry + 'static,
{
    async fn admit_connections(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        if caller.tenant() != &self.tenant {
            return Err(AuthorityError::Denied);
        }
        let registered = self
            .callers
            .connections_service(caller.tenant())
            .await
            .map_err(map_caller_registry_error)?;
        if registered.service() != caller.service() {
            return Err(AuthorityError::Denied);
        }
        self.admit_attempt(caller, attempt, correlation_id, AdmissionMode::Receipt)
            .await
    }

    async fn admit_probe(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedProbeWorker, AuthorityError> {
        if caller.tenant() != &self.tenant {
            return Err(AuthorityError::Denied);
        }
        let worker = self
            .workers
            .probe_worker(caller.tenant())
            .await
            .map_err(map_worker_registry_error)?;
        if worker.service() != caller.service() {
            return Err(AuthorityError::Denied);
        }
        let attempt = self
            .admit_attempt(caller, attempt, correlation_id, AdmissionMode::Probe)
            .await?;
        Ok(AuthorizedProbeWorker {
            attempt,
            worker_xkey: worker.xkey().clone(),
        })
    }
}

fn map_caller_registry_error(error: CapsuleRegistryError) -> AuthorityError {
    match error {
        CapsuleRegistryError::NotFound => AuthorityError::Denied,
        CapsuleRegistryError::Unavailable => {
            AuthorityError::Unavailable(AccountIdentityAuthorityOwner::ConnectionsServiceRegistry)
        }
    }
}

fn map_worker_registry_error(error: AccountIdentityProbeWorkerRegistryError) -> AuthorityError {
    match error {
        AccountIdentityProbeWorkerRegistryError::NotFound => AuthorityError::Denied,
        AccountIdentityProbeWorkerRegistryError::Unavailable => {
            AuthorityError::Unavailable(AccountIdentityAuthorityOwner::ProbeWorkerRegistry)
        }
    }
}

fn credential_parent(parent: &ProjectResourceParent) -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(parent.clone()))),
    }
}

fn verified_definition<'a>(
    release: &'a ConnectorRelease,
    reference: &ConnectorReleaseRef,
    reconnect: bool,
) -> Result<&'a ConnectorDefinition, AuthorityError> {
    if release.release_id.as_option() != reference.release_id.as_option()
        || release.resource_parent.as_option() != reference.resource_parent.as_option()
    {
        return Err(AuthorityError::Denied);
    }
    let standing = release.standing.as_known().ok_or(AuthorityError::Denied)?;
    let standing_ok = if reconnect {
        matches!(
            standing,
            ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
        )
    } else {
        standing == ConnectorReleaseStanding::Published
    };
    if !standing_ok {
        return Err(AuthorityError::Denied);
    }
    let digest = reference.definition_digest.as_option().ok_or(AuthorityError::Denied)?;
    if digest.algorithm != "sha256"
        || digest.value.len() != 32
        || release.definition_digest.as_option() != Some(digest)
        || release.definition_bytes.is_empty()
        || Sha256::digest(&release.definition_bytes).as_slice() != digest.value.as_slice()
    {
        return Err(AuthorityError::Denied);
    }
    let definition = release.definition.as_option().ok_or(AuthorityError::Denied)?;
    let decoded =
        ConnectorDefinition::decode_from_slice(&release.definition_bytes).map_err(|_| AuthorityError::Denied)?;
    if &decoded != definition {
        return Err(AuthorityError::Denied);
    }
    Ok(definition)
}

fn verify_authentication_method(
    definition: &ConnectorDefinition,
    target: &AuthorizationTarget,
    request: &AuthorizationRequest,
) -> Result<(), AuthorityError> {
    let method = if target.own_grant.is_set() {
        AuthenticationMethod::UserExchange
    } else if request.resource.is_set() {
        AuthenticationMethod::McpOauth
    } else {
        AuthenticationMethod::OauthAuthorizationCode
    };
    if definition.oauth.as_option().is_none()
        || !definition
            .authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(method))
    {
        return Err(AuthorityError::ProbeUnsupported);
    }
    Ok(())
}

fn identity_requirements(
    definition: &ConnectorDefinition,
) -> Result<(ProviderSubjectKind, IdentityComponentRequirements), AuthorityError> {
    let probe = definition
        .identity_probe
        .as_option()
        .ok_or(AuthorityError::ProbeUnsupported)?;
    if probe.request.is_none() {
        return Err(AuthorityError::ProbeUnsupported);
    }
    let subject_kind = probe
        .subject_kind
        .as_known()
        .filter(|kind| {
            matches!(
                *kind,
                ProviderSubjectKind::User
                    | ProviderSubjectKind::App
                    | ProviderSubjectKind::Bot
                    | ProviderSubjectKind::Service
            )
        })
        .ok_or(AuthorityError::ProbeUnsupported)?;
    let mut requirements = IdentityComponentRequirements::default();
    let mut seen = BTreeSet::new();
    let mut account_id = false;
    for field in &probe.fields {
        let attribute = field.attribute.as_known().ok_or(AuthorityError::ProbeUnsupported)?;
        if !seen.insert(attribute.to_i32()) {
            return Err(AuthorityError::ProbeUnsupported);
        }
        match attribute {
            ProviderAccountAttribute::AccountId => account_id = true,
            ProviderAccountAttribute::SubjectId => requirements.subject_id = true,
            ProviderAccountAttribute::OrganizationId => requirements.organization_id = true,
            ProviderAccountAttribute::WorkspaceId => requirements.workspace_id = true,
            ProviderAccountAttribute::InstallationId => requirements.installation_id = true,
            ProviderAccountAttribute::DisplayName | ProviderAccountAttribute::GrantedScopes => {}
            ProviderAccountAttribute::Unspecified => return Err(AuthorityError::ProbeUnsupported),
        }
    }
    if !account_id {
        return Err(AuthorityError::ProbeUnsupported);
    }
    Ok((subject_kind, requirements))
}

fn verify_provider_app(
    app: &ProviderApp,
    reference: &ProviderAppRef,
    release: &ConnectorRelease,
    request: &AuthorizationRequest,
    parent: &ProjectResourceParent,
) -> Result<(), AuthorityError> {
    let app_parent = reference.resource_parent.as_option().ok_or(AuthorityError::Denied)?;
    if app.provider_app_id.as_option() != reference.provider_app_id.as_option()
        || app.resource_parent.as_option() != Some(app_parent)
        || app.connector_id.as_option()
            != release
                .resource_parent
                .as_option()
                .and_then(|parent| parent.connector_id.as_option())
    {
        return Err(AuthorityError::Denied);
    }
    let issuer = app.issuer.as_option().ok_or(AuthorityError::Denied)?;
    if issuer.value.is_empty() || request.expected_issuer.as_option() != Some(issuer) {
        return Err(AuthorityError::Denied);
    }
    if app.lifecycle.as_known() != Some(ProviderAppLifecycle::Active) {
        return Err(AuthorityError::Denied);
    }
    let platform = match app_parent.scope.as_ref() {
        Some(trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::provider_app_parent::Scope::Project(project))
            if project.as_ref() == parent =>
        {
            false
        }
        Some(trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::provider_app_parent::Scope::Platform(_)) => true,
        _ => return Err(AuthorityError::Denied),
    };
    let origin = app.origin.as_known().ok_or(AuthorityError::Denied)?;
    if platform != (origin == ProviderAppOrigin::PlatformManaged)
        || (!platform
            && !matches!(
                origin,
                ProviderAppOrigin::CustomerSupplied | ProviderAppOrigin::DynamicallyRegistered
            ))
    {
        return Err(AuthorityError::Denied);
    }
    let kind = app
        .kind
        .as_option()
        .and_then(|kind| kind.kind.as_ref())
        .ok_or(AuthorityError::Denied)?;
    let kind_issuer = match kind {
        provider_app_kind::Kind::OauthClient(client) => client.issuer.as_option(),
        provider_app_kind::Kind::ClientIdMetadataDocument(client) => client.issuer.as_option(),
        provider_app_kind::Kind::DynamicClient(client) => client.issuer.as_option(),
        provider_app_kind::Kind::InstallationApp(_) | provider_app_kind::Kind::GrantClient(_) => {
            return Err(AuthorityError::Denied);
        }
    };
    if kind_issuer != Some(issuer) {
        return Err(AuthorityError::Denied);
    }
    Ok(())
}

fn verify_connection(
    connection: &Connection,
    target: &AuthorizationTarget,
    request: &AuthorizationRequest,
    attempt_id: &AuthorizationAttemptId,
    subject_kind: ProviderSubjectKind,
    mode: AdmissionMode,
) -> Result<(), AuthorityError> {
    let connection_id = target.connection_id.as_option().ok_or(AuthorityError::Denied)?;
    let owner = target.owner.as_option().ok_or(AuthorityError::Denied)?;
    let release_ref = target.connector_release.as_option().ok_or(AuthorityError::Denied)?;
    let app_ref = target.provider_app.as_option().ok_or(AuthorityError::Denied)?;
    if connection.id.as_option() != Some(connection_id)
        || connection.resource_parent.as_option() != target.resource_parent.as_option()
        || connection.owner.as_option() != Some(owner)
        || connection.connector_release_ref.as_option() != Some(release_ref)
        || connection.provider_app_ref.as_option() != Some(app_ref)
    {
        return Err(AuthorityError::Denied);
    }

    if let Some(reconnect) = target.reconnect.as_option() {
        if !live_connection(connection) {
            return Err(AuthorityError::Denied);
        }
        let configuration = connection
            .configuration
            .as_option()
            .and_then(|committed| committed.configuration.as_option())
            .ok_or(AuthorityError::Denied)?;
        verify_configuration(configuration, target, request, release_ref, app_ref, subject_kind)?;
        let authorization = connection.authorization.as_option().ok_or(AuthorityError::Denied)?;
        let next_generation = reconnect
            .expected_authorization_generation
            .checked_add(1)
            .ok_or(AuthorityError::Denied)?;
        let current_attempt = authorization.attempt_id.as_option() == Some(attempt_id);
        let generation_ok = authorization.authorization_generation == reconnect.expected_authorization_generation
            || (mode == AdmissionMode::Receipt
                && current_attempt
                && authorization.authorization_generation == next_generation);
        if !generation_ok
            || authorization
                .provider_account
                .as_option()
                .and_then(|account| account.fingerprint.as_option())
                != reconnect.expected_fingerprint.as_option()
        {
            return Err(AuthorityError::Denied);
        }
        return Ok(());
    }

    match mode {
        AdmissionMode::Probe => {
            if connection.lifecycle.as_known() != Some(ConnectionLifecycle::Pending)
                || connection.authorization.is_set()
            {
                return Err(AuthorityError::Denied);
            }
        }
        AdmissionMode::Receipt => match connection.lifecycle.as_known() {
            Some(ConnectionLifecycle::Pending) if !connection.authorization.is_set() => {}
            Some(
                ConnectionLifecycle::Active
                | ConnectionLifecycle::Degraded
                | ConnectionLifecycle::ReconnectRequired
                | ConnectionLifecycle::Suspended,
            ) => {
                if connection.configuration.as_option().is_none() {
                    return Err(AuthorityError::Denied);
                }
                let authorization = connection.authorization.as_option().ok_or(AuthorityError::Denied)?;
                if authorization.attempt_id.as_option() != Some(attempt_id)
                    || authorization.authorization_generation != 1
                {
                    return Err(AuthorityError::Denied);
                }
            }
            _ => return Err(AuthorityError::Denied),
        },
    }

    if let Some(committed) = connection.configuration.as_option() {
        let configuration = committed.configuration.as_option().ok_or(AuthorityError::Denied)?;
        verify_configuration(configuration, target, request, release_ref, app_ref, subject_kind)?;
    }
    Ok(())
}

fn live_connection(connection: &Connection) -> bool {
    matches!(
        connection.lifecycle.as_known(),
        Some(
            ConnectionLifecycle::Active
                | ConnectionLifecycle::Degraded
                | ConnectionLifecycle::ReconnectRequired
                | ConnectionLifecycle::Suspended
        )
    )
}

fn verify_configuration(
    configuration: &trogonai_connections_proto::connections::v1alpha1::ConnectionConfiguration,
    target: &AuthorizationTarget,
    request: &AuthorizationRequest,
    release_ref: &ConnectorReleaseRef,
    app_ref: &ProviderAppRef,
    subject_kind: ProviderSubjectKind,
) -> Result<(), AuthorityError> {
    if configuration.connector_release_ref.as_option() != Some(release_ref)
        || configuration.provider_app_ref.as_option() != Some(app_ref)
        || configuration.actor_subject_kind.as_known() != Some(subject_kind)
    {
        return Err(AuthorityError::Denied);
    }
    let method = configuration
        .authentication
        .as_option()
        .and_then(|authentication| authentication.method.as_ref())
        .ok_or(AuthorityError::Denied)?;
    if let Some(own_grant) = target.own_grant.as_option() {
        if !matches!(
            method,
            authentication::Method::UserExchange(exchange)
                if exchange.actor_app_ref.as_option() == own_grant.actor_app_ref.as_option()
                    && matches!(
                        exchange.subject_source,
                        Some(trogonai_connections_proto::connections::v1alpha1::user_exchange_grant::SubjectSource::OwnGrant(_))
                    )
        ) {
            return Err(AuthorityError::Denied);
        }
    } else if let Some(resource) = request.resource.as_option() {
        if !matches!(
            method,
            authentication::Method::McpOauth(mcp)
                if mcp.resource_uri.as_option() == Some(resource)
                    && mcp.issuer.as_option() == request.expected_issuer.as_option()
        ) {
            return Err(AuthorityError::Denied);
        }
    } else if !matches!(method, authentication::Method::OauthAuthorizationGrant(_)) {
        return Err(AuthorityError::Denied);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
