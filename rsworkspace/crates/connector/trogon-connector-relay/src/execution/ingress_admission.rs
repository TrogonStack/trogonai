//! Production authoritative admission for the native HTTPS relay.
//!
//! The adapter joins the signed-request/nonce boundary to the protected
//! Connector grant, connection-permission, and Connection histories. It then
//! appends the accepted `ConnectionAuditFact` to a protected connection-audit
//! stream and returns the durable acknowledgement required by
//! [`super::IngressAdmissionPort`]. No fixture, fallback, or caller-selected
//! authority is accepted.

use std::future::Future;
use std::sync::Arc;

use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Timestamp;
use sha2::{Digest as _, Sha256};
use trogon_aauth_verify::{SystemTimeSource, TimeSource};
use trogon_connection_audit::{AuditEventKind, AuditFactKey, relay_audit_event_id};
use trogon_connector_control::connection_grants::workload::{valid_model_grant_terms, valid_model_permit_ceiling};
use trogon_connector_control::connection_grants::{
    ConnectionGrantRead, ConnectionGrantReadError, ConnectionGrantReader,
};
use trogon_connector_control::connection_permissions::{
    ConnectionPermissionRead, ConnectionPermissionReadError, ConnectionPermissionReader,
};
use trogon_connector_control::runtime::{ConnectorRuntime, RuntimeError};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, ConnectionUseAccepted, DelegatedUse, GrantedUse, connection_audit_fact,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantRef, ConnectionOwner, ConnectionRef, ConnectionUseMode, ConnectorId,
    ConnectorReleaseRef, CredentialRoleName, Digest, HttpTransportProfile, PrincipalId, ProviderAccountRef,
    ProviderScope, ProxyBinding, ProxyBindingRef,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, ProxyProfile,
};
use trogonai_connections_proto::connections::v1alpha1::{
    AuthorizationRecord, CommittedConfiguration, ConnectionConfiguration, ConnectionLifecycle, authentication,
};
use trogonai_connections_proto::grants::v1alpha1::WorkloadHolder;
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantAudience, ConnectionGrantLifecycle, ConnectionGrantTerms, connection_grant_terms,
};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionPurpose, ConnectorCredentialUse, acquisition_purpose, connector_credential_use,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::{ConnectionPermit, WorkloadPurpose, connection_target};

use super::http_admission::{
    ConfirmationKeyring, HttpGrantError, HttpGrantResolver, ResolvedHttpGrant, WorkloadConfirmationKeyError,
    WorkloadConfirmationKeySource,
};
use super::http_ingress::{
    AuthoritativeAdmission, AuthoritativeAttribution, IngressAdmissionContext, IngressAdmissionError,
    IngressAdmissionPort,
};
use super::http_transport::{
    RELAY_PATH_PREFIX, TransportError, enforce_restrictions, model_request_allowed, validate_destination,
    validate_file_import_rules,
};
use super::journaled_http::{
    AdmittedHttpBinding, HttpInvocationRevalidator, RevalidatedAuthority, RevalidationRequest,
};
use super::{AcceptanceAcknowledgement, AdmissionError, AuthorizedUse, WorkloadUse};

/// Durable acknowledgement coordinates for one accepted invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuditReceipt {
    pub stream: String,
    pub sequence: u64,
}

/// Appends one accepted audit fact and returns only after JetStream
/// acknowledges it.
pub trait ConnectionAuditSink: Send + Sync {
    fn append(
        &self,
        key: &AuditFactKey,
        event_id: &str,
        fact: &ConnectionAuditFact,
    ) -> impl Future<Output = Result<AuditReceipt, IngressAdmissionError>> + Send;
}

/// Read port for one protected ConnectionGrant stream.
pub trait ConnectionGrantSource: Send + Sync {
    fn load(
        &self,
        reference: &ConnectionGrantRef,
    ) -> impl Future<Output = Result<ConnectionGrantRead, IngressAdmissionError>> + Send;
}

impl ConnectionGrantSource for ConnectionGrantReader {
    async fn load(&self, reference: &ConnectionGrantRef) -> Result<ConnectionGrantRead, IngressAdmissionError> {
        self.load_ref(reference).await.map_err(map_grant_error)
    }
}

fn map_grant_error(error: ConnectionGrantReadError) -> IngressAdmissionError {
    match error {
        ConnectionGrantReadError::MissingParent | ConnectionGrantReadError::MissingGrantId => {
            IngressAdmissionError::GrantMismatch
        }
        ConnectionGrantReadError::Read(_) | ConnectionGrantReadError::Subject(_) => {
            IngressAdmissionError::ProjectionStale { retry_after: None }
        }
        _ => IngressAdmissionError::Internal,
    }
}

/// Read port for one protected ConnectionPermission history.
pub trait ConnectionPermitSource: Send + Sync {
    fn load(
        &self,
        reference: &PolicyRuleRef,
    ) -> impl Future<Output = Result<ConnectionPermissionRead, IngressAdmissionError>> + Send;
}

impl ConnectionPermitSource for ConnectionPermissionReader {
    async fn load(&self, reference: &PolicyRuleRef) -> Result<ConnectionPermissionRead, IngressAdmissionError> {
        self.load_ref(reference).await.map_err(map_permission_error)
    }
}

fn map_permission_error(error: ConnectionPermissionReadError) -> IngressAdmissionError {
    match error {
        ConnectionPermissionReadError::WrongRuleKind | ConnectionPermissionReadError::MissingSubject => {
            IngressAdmissionError::GrantMismatch
        }
        ConnectionPermissionReadError::Read(_)
        | ConnectionPermissionReadError::Subject(_)
        | ConnectionPermissionReadError::RevisionUnavailable { .. }
        | ConnectionPermissionReadError::HistoryAppeared { .. } => {
            IngressAdmissionError::ProjectionStale { retry_after: None }
        }
        _ => IngressAdmissionError::Internal,
    }
}

/// HTTP authority derived from the committed method and its pinned release.
#[derive(Clone, Debug)]
pub enum LiveHttpAuthentication {
    Credentialed(Vec<CredentialRoleName>),
    NoProviderCredential(Box<ProxyProfile>),
}

/// Live Connection, release, and app state needed to admit a proxy binding.
#[derive(Clone, Debug)]
pub struct LiveConnection {
    pub connection_ref: ConnectionRef,
    pub configuration_digest: Digest,
    pub lifecycle: ConnectionLifecycle,
    pub authorization_generation: u64,
    pub authentication: LiveHttpAuthentication,
    pub granted_scopes: Vec<ProviderScope>,
    pub owner: ConnectionOwner,
    pub release_ref: ConnectorReleaseRef,
    pub release_standing: ConnectorReleaseStanding,
    pub app_lifecycle: Option<ProviderAppLifecycle>,
    pub stream_revision: u64,
}

/// Read port for the Connection, its pinned release, and optional app.
pub trait LiveConnectionSource: Send + Sync {
    fn load(
        &self,
        reference: &ConnectionRef,
    ) -> impl Future<Output = Result<Option<LiveConnection>, IngressAdmissionError>> + Send;
}

/// Production binding reader over the protected Connector runtime history.
#[derive(Clone)]
pub struct ConnectorBindingSource {
    runtime: ConnectorRuntime,
}

impl ConnectorBindingSource {
    #[must_use]
    pub const fn new(runtime: ConnectorRuntime) -> Self {
        Self { runtime }
    }

    #[must_use]
    pub const fn runtime(&self) -> &ConnectorRuntime {
        &self.runtime
    }
}

impl LiveConnectionSource for ConnectorBindingSource {
    async fn load(&self, reference: &ConnectionRef) -> Result<Option<LiveConnection>, IngressAdmissionError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        let id = reference
            .connection_id
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        let (state, revision) = self
            .runtime
            .load_connection(parent, &id.value)
            .await
            .map_err(map_runtime_error)?;
        let Some(connection) = state.present() else {
            return Ok(None);
        };
        if connection.id.as_option() != Some(id) || connection.resource_parent.as_option() != Some(parent) {
            return Err(IngressAdmissionError::Internal);
        }
        let lifecycle = connection.lifecycle.as_known().ok_or(IngressAdmissionError::Internal)?;
        let authorization = connection
            .authorization
            .as_option()
            .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
        let committed = connection
            .configuration
            .as_option()
            .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
        verify_configuration(committed, reference)?;
        let release_ref = connection
            .connector_release_ref
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::Internal)?;
        if reference.connector_release_ref.as_option() != Some(&release_ref) {
            return Err(IngressAdmissionError::Internal);
        }
        let committed_configuration = committed
            .configuration
            .as_option()
            .ok_or(IngressAdmissionError::Internal)?;
        if committed_configuration.connector_release_ref.as_option() != Some(&release_ref)
            || committed_configuration.provider_app_ref.as_option() != connection.provider_app_ref.as_option()
        {
            return Err(IngressAdmissionError::Internal);
        }
        let release_parent = release_ref
            .resource_parent
            .as_option()
            .ok_or(IngressAdmissionError::Internal)?;
        let release_id = release_ref
            .release_id
            .as_option()
            .ok_or(IngressAdmissionError::Internal)?;
        let (release_state, _) = self
            .runtime
            .load_release(release_parent, &release_id.value)
            .await
            .map_err(map_runtime_error)?;
        let release = release_state.present().ok_or(IngressAdmissionError::ReleaseBlocked)?;
        if release.release_id.as_option() != Some(release_id)
            || release.resource_parent.as_option() != Some(release_parent)
            || release.definition_digest.as_option() != release_ref.definition_digest.as_option()
        {
            return Err(IngressAdmissionError::Internal);
        }
        let release_standing = release.standing.as_known().ok_or(IngressAdmissionError::Internal)?;
        let app_lifecycle = match connection.provider_app_ref.as_option() {
            Some(app_ref) => {
                let app_parent = app_ref
                    .resource_parent
                    .as_option()
                    .ok_or(IngressAdmissionError::Internal)?;
                let app_id = app_ref
                    .provider_app_id
                    .as_option()
                    .ok_or(IngressAdmissionError::Internal)?;
                let (app_state, _) = self
                    .runtime
                    .load_app(app_parent, &app_id.value)
                    .await
                    .map_err(map_runtime_error)?;
                let app = app_state
                    .present()
                    .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
                if app.provider_app_id.as_option() != Some(app_id)
                    || app.resource_parent.as_option() != Some(app_parent)
                {
                    return Err(IngressAdmissionError::Internal);
                }
                Some(app.lifecycle.as_known().ok_or(IngressAdmissionError::Internal)?)
            }
            None => None,
        };
        let owner = connection
            .owner
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::Internal)?;
        let configuration_digest = committed
            .configuration_digest
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::Internal)?;
        let authentication =
            live_authentication(committed_configuration, authorization, release.definition.as_option())?;
        let granted_scopes = authorization
            .granted_authority
            .as_option()
            .map(|authority| authority.scopes.clone())
            .unwrap_or_default();
        Ok(Some(LiveConnection {
            connection_ref: reference.clone(),
            configuration_digest,
            lifecycle,
            authorization_generation: authorization.authorization_generation,
            authentication,
            granted_scopes,
            owner,
            release_ref,
            release_standing,
            app_lifecycle,
            stream_revision: revision.unwrap_or(0),
        }))
    }
}

fn live_authentication(
    configuration: &ConnectionConfiguration,
    authorization: &AuthorizationRecord,
    definition: Option<&ConnectorDefinition>,
) -> Result<LiveHttpAuthentication, IngressAdmissionError> {
    let method = configuration
        .authentication
        .as_option()
        .and_then(|authentication| authentication.method.as_ref())
        .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
    if !matches!(method, authentication::Method::None(_)) {
        return Ok(LiveHttpAuthentication::Credentialed(
            authorization
                .bindings
                .iter()
                .filter_map(|binding| binding.role.as_option().cloned())
                .collect(),
        ));
    }
    let definition = definition.ok_or(IngressAdmissionError::ConnectionUnavailable)?;
    if !authorization.bindings.is_empty()
        || authorization.provider_account.is_set()
        || authorization.account_claim_id.is_set()
        || !definition
            .authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(AuthenticationMethod::None))
    {
        return Err(IngressAdmissionError::ConnectionUnavailable);
    }
    let profile = definition
        .proxy
        .as_option()
        .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
    Ok(LiveHttpAuthentication::NoProviderCredential(Box::new(profile.clone())))
}

fn verify_configuration(
    committed: &CommittedConfiguration,
    reference: &ConnectionRef,
) -> Result<(), IngressAdmissionError> {
    if committed.configuration_digest.as_option() != reference.configuration_digest.as_option() {
        return Err(IngressAdmissionError::Internal);
    }
    let digest = committed
        .configuration_digest
        .as_option()
        .ok_or(IngressAdmissionError::Internal)?;
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(IngressAdmissionError::Internal);
    }
    let actual = Sha256::digest(&committed.configuration_bytes);
    if actual.as_slice() != digest.value.as_slice() {
        return Err(IngressAdmissionError::Internal);
    }
    let decoded = ConnectionConfiguration::decode_from_slice(&committed.configuration_bytes)
        .map_err(|_| IngressAdmissionError::Internal)?;
    if committed.configuration.as_option() != Some(&decoded) {
        return Err(IngressAdmissionError::Internal);
    }
    Ok(())
}

fn map_runtime_error(error: RuntimeError) -> IngressAdmissionError {
    match error {
        RuntimeError::Read(_) => IngressAdmissionError::ProjectionStale { retry_after: None },
        _ => IngressAdmissionError::Internal,
    }
}

struct ObservedAdmission {
    holder: connection_grant_terms::Holder,
    terms: ConnectionGrantTerms,
    permit_ref: PolicyRuleRef,
    delegation: Option<DelegatedUse>,
}

#[derive(Clone, Copy)]
enum PermitUse {
    Session,
    Workload(WorkloadPurpose),
}

/// Real [`IngressAdmissionPort`] and [`HttpInvocationRevalidator`] over the
/// protected Connector histories and a durable connection-audit stream.
#[derive(Clone)]
pub struct ConnectorIngressAdmission<G, P, C, A> {
    grants: G,
    permits: P,
    connections: C,
    audit: A,
    clock: Arc<dyn TimeSource>,
}

impl<G, P, C, A> ConnectorIngressAdmission<G, P, C, A> {
    pub fn new(grants: G, permits: P, connections: C, audit: A) -> Self {
        Self {
            grants,
            permits,
            connections,
            audit,
            clock: Arc::new(SystemTimeSource),
        }
    }

    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn TimeSource>) -> Self {
        self.clock = clock;
        self
    }
}

impl<G, P, C, A> ConnectorIngressAdmission<G, P, C, A>
where
    G: ConnectionGrantSource,
    P: ConnectionPermitSource,
    C: LiveConnectionSource,
    A: ConnectionAuditSink,
{
    async fn observe(&self, context: &IngressAdmissionContext<'_>) -> Result<ObservedAdmission, IngressAdmissionError> {
        let reference = context.binding().grant();
        let expected_binding_ref = ProxyBindingRef {
            grant_ref: MessageField::some(reference.clone()),
            binding_id: MessageField::some(context.binding().binding_id().clone()),
        };
        if context.binding_ref() != &expected_binding_ref {
            return Err(IngressAdmissionError::GrantMismatch);
        }
        let read = self.grants.load(reference).await?;
        if read.stream_revision == 0 {
            return Err(IngressAdmissionError::GrantMismatch);
        }
        let grant = read.present().ok_or(IngressAdmissionError::GrantMismatch)?;
        let terms = grant
            .terms
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        if grant.grant_id.as_option() != reference.grant_id.as_option()
            || grant.resource_parent.as_option() != reference.resource_parent.as_option()
            || terms.resource_parent.as_option() != reference.resource_parent.as_option()
            || terms.mode.as_known() != Some(ConnectionUseMode::HttpProxy)
            || terms.audience.as_known() != Some(ConnectionGrantAudience::HttpProxy)
            || terms.proxy_binding.as_option() != Some(context.binding().binding())
            || terms.authorization_generation == 0
        {
            return Err(IngressAdmissionError::GrantMismatch);
        }
        if terms.authorization_generation != context.binding().authorization_generation() {
            return Err(IngressAdmissionError::ConnectionSuperseded);
        }
        if grant.lifecycle.as_known() != Some(ConnectionGrantLifecycle::Activated) {
            return Err(IngressAdmissionError::ConnectionUnavailable);
        }
        let expires_at = terms
            .expires_at
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        if expires_at.seconds <= self.clock.now() {
            return Err(IngressAdmissionError::ConnectionUnavailable);
        }
        if terms.authority_ceiling.as_option().is_none() {
            return Err(IngressAdmissionError::GrantMismatch);
        }
        let holder = terms
            .holder
            .as_ref()
            .cloned()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        let permit_use = match &holder {
            connection_grant_terms::Holder::SessionAttempt(holder) => {
                if context.file_import_id().is_some() || context.provider_account().is_some() {
                    return Err(IngressAdmissionError::GrantMismatch);
                }
                if holder.session_id.as_option().is_none()
                    || holder.execution_attempt_id.is_empty()
                    || holder.plan_digest.as_option().is_none()
                {
                    return Err(IngressAdmissionError::GrantMismatch);
                }
                PermitUse::Session
            }
            connection_grant_terms::Holder::Workload(holder) => {
                let purpose = validate_workload(
                    &terms,
                    holder,
                    context.tenant(),
                    context.file_import_id(),
                    context.provider_account(),
                )
                .map_err(workload_admission_error)?;
                PermitUse::Workload(purpose)
            }
        };
        check_model_revision(
            permit_use,
            read.stream_revision,
            context.binding().model_grant_revision(),
        )?;
        let connection_ref = terms
            .connection_ref
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        let connection = self
            .connections
            .load(connection_ref)
            .await?
            .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
        if &connection.connection_ref != connection_ref
            || connection_ref.configuration_digest.as_option() != Some(&connection.configuration_digest)
            || connection.connection_ref.connector_release_ref.as_option() != Some(&connection.release_ref)
        {
            return Err(IngressAdmissionError::Internal);
        }
        validate_connection_standing(&connection, &terms, context.binding().binding())?;
        let path = provider_path(context.binding().binding(), context.target_uri())?;
        enforce_authority_restrictions(&terms, &connection, context.method(), path)?;

        let admitted_permit = terms
            .admitting_permit_ref
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        if admitted_permit.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
            || admitted_permit.stream_revision == 0
        {
            return Err(IngressAdmissionError::GrantMismatch);
        }
        let permit_read = self.permits.load(&admitted_permit).await?;
        let permit_ref = evaluate_permits(
            &permit_read,
            &connection,
            context.binding().binding(),
            &admitted_permit,
            Some((context.method(), path)),
            permit_use,
        )?;
        let delegation = delegation_for(&connection, &admitted_permit)?;
        Ok(ObservedAdmission {
            holder,
            terms,
            permit_ref,
            delegation,
        })
    }
}

// A changed grant may name a new key or replica. It needs a new signed request.
fn check_model_revision(usage: PermitUse, observed: u64, signed: Option<u64>) -> Result<(), IngressAdmissionError> {
    let expected = matches!(usage, PermitUse::Workload(WorkloadPurpose::ModelInference)).then_some(observed);
    if expected != signed {
        return Err(IngressAdmissionError::GrantMismatch);
    }
    Ok(())
}

fn workload_admission_error(error: HttpGrantError) -> IngressAdmissionError {
    match error {
        HttpGrantError::UnsupportedHolder | HttpGrantError::FileImportRequired => IngressAdmissionError::GrantMismatch,
        _ => IngressAdmissionError::NotPermitted,
    }
}

fn validate_workload(
    terms: &ConnectionGrantTerms,
    holder: &WorkloadHolder,
    tenant: &str,
    file_import: Option<&FileImportId>,
    account: Option<&ProviderAccountRef>,
) -> Result<WorkloadPurpose, HttpGrantError> {
    let principal = holder.principal.as_option().ok_or(HttpGrantError::UnsupportedHolder)?;
    if principal.spiffe_id.is_empty()
        || tenant.is_empty()
        || principal.tenant != tenant
        || principal.project.is_empty()
        || principal.application_id.is_some()
    {
        return Err(HttpGrantError::UnsupportedHolder);
    }
    let binding = terms.proxy_binding.as_option().ok_or(HttpGrantError::BindingMismatch)?;
    match principal.role.as_known() {
        Some(WorkloadRole::LlmGateway) => {
            if holder.purpose.as_known() != Some(WorkloadPurpose::ModelInference) {
                return Err(HttpGrantError::PurposeMismatch);
            }
            if file_import.is_some() || account.is_some() || !valid_model_grant_terms(terms) {
                return Err(HttpGrantError::BindingMismatch);
            }
            Ok(WorkloadPurpose::ModelInference)
        }
        Some(WorkloadRole::Files) => {
            if holder.purpose.as_known() != Some(WorkloadPurpose::FileImport) {
                return Err(HttpGrantError::PurposeMismatch);
            }
            if binding.transport_profile.as_known() != Some(HttpTransportProfile::FiniteBufferedHttpsV1) {
                return Err(HttpGrantError::BindingMismatch);
            }
            let rules = terms
                .authority_ceiling
                .as_option()
                .and_then(|ceiling| ceiling.http_requests.as_option())
                .ok_or(HttpGrantError::BindingMismatch)?;
            validate_file_import_rules(binding, rules).map_err(|_| HttpGrantError::BindingMismatch)?;
            if file_import.is_none_or(|id| id.value.is_empty()) {
                return Err(HttpGrantError::FileImportRequired);
            }
            match (
                binding.credential_role.as_option(),
                holder.provider_account.as_option(),
                account,
            ) {
                (Some(role), Some(granted), Some(requested)) if !role.value.is_empty() && granted == requested => {}
                (None, None, None) => {}
                _ => return Err(HttpGrantError::ProviderAccountMismatch),
            }
            Ok(WorkloadPurpose::FileImport)
        }
        _ => Err(HttpGrantError::UnsupportedHolder),
    }
}

fn validate_connection_standing(
    connection: &LiveConnection,
    terms: &ConnectionGrantTerms,
    binding: &ProxyBinding,
) -> Result<(), IngressAdmissionError> {
    if connection.lifecycle != ConnectionLifecycle::Active {
        return Err(IngressAdmissionError::ConnectionUnavailable);
    }
    if connection.authorization_generation != terms.authorization_generation {
        return Err(IngressAdmissionError::ConnectionSuperseded);
    }
    if !matches!(
        connection.release_standing,
        ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
    ) {
        return Err(IngressAdmissionError::ReleaseBlocked);
    }
    if connection
        .app_lifecycle
        .is_some_and(|lifecycle| lifecycle != ProviderAppLifecycle::Active)
    {
        return Err(IngressAdmissionError::ConnectionUnavailable);
    }
    match (&connection.authentication, binding.credential_role.as_option()) {
        (LiveHttpAuthentication::Credentialed(roles), Some(role)) if !role.value.is_empty() && roles.contains(role) => {
        }
        (LiveHttpAuthentication::NoProviderCredential(profile), None)
            if profile.transport_profile == binding.transport_profile
                && matches!(terms.holder, Some(connection_grant_terms::Holder::Workload(_))) => {}
        _ => return Err(IngressAdmissionError::ConnectionUnavailable),
    }
    let ceiling = terms
        .authority_ceiling
        .as_option()
        .ok_or(IngressAdmissionError::GrantMismatch)?;
    if !scope_subset(&connection.granted_scopes, &ceiling.scopes) {
        return Err(IngressAdmissionError::NotPermitted);
    }
    Ok(())
}

fn evaluate_permits(
    read: &ConnectionPermissionRead,
    connection: &LiveConnection,
    binding: &ProxyBinding,
    admitted_ref: &PolicyRuleRef,
    request: Option<(&str, &str)>,
    permit_use: PermitUse,
) -> Result<PolicyRuleRef, IngressAdmissionError> {
    let observed = read.policy_ref();
    if observed.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || observed.stream_revision == 0
        || observed.subject.as_option() != admitted_ref.subject.as_option()
        || observed.stream_revision < admitted_ref.stream_revision
    {
        return Err(IngressAdmissionError::ProjectionStale { retry_after: None });
    }
    if matches!(permit_use, PermitUse::Workload(WorkloadPurpose::ModelInference))
        && (&observed != admitted_ref
            || person_principal(&connection.owner)?.is_none_or(|owner| owner.value.is_empty()))
    {
        return Err(IngressAdmissionError::NotPermitted);
    }
    let policy = read.policy().ok_or(IngressAdmissionError::NotPermitted)?;
    if policy.permitted.is_empty() {
        return Err(IngressAdmissionError::NotPermitted);
    }
    let connector_id = connection
        .release_ref
        .resource_parent
        .as_option()
        .and_then(|parent| parent.connector_id.as_option())
        .ok_or(IngressAdmissionError::Internal)?;
    let upstream = binding.upstream.as_option().ok_or(IngressAdmissionError::Internal)?;
    for permit in &policy.permitted {
        if permit_admits(
            permit,
            connection,
            &observed,
            connector_id,
            upstream,
            request,
            permit_use,
        )? {
            return Ok(observed);
        }
    }
    Err(IngressAdmissionError::NotPermitted)
}

fn permit_admits(
    permit: &ConnectionPermit,
    connection: &LiveConnection,
    policy_ref: &PolicyRuleRef,
    connector_id: &ConnectorId,
    upstream: &trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost,
    request: Option<(&str, &str)>,
    permit_use: PermitUse,
) -> Result<bool, IngressAdmissionError> {
    let Some(target) = permit.target.as_option().and_then(|target| target.target.as_ref()) else {
        return Ok(false);
    };
    let person = person_principal(&connection.owner)?;
    let target_matches = match target {
        connection_target::Target::ConnectionId(id) => {
            connection.connection_ref.connection_id.as_option() == Some(id.as_ref())
        }
        connection_target::Target::Under(under) => {
            person.is_none()
                && matches!(connection.authentication, LiveHttpAuthentication::Credentialed(_))
                && under.project_id.as_option()
                    == connection
                        .connection_ref
                        .resource_parent
                        .as_option()
                        .and_then(|parent| parent.project_id.as_option())
        }
    };
    if !target_matches {
        return Ok(false);
    }
    let mode_matches = if permit.modes.is_empty() {
        true
    } else {
        permit
            .modes
            .iter()
            .any(|mode| mode.as_known() == Some(ConnectionUseMode::HttpProxy))
    };
    if !mode_matches {
        return Ok(false);
    }
    if let Some(ceiling) = permit.ceiling.as_option() {
        if ceiling.connector_id.as_option() != Some(connector_id) {
            return Ok(false);
        }
        if !ceiling.scopes.is_empty() && !scope_subset(&connection.granted_scopes, &ceiling.scopes) {
            return Ok(false);
        }
        match ceiling.http_requests.as_option() {
            Some(restrictions) => {
                if let Some((method, path)) = request {
                    enforce_restrictions(std::slice::from_ref(restrictions), method, upstream, path)
                        .map_err(map_restriction_error)?;
                } else if restrictions.rules.is_empty()
                    || !restrictions
                        .rules
                        .iter()
                        .all(|rule| rule.host.as_option() == Some(upstream))
                {
                    return Ok(false);
                }
            }
            None if ceiling.scopes.is_empty() => return Ok(false),
            None => {}
        }
    }
    let subject = policy_ref
        .subject
        .as_option()
        .and_then(|subject| subject.subject.as_ref());
    let subject_is_agent = matches!(subject, Some(policy_subject::Subject::AgentId(_)));
    let subject_is_node = matches!(subject, Some(policy_subject::Subject::Node(_)));
    let workload_role = match subject {
        Some(policy_subject::Subject::Workload(role)) => role.as_known(),
        _ => None,
    };
    match permit_use {
        PermitUse::Session => {
            if !permit.workload_purposes.is_empty() || (!subject_is_agent && !subject_is_node) {
                return Ok(false);
            }
            if person.is_some() && (!matches!(target, connection_target::Target::ConnectionId(_)) || !subject_is_agent)
            {
                return Ok(false);
            }
        }
        PermitUse::Workload(purpose) => {
            let required_role = match purpose {
                WorkloadPurpose::FileImport => WorkloadRole::Files,
                WorkloadPurpose::ModelInference => {
                    let Some((method, path)) = request else {
                        return Ok(false);
                    };
                    let rules = permit
                        .ceiling
                        .as_option()
                        .and_then(|ceiling| ceiling.http_requests.as_option());
                    if !matches!(target, connection_target::Target::ConnectionId(_))
                        || !valid_model_permit_ceiling(permit.ceiling.as_option())
                        || !matches!(permit.workload_purposes.as_slice(), [purpose] if purpose.as_known() == Some(WorkloadPurpose::ModelInference))
                        || !matches!(permit.modes.as_slice(), [mode] if mode.as_known() == Some(ConnectionUseMode::HttpProxy))
                        || !rules.is_some_and(|rules| model_request_allowed(rules, method, upstream, path))
                    {
                        return Ok(false);
                    }
                    WorkloadRole::LlmGateway
                }
                _ => return Ok(false),
            };
            if workload_role != Some(required_role)
                || !permit
                    .workload_purposes
                    .iter()
                    .any(|candidate| candidate.as_known() == Some(purpose))
            {
                return Ok(false);
            }
            if person.is_some() && !matches!(target, connection_target::Target::ConnectionId(_)) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn provider_path<'a>(binding: &ProxyBinding, target_uri: &'a str) -> Result<&'a str, IngressAdmissionError> {
    let prefix = format!("{}{RELAY_PATH_PREFIX}", binding.relay_origin);
    let rest = target_uri
        .strip_prefix(&prefix)
        .ok_or(IngressAdmissionError::GrantMismatch)?;
    if !rest.starts_with('/') {
        return Err(IngressAdmissionError::GrantMismatch);
    }
    Ok(rest.split('?').next().unwrap_or(rest))
}

fn enforce_authority_restrictions(
    terms: &ConnectionGrantTerms,
    connection: &LiveConnection,
    method: &str,
    path: &str,
) -> Result<(), IngressAdmissionError> {
    let binding = terms
        .proxy_binding
        .as_option()
        .ok_or(IngressAdmissionError::GrantMismatch)?;
    let upstream = binding.upstream.as_option().ok_or(IngressAdmissionError::Internal)?;
    if let LiveHttpAuthentication::NoProviderCredential(profile) = &connection.authentication {
        let destination = validate_destination(profile, binding).map_err(map_restriction_error)?;
        let rules = destination
            .file_import_rules
            .as_option()
            .ok_or(IngressAdmissionError::NotPermitted)?;
        enforce_restrictions(std::slice::from_ref(rules), method, upstream, path).map_err(map_restriction_error)?;
        if let Some(restrictions) = profile.restrictions.as_option() {
            enforce_restrictions(std::slice::from_ref(restrictions), method, upstream, path)
                .map_err(map_restriction_error)?;
        }
    }
    let Some(ceiling) = terms.authority_ceiling.as_option() else {
        return Err(IngressAdmissionError::GrantMismatch);
    };
    let Some(restrictions) = ceiling.http_requests.as_option() else {
        return Ok(());
    };
    if matches!(&terms.holder, Some(connection_grant_terms::Holder::Workload(holder))
        if holder.purpose.as_known() == Some(WorkloadPurpose::ModelInference))
        && !model_request_allowed(restrictions, method, upstream, path)
    {
        return Err(IngressAdmissionError::NotPermitted);
    }
    enforce_restrictions(std::slice::from_ref(restrictions), method, upstream, path).map_err(map_restriction_error)
}

fn map_restriction_error(error: TransportError) -> IngressAdmissionError {
    match error {
        TransportError::RestrictionDenied => IngressAdmissionError::NotPermitted,
        _ => IngressAdmissionError::UnsupportedRestriction,
    }
}

fn scope_subset(granted: &[ProviderScope], allowed: &[ProviderScope]) -> bool {
    granted
        .iter()
        .all(|scope| allowed.iter().any(|candidate| candidate == scope))
}

fn person_principal(owner: &ConnectionOwner) -> Result<Option<&PrincipalId>, IngressAdmissionError> {
    match owner.owner.as_ref() {
        Some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::connection_owner::Owner::Person(
                person,
            ),
        ) => {
            let principal = person.principal_id.as_option();
            if principal.is_none() {
                return Err(IngressAdmissionError::NotPermitted);
            }
            Ok(principal)
        }
        Some(_) => Ok(None),
        None => Err(IngressAdmissionError::NotPermitted),
    }
}

fn delegation_for(
    connection: &LiveConnection,
    admitted_ref: &PolicyRuleRef,
) -> Result<Option<DelegatedUse>, IngressAdmissionError> {
    Ok(person_principal(&connection.owner)?.map(|owner| DelegatedUse {
        owner: MessageField::some(owner.clone()),
        delegating_permit_ref: MessageField::some(admitted_ref.clone()),
    }))
}

impl<G, P, C, A> IngressAdmissionPort for ConnectorIngressAdmission<G, P, C, A>
where
    G: ConnectionGrantSource + Clone,
    P: ConnectionPermitSource + Clone,
    C: LiveConnectionSource + Clone,
    A: ConnectionAuditSink + Clone,
{
    async fn admit(
        &self,
        context: IngressAdmissionContext<'_>,
    ) -> Result<AuthoritativeAdmission, IngressAdmissionError> {
        let observed = self.observe(&context).await?;
        let grant_ref = context.binding().grant().clone();
        let credential_use = ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: MessageField::some(grant_ref.clone()),
                    binding_id: context.binding().binding_id().clone().into(),
                },
            ))),
        };
        let correlation_id = AuditCorrelationId {
            value: uuid::Uuid::new_v4().to_string(),
        };
        let purpose = AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        };
        let ObservedAdmission {
            holder,
            terms,
            permit_ref,
            delegation,
        } = observed;
        let connection_ref = terms
            .connection_ref
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::Internal)?;
        let attribution = |principal: PrincipalId| {
            AuthoritativeAttribution::new(
                connection_ref.clone(),
                principal,
                NodeId {
                    value: context.tenant().to_owned(),
                },
                permit_ref,
                delegation,
                ConnectionUseMode::HttpProxy,
                terms.authorization_generation,
                context.request_bytes(),
            )
        };
        match holder {
            connection_grant_terms::Holder::SessionAttempt(holder) => {
                let agent_id = holder
                    .agent_revision_ref
                    .as_option()
                    .map(|reference| reference.agent_id.clone())
                    .filter(|agent_id| !agent_id.is_empty())
                    .ok_or(IngressAdmissionError::Internal)?;
                let granted_use = GrantedUse {
                    session_id: holder.session_id.clone(),
                    execution_attempt_id: holder.execution_attempt_id.clone(),
                    plan_digest: holder.plan_digest.clone(),
                    grant_ref: MessageField::some(grant_ref.clone()),
                };
                Ok(
                    AuthoritativeAdmission::new(granted_use, credential_use, correlation_id, purpose)
                        .with_attribution(attribution(PrincipalId { value: agent_id })),
                )
            }
            connection_grant_terms::Holder::Workload(holder) => {
                let principal = holder
                    .principal
                    .as_option()
                    .cloned()
                    .ok_or(IngressAdmissionError::Internal)?;
                let file_import_id = context.file_import_id().cloned();
                let workload_use = WorkloadUse {
                    grant_ref,
                    principal: principal.clone(),
                    purpose: holder.purpose.as_known().ok_or(IngressAdmissionError::Internal)?,
                    file_import_id,
                    provider_account: context.provider_account().cloned(),
                };
                Ok(
                    AuthoritativeAdmission::new_workload(workload_use, credential_use, correlation_id, purpose)
                        .with_attribution(attribution(PrincipalId {
                            value: principal.spiffe_id,
                        })),
                )
            }
        }
    }

    async fn record_acceptance(
        &self,
        context: IngressAdmissionContext<'_>,
        admission: &AuthoritativeAdmission,
    ) -> Result<AcceptanceAcknowledgement, IngressAdmissionError> {
        let attribution = admission.attribution().ok_or(IngressAdmissionError::Internal)?;
        let tenant = attribution.tenant().clone();
        let (authorization, key) = match admission.authorized_use() {
            AuthorizedUse::Session(granted) => {
                let key = AuditFactKey::granted(
                    tenant.clone(),
                    attribution.connection_ref().clone(),
                    context.invocation_id().clone(),
                    context.binding().grant().clone(),
                    admission.correlation_id().clone(),
                )
                .map_err(|_| IngressAdmissionError::Internal)?;
                (
                    connection_audit_fact::Authorization::Granted(Box::new(granted.clone())),
                    key,
                )
            }
            AuthorizedUse::Workload(workload) if workload.purpose == WorkloadPurpose::ModelInference => {
                let model = workload.model_audit().ok_or(IngressAdmissionError::Internal)?;
                let key = AuditFactKey::model_inference(
                    tenant.clone(),
                    attribution.connection_ref().clone(),
                    context.invocation_id().clone(),
                    model.clone(),
                    admission.correlation_id().clone(),
                )
                .map_err(|_| IngressAdmissionError::Internal)?;
                (
                    connection_audit_fact::Authorization::ModelInference(Box::new(model)),
                    key,
                )
            }
            AuthorizedUse::Workload(workload) => {
                let audit_workload = workload.files_audit();
                let key = AuditFactKey::workload(
                    tenant.clone(),
                    attribution.connection_ref().clone(),
                    context.invocation_id().clone(),
                    audit_workload.clone(),
                    admission.correlation_id().clone(),
                )
                .map_err(|_| IngressAdmissionError::Internal)?;
                (
                    connection_audit_fact::Authorization::Workload(Box::new(audit_workload)),
                    key,
                )
            }
        };
        let fact = ConnectionAuditFact {
            connection_ref: MessageField::some(attribution.connection_ref().clone()),
            tenant: MessageField::some(tenant.clone()),
            principal: MessageField::some(attribution.principal().clone()),
            invocation_id: MessageField::some(context.invocation_id().clone()),
            occurred_at: MessageField::some(Timestamp {
                seconds: self.clock.now(),
                nanos: 0,
                ..Default::default()
            }),
            mcp_tool: MessageField::none(),
            mcp_binding_id: MessageField::none(),
            permit_ref: MessageField::some(attribution.permit_ref().clone()),
            delegation: match attribution.delegation() {
                Some(delegation) => MessageField::some(delegation.clone()),
                None => MessageField::none(),
            },
            proxy_binding_id: MessageField::some(context.binding().binding_id().clone()),
            mode: Some(attribution.mode().into()),
            authorization_generation: Some(attribution.authorization_generation()),
            authorization: Some(authorization),
            fact: Some(connection_audit_fact::Fact::Accepted(Box::new(ConnectionUseAccepted {
                request_bytes: attribution.request_bytes(),
                budget_decisions: Vec::new(),
            }))),
        };
        let grant_project = context
            .binding()
            .grant()
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .map(|project| project.value.as_str())
            .ok_or(IngressAdmissionError::Internal)?;
        let event_id = relay_audit_event_id(
            context.tenant(),
            grant_project,
            context.binding().grant_id(),
            context.invocation_id().value.as_str(),
            AuditEventKind::Acceptance,
        )
        .map_err(|_| IngressAdmissionError::Internal)?;
        let receipt = self.audit.append(&key, &event_id, &fact).await?;
        AcceptanceAcknowledgement::from_durable_ack(
            event_id,
            receipt.stream,
            receipt.sequence,
            context.invocation_id().clone(),
            admission.correlation_id().clone(),
        )
        .map_err(|error| match error {
            AdmissionError::MissingAcceptance | AdmissionError::AcceptanceMismatch => {
                IngressAdmissionError::AuditUnavailable { retry_after: None }
            }
            _ => IngressAdmissionError::Internal,
        })
    }
}

impl<G, P, C, A> HttpInvocationRevalidator for ConnectorIngressAdmission<G, P, C, A>
where
    G: ConnectionGrantSource + Clone,
    P: ConnectionPermitSource + Clone,
    C: LiveConnectionSource + Clone,
    A: ConnectionAuditSink + Clone,
{
    type Error = IngressAdmissionError;

    async fn revalidate(&self, request: RevalidationRequest) -> Result<RevalidatedAuthority, Self::Error> {
        let tenant = request.tenant().to_owned();
        let read = self.grants.load(request.grant()).await?;
        if read.stream_revision == 0 {
            return Err(IngressAdmissionError::ConnectionUnavailable);
        }
        let grant = read.present().ok_or(IngressAdmissionError::ConnectionUnavailable)?;
        if grant.lifecycle.as_known() != Some(ConnectionGrantLifecycle::Activated) {
            return Err(IngressAdmissionError::ConnectionUnavailable);
        }
        let terms = grant.terms.as_option().ok_or(IngressAdmissionError::GrantMismatch)?;
        if terms.authorization_generation != request.authorization_generation() {
            return Err(IngressAdmissionError::ConnectionSuperseded);
        }
        let binding = terms
            .proxy_binding
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        if binding != request.pinned_binding() {
            return Err(IngressAdmissionError::GrantMismatch);
        }
        let expires_at = terms
            .expires_at
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        if expires_at.seconds <= self.clock.now() {
            return Err(IngressAdmissionError::ConnectionUnavailable);
        }
        let connection_ref = terms
            .connection_ref
            .as_option()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        let connection = self
            .connections
            .load(connection_ref)
            .await?
            .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
        validate_connection_standing(&connection, terms, binding)?;
        let admitted_permit = terms
            .admitting_permit_ref
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::GrantMismatch)?;
        let permit_read = self.permits.load(&admitted_permit).await?;
        let method_and_path = match request.request_facts() {
            Some(facts) => {
                let path = provider_path(binding, facts.target_uri())?;
                enforce_authority_restrictions(terms, &connection, facts.method(), path)?;
                Some((facts.method(), path))
            }
            None => None,
        };
        let permit_use = match (terms.holder.as_ref(), request.workload_use.as_ref()) {
            (Some(connection_grant_terms::Holder::SessionAttempt(_)), None) => PermitUse::Session,
            (Some(connection_grant_terms::Holder::Workload(holder)), Some(admitted)) => {
                if method_and_path.is_none()
                    || &admitted.grant_ref != request.grant()
                    || holder.principal.as_option() != Some(&admitted.principal)
                    || holder.purpose.as_known() != Some(admitted.purpose)
                    || holder.provider_account.as_option() != admitted.provider_account.as_ref()
                {
                    return Err(IngressAdmissionError::NotPermitted);
                }
                let purpose = validate_workload(
                    terms,
                    holder,
                    &tenant,
                    admitted.file_import_id.as_ref(),
                    admitted.provider_account.as_ref(),
                )
                .map_err(workload_admission_error)?;
                PermitUse::Workload(purpose)
            }
            _ => return Err(IngressAdmissionError::GrantMismatch),
        };
        check_model_revision(permit_use, read.stream_revision, request.model_grant_revision)?;
        evaluate_permits(
            &permit_read,
            &connection,
            binding,
            &admitted_permit,
            method_and_path,
            permit_use,
        )?;
        Ok(RevalidatedAuthority::new(connection.authorization_generation))
    }
}

/// Loads the grant named by each request and selects its confirmation key.
///
/// The relay serves the configured bindings for one tenant. A request chooses
/// one grant within those bindings, and the grant's terms supply the
/// generation, expiry, request ceiling and confirmation-key thumbprint.
#[derive(Clone)]
pub struct ConnectorHttpGrantResolver<G> {
    grants: G,
    bindings: Arc<Vec<ProxyBinding>>,
    keys: ConfirmationKeyring,
    tenant: String,
    workload_keys: Option<Arc<dyn WorkloadConfirmationKeySource>>,
    clock: Arc<dyn TimeSource>,
}

impl<G> ConnectorHttpGrantResolver<G> {
    pub fn new(
        grants: G,
        bindings: Vec<ProxyBinding>,
        keys: ConfirmationKeyring,
    ) -> Result<Self, ConnectorHttpGrantResolverError> {
        if bindings.is_empty()
            || bindings
                .iter()
                .any(|binding| binding.binding_id.as_option().is_none_or(|id| id.value.is_empty()))
        {
            return Err(ConnectorHttpGrantResolverError::MissingBinding);
        }
        Ok(Self {
            grants,
            bindings: Arc::new(bindings),
            workload_keys: keys.workload_source(),
            keys,
            tenant: String::new(),
            clock: Arc::new(SystemTimeSource),
        })
    }

    #[must_use]
    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = tenant.into();
        self
    }

    #[must_use]
    pub fn with_workload_keys(mut self, keys: Arc<dyn WorkloadConfirmationKeySource>) -> Self {
        self.workload_keys = Some(keys);
        self
    }

    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn TimeSource>) -> Self {
        self.clock = clock;
        self
    }
}

impl<G> HttpGrantResolver for ConnectorHttpGrantResolver<G>
where
    G: ConnectionGrantSource,
{
    async fn resolve(&self, context: &ProxyRequestContext) -> Result<ResolvedHttpGrant, HttpGrantError> {
        let binding_ref = context.binding_ref.as_option().ok_or(HttpGrantError::BindingMismatch)?;
        let grant_ref = binding_ref.grant_ref.as_option().ok_or(HttpGrantError::UnknownGrant)?;
        let binding_id = binding_ref
            .binding_id
            .as_option()
            .ok_or(HttpGrantError::BindingMismatch)?;
        let binding = self
            .bindings
            .iter()
            .find(|candidate| candidate.binding_id.as_option() == Some(binding_id))
            .ok_or(HttpGrantError::BindingMismatch)?;
        let read = self.grants.load(grant_ref).await.map_err(map_resolver_grant_error)?;
        if read.stream_revision == 0 {
            return Err(HttpGrantError::UnknownGrant);
        }
        let grant = read.present().ok_or(HttpGrantError::UnknownGrant)?;
        let terms = grant.terms.as_option().ok_or(HttpGrantError::UnknownGrant)?;
        if grant.grant_id.as_option() != grant_ref.grant_id.as_option()
            || grant.resource_parent.as_option() != grant_ref.resource_parent.as_option()
            || terms.resource_parent.as_option() != grant_ref.resource_parent.as_option()
        {
            return Err(HttpGrantError::UnknownGrant);
        }
        if terms.mode.as_known() != Some(ConnectionUseMode::HttpProxy)
            || terms.audience.as_known() != Some(ConnectionGrantAudience::HttpProxy)
            || terms.proxy_binding.as_option() != Some(binding)
            || terms.authorization_generation == 0
        {
            return Err(HttpGrantError::BindingMismatch);
        }
        if grant.lifecycle.as_known() != Some(ConnectionGrantLifecycle::Activated) {
            return Err(HttpGrantError::GrantUnavailable);
        }
        let expires_at = terms.expires_at.as_option().ok_or(HttpGrantError::BindingMismatch)?;
        if expires_at.seconds <= self.clock.now() {
            return Err(HttpGrantError::GrantUnavailable);
        }
        if terms.authority_ceiling.as_option().is_none() {
            return Err(HttpGrantError::BindingMismatch);
        }
        let thumbprint = terms
            .confirmation_key_thumbprint
            .as_option()
            .ok_or(HttpGrantError::BindingMismatch)?;
        let (key, admitted) = match terms.holder.as_ref() {
            Some(connection_grant_terms::Holder::SessionAttempt(holder)) => {
                if !binding.credential_role.is_set() {
                    return Err(HttpGrantError::BindingMismatch);
                }
                if context.file_import_id.is_set() || context.provider_account.is_set() {
                    return Err(HttpGrantError::UnsupportedHolder);
                }
                if holder.session_id.as_option().is_none()
                    || holder.execution_attempt_id.is_empty()
                    || holder
                        .agent_revision_ref
                        .as_option()
                        .is_none_or(|reference| reference.agent_id.is_empty())
                    || holder.plan_digest.as_option().is_none()
                {
                    return Err(HttpGrantError::UnsupportedHolder);
                }
                let key = self
                    .keys
                    .key_for(thumbprint)
                    .ok_or(HttpGrantError::ConfirmationKeyUnavailable)?
                    .clone();
                (
                    key,
                    AdmittedHttpBinding::new(binding.clone(), grant_ref.clone(), terms.authorization_generation),
                )
            }
            Some(connection_grant_terms::Holder::Workload(holder)) => {
                let principal = holder.principal.as_option().ok_or(HttpGrantError::UnsupportedHolder)?;
                let purpose = validate_workload(
                    terms,
                    holder,
                    &self.tenant,
                    context.file_import_id.as_option(),
                    context.provider_account.as_option(),
                )?;
                let source = self
                    .workload_keys
                    .as_ref()
                    .ok_or(HttpGrantError::WorkloadKeyAuthorityUnavailable)?;
                let key = source
                    .key_for(principal, thumbprint)
                    .await
                    .map_err(|error| match error {
                        WorkloadConfirmationKeyError::NotFound => HttpGrantError::ConfirmationKeyUnavailable,
                        WorkloadConfirmationKeyError::Unavailable => HttpGrantError::WorkloadKeyAuthorityUnavailable,
                    })?;
                key.require_grant_thumbprint(thumbprint)
                    .map_err(|_| HttpGrantError::ConfirmationKeyUnavailable)?;
                let admitted = match purpose {
                    WorkloadPurpose::FileImport => AdmittedHttpBinding::new_file_import(
                        binding.clone(),
                        grant_ref.clone(),
                        terms.authorization_generation,
                    ),
                    WorkloadPurpose::ModelInference => {
                        AdmittedHttpBinding::new(binding.clone(), grant_ref.clone(), terms.authorization_generation)
                            .map(|binding| binding.with_model_grant(read.stream_revision))
                    }
                    _ => return Err(HttpGrantError::PurposeMismatch),
                };
                (key, admitted)
            }
            None => return Err(HttpGrantError::UnsupportedHolder),
        };
        let restrictions = terms
            .authority_ceiling
            .as_option()
            .and_then(|ceiling| ceiling.http_requests.as_option())
            .map(|requests| vec![requests.clone()])
            .unwrap_or_default();
        let admitted = admitted
            .map_err(|_| HttpGrantError::BindingMismatch)?
            .with_grant_expiry(expires_at.seconds)
            .with_restrictions(restrictions);
        Ok(ResolvedHttpGrant::new(admitted, key))
    }
}

fn map_resolver_grant_error(error: IngressAdmissionError) -> HttpGrantError {
    match error {
        IngressAdmissionError::GrantMismatch => HttpGrantError::UnknownGrant,
        IngressAdmissionError::ConnectionUnavailable => HttpGrantError::GrantUnavailable,
        _ => HttpGrantError::LookupFailed,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConnectorHttpGrantResolverError {
    #[error("the relay must serve at least one complete binding")]
    MissingBinding,
}

#[cfg(test)]
mod tests;
use trogonai_connections_proto::access::v1alpha1::ProxyRequestContext;
