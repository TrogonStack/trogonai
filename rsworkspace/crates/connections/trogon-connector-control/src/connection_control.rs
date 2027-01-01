//! Connection status and disconnect handlers.
//!
//! The slice is deliberately bounded: it reads the authoritative Connection
//! stream, authorizes the typed custody project and logical owner, and commits
//! the terminal lifecycle command. Provider revocation, material destruction
//! and profile purge remain lifecycle-worker obligations recorded on the
//! Connection; this module never performs a synchronous provider cleanup.

use control_v1::ControlFailureReason as Reason;
use std::fmt::Write as _;
use trogonai_base_proto::google::rpc::Code;

use std::str::FromStr as _;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::CommandId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;

use crate::admin::{AdminContext, AdminError, AdminNamespace, Clock, SystemClock};
use crate::admin_requests::{
    AdminMutationClaim, AdminMutationCreate, AdminMutationKey, AdminMutationPhase, AdminMutationStore,
    AdminMutationTarget, AdminMutationTargetKind,
};
use crate::authorization_attempts::{AuthorizationAttemptState, ConsentError, authorization_status};
use crate::connections::UpdateConnection;
use crate::onboarding::OnboardingStore;
use crate::operator_admission::static_onboarding::StaticControlReceiptReader;
use crate::page_cursor_key::PageCursorKey;

/// The authority a caller must hold over one Connection: its immutable custody
/// project and its immutable logical owner.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionAuthority {
    pub resource_parent: types::ProjectResourceParent,
    pub owner: types::ConnectionOwner,
}

impl ConnectionAuthority {
    // Keep bulk listing and administrative receipts project-only.
    pub fn from_connection(connection: &Connection) -> Result<Self, ConnectionControlError> {
        let authority = Self::from_state(connection)?;
        authority.require_project_owner()?;
        Ok(authority)
    }

    fn from_state(connection: &Connection) -> Result<Self, ConnectionControlError> {
        let resource_parent = connection
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::Internal("connection has no resource parent".to_owned()))?;
        let owner = connection
            .owner
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::Internal("connection has no owner".to_owned()))?;
        Ok(Self { resource_parent, owner })
    }

    pub(crate) fn require_owner(&self, context: &AdminContext) -> Result<(), ConnectionControlError> {
        if let Some(types::connection_owner::Owner::Person(person)) = self.owner.owner.as_ref() {
            if matches!(&context.namespace, AdminNamespace::Tenant(tenant) if !tenant.is_empty())
                && !context.principal.is_empty()
                && person
                    .principal_id
                    .as_option()
                    .is_some_and(|id| id.value == context.principal)
            {
                return Ok(());
            }
            return Err(ConnectionControlError::PermissionDenied);
        }
        self.require_project_owner()
    }

    fn for_operation(
        connection: &Connection,
        context: &AdminContext,
        action: ConnectionAction,
    ) -> Result<Self, ConnectionControlError> {
        let authority = Self::from_state(connection)?;
        if matches!(authority.owner.owner, Some(types::connection_owner::Owner::Person(_)))
            && !personal_oauth(connection, &authority.resource_parent, action)
        {
            return Err(ConnectionControlError::OwnerKindNotEnabled);
        }
        authority.require_owner(context)?;
        Ok(authority)
    }

    /// Use for project-scoped operations that do not accept personal accounts.
    pub fn require_project_owner(&self) -> Result<(), ConnectionControlError> {
        match self.owner.owner.as_ref() {
            Some(types::connection_owner::Owner::Project(project)) => {
                if project.project_id.as_option() != self.resource_parent.project_id.as_option() {
                    return Err(ConnectionControlError::Internal(
                        "project owner does not equal the custody project".to_owned(),
                    ));
                }
                Ok(())
            }
            Some(types::connection_owner::Owner::Workspace(_)) | Some(types::connection_owner::Owner::Person(_)) => {
                Err(ConnectionControlError::OwnerKindNotEnabled)
            }
            None => Err(ConnectionControlError::Internal("connection owner is unset".to_owned())),
        }
    }
}

// The consent resolver verifies the catalog release and selects the ProviderApp.
// Read those pins from the authoritative reservation, never from the caller.
fn personal_oauth(connection: &Connection, parent: &types::ProjectResourceParent, action: ConnectionAction) -> bool {
    let (Some(release), Some(app)) = (
        connection.connector_release_ref.as_option(),
        connection.provider_app_ref.as_option(),
    ) else {
        return false;
    };
    if release
        .resource_parent
        .as_option()
        .and_then(|p| p.connector_id.as_option())
        .is_none_or(|id| id.value.is_empty())
        || release.release_id.as_option().is_none_or(|id| id.value.is_empty())
        || release
            .definition_digest
            .as_option()
            .is_none_or(|digest| digest.algorithm != "sha256" || digest.value.len() != 32)
        || app.provider_app_id.as_option().is_none_or(|id| id.value.is_empty())
    {
        return false;
    }
    match app.resource_parent.as_option().and_then(|p| p.scope.as_ref()) {
        Some(types::provider_app_parent::Scope::Platform(_)) => {}
        Some(types::provider_app_parent::Scope::Project(project)) if project.as_ref() == parent => {}
        _ => return false,
    }
    // No configuration exists until consent completes. A reservation can only
    // be observed by its owner, never disconnected as an established grant.
    if matches!(
        connection.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Pending | connections_v1::ConnectionLifecycle::Aborted)
    ) {
        return action == ConnectionAction::ReadStatus
            && !connection.configuration.is_set()
            && !connection.authorization.is_set();
    }
    let Some(config) = connection
        .configuration
        .as_option()
        .and_then(|committed| committed.configuration.as_option())
    else {
        return false;
    };
    config.connector_release_ref.as_option() == Some(release)
        && config.provider_app_ref.as_option() == Some(app)
        && matches!(
            config.authentication.as_option().and_then(|auth| auth.method.as_ref()),
            Some(connections_v1::authentication::Method::OauthAuthorizationGrant(_))
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionAction {
    ReadStatus,
    Disconnect,
}

/// Live authorization for the custody parent and the logical owner. The
/// parent gate runs before the stream read so an unauthorized caller cannot
/// probe child existence. The owner gate runs after the authoritative load.
pub trait ConnectionAuthorizer: Send + Sync {
    fn authorize_project(
        &self,
        context: &AdminContext,
        action: ConnectionAction,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), ConnectionControlError>;

    fn authorize_owner(
        &self,
        context: &AdminContext,
        action: ConnectionAction,
        authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError>;
}

pub struct DenyAll;

impl ConnectionAuthorizer for DenyAll {
    fn authorize_project(
        &self,
        _context: &AdminContext,
        _action: ConnectionAction,
        _parent: &types::ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        Err(ConnectionControlError::PermissionDenied)
    }

    fn authorize_owner(
        &self,
        _context: &AdminContext,
        _action: ConnectionAction,
        _authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError> {
        Err(ConnectionControlError::PermissionDenied)
    }
}

/// The narrow store port this slice needs. `ConnectorRuntime` already
/// implements it through its `OnboardingStore` implementation.
pub trait ConnectionControlStore: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> impl Future<Output = Result<Option<(Connection, u64)>, Self::Error>> + Send;

    fn update_connection(
        &self,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
}

impl<T> ConnectionControlStore for T
where
    T: OnboardingStore + Send + Sync,
{
    type Error = T::Error;

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        OnboardingStore::load_connection(self, parent, connection_id).await
    }

    async fn update_connection(&self, command: UpdateConnection, expected_revision: u64) -> Result<u64, Self::Error> {
        OnboardingStore::update_connection(self, command, expected_revision).await
    }
}

/// Command-id-aware recovery for a Connection mutation. Disconnect uses a
/// stable command id so a retry can prove whether the original append
/// committed even when its reply or receipt write was lost.
#[async_trait::async_trait]
pub trait ConnectionCommandRecovery: Send + Sync {
    async fn update_connection_with_command_id(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, ConnectionControlError>;

    async fn recover_connection_command(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
        command_id: CommandId,
        command: &UpdateConnection,
        expected_revision: u64,
    ) -> Result<Option<u64>, ConnectionControlError>;
}

/// Authoritative AuthorizationAttempt read port for status routes.
#[async_trait::async_trait]
pub trait AuthorizationStatusStore: Send + Sync {
    async fn load_authorization_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<Option<(AuthorizationAttemptState, u64)>, ConnectionControlError>;
}

/// Projection-backed Connection collection read port for filtered status pages.
#[async_trait::async_trait]
pub trait ConnectionStatusListing: Send + Sync {
    async fn list_connections(
        &self,
        parent: &types::ProjectResourceParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<(Connection, u64)>, Option<String>), ConnectionControlError>;
}

/// Transport-neutral consent workflows owned by the authorization_attempts
/// module. Implementations keep browser redirects transient and receipts
/// durable.
#[async_trait::async_trait]
pub trait ConnectionConsentApi: Send + Sync {
    async fn start_connect(
        &self,
        context: AdminContext,
        request: control_v1::StartConnectRequest,
    ) -> Result<control_v1::StartConnectResponse, ConnectionControlError>;

    async fn reconnect(
        &self,
        context: AdminContext,
        request: control_v1::ReconnectRequest,
    ) -> Result<control_v1::ReconnectResponse, ConnectionControlError>;

    async fn cancel_connect(
        &self,
        context: AdminContext,
        request: control_v1::CancelConnectRequest,
    ) -> Result<control_v1::CancelConnectResponse, ConnectionControlError>;

    async fn get_consent_receipt(
        &self,
        context: AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, ConnectionControlError>;
}

#[async_trait::async_trait]
impl ConnectionCommandRecovery for crate::runtime::ConnectorRuntime {
    async fn update_connection_with_command_id(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, ConnectionControlError> {
        crate::runtime::ConnectorRuntime::update_connection_with_command_id(
            self,
            &command,
            expected_revision,
            command_id,
        )
        .await
        .map_err(|error| match error {
            crate::runtime::RuntimeError::CommandConflict => ConnectionControlError::IdempotencyConflict,
            error => ConnectionControlError::Unavailable(error.to_string()),
        })
    }

    async fn recover_connection_command(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
        command_id: CommandId,
        command: &UpdateConnection,
        expected_revision: u64,
    ) -> Result<Option<u64>, ConnectionControlError> {
        match crate::runtime::ConnectorRuntime::recover_connection_command(
            self,
            parent,
            connection_id,
            command_id,
            command,
            Some(expected_revision),
        )
        .await
        {
            Ok(revision) => Ok(revision),
            Err(crate::runtime::RuntimeError::CommandConflict) => Err(ConnectionControlError::IdempotencyConflict),
            Err(error) => Err(ConnectionControlError::Unavailable(error.to_string())),
        }
    }
}

#[async_trait::async_trait]
impl AuthorizationStatusStore for crate::runtime::ConnectorRuntime {
    async fn load_authorization_attempt(
        &self,
        _parent: &types::ProjectResourceParent,
        _attempt_id: &str,
    ) -> Result<Option<(AuthorizationAttemptState, u64)>, ConnectionControlError> {
        Err(ConnectionControlError::Unavailable(
            "authorization attempts are not configured".to_owned(),
        ))
    }
}

#[async_trait::async_trait]
impl AuthorizationStatusStore for crate::authorization_attempts::AuthorizationAttemptStore {
    async fn load_authorization_attempt(
        &self,
        _parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<Option<(AuthorizationAttemptState, u64)>, ConnectionControlError> {
        let (state, revision) = self
            .load(attempt_id)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        Ok(revision.map(|revision| (state, revision)))
    }
}

#[async_trait::async_trait]
impl ConnectionStatusListing for crate::runtime::ConnectorRuntime {
    async fn list_connections(
        &self,
        parent: &types::ProjectResourceParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<(Connection, u64)>, Option<String>), ConnectionControlError> {
        let (resources, next) = crate::runtime::ConnectorRuntime::list_connections(self, parent, page_size, page_token)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        let mut connections = Vec::with_capacity(resources.len());
        for resource in resources {
            let revision = resource.stream_revision;
            let connection = resource
                .state
                .into_option()
                .ok_or_else(|| ConnectionControlError::Internal("connection projection has no state".to_owned()))?;
            connections.push((connection, revision));
        }
        Ok((connections, next))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionControlError {
    #[error("invalid request: {0}")]
    InvalidArgument(String),
    #[error("resource is not available")]
    ResourceNotAvailable,
    #[error("permission denied")]
    PermissionDenied,
    #[error("stream revision conflict")]
    RevisionConflict,
    #[error("idempotency conflict")]
    IdempotencyConflict,
    #[error("request is outside the issuance window")]
    RequestExpired,
    #[error("another authorization attempt is in progress")]
    AttemptInProgress,
    #[error("the authorization attempt cannot be cancelled")]
    NotCancellable,
    #[error("the connection is terminal")]
    TerminalConnection,
    #[error("the release does not support this authorization method")]
    UnsupportedMethod,
    #[error("the provider is unavailable")]
    ProviderUnavailable,
    #[error("the provider rejected the request")]
    ProviderRejected,
    #[error("the provider account is already connected")]
    AccountAlreadyConnected,
    #[error("the provider account does not match the connection")]
    AccountMismatch,
    #[error("authorization failed")]
    AuthorizationFailed,
    #[error("the authorization attempt expired")]
    AuthorizationExpired,
    #[error("the requested scope is not allowed")]
    ScopeNotAllowed,
    #[error("rate limited")]
    RateLimited,
    #[error("mutation outcome is unknown")]
    OutcomeUnknown,
    #[error("owner kind is not enabled")]
    OwnerKindNotEnabled,
    #[error("storage unavailable: {0}")]
    Unavailable(String),
    #[error("internal failure: {0}")]
    Internal(String),
}

impl From<AdminError> for ConnectionControlError {
    #[allow(unreachable_patterns)]
    fn from(error: AdminError) -> Self {
        match error {
            AdminError::InvalidArgument(message) => Self::InvalidArgument(message),
            AdminError::PageCursor(_) => Self::InvalidArgument("invalid page cursor".to_owned()),
            AdminError::ResourceNotAvailable => Self::ResourceNotAvailable,
            AdminError::PermissionDenied => Self::PermissionDenied,
            AdminError::RevisionConflict => Self::RevisionConflict,
            AdminError::IdempotencyConflict => Self::IdempotencyConflict,
            AdminError::RequestExpired => Self::RequestExpired,
            AdminError::OutcomeUnknown => Self::OutcomeUnknown,
            AdminError::Unavailable(message) => Self::Unavailable(message),
            AdminError::Internal(message) => Self::Internal(message),
            _ => Self::Internal("unmapped administration failure".to_owned()),
        }
    }
}

impl From<ConsentError> for ConnectionControlError {
    fn from(error: ConsentError) -> Self {
        match error {
            ConsentError::InvalidArgument(message) => Self::InvalidArgument(message),
            ConsentError::PermissionDenied => Self::PermissionDenied,
            ConsentError::ResourceNotAvailable => Self::ResourceNotAvailable,
            ConsentError::RevisionConflict => Self::RevisionConflict,
            ConsentError::IdempotencyConflict => Self::IdempotencyConflict,
            ConsentError::AttemptInProgress => Self::AttemptInProgress,
            ConsentError::NotCancellable => Self::NotCancellable,
            ConsentError::TerminalConnection => Self::TerminalConnection,
            ConsentError::UnsupportedMethod => Self::UnsupportedMethod,
            ConsentError::ProviderUnavailable => Self::ProviderUnavailable,
            ConsentError::ProviderRejected => Self::ProviderRejected,
            ConsentError::AccountAlreadyConnected => Self::AccountAlreadyConnected,
            ConsentError::AccountMismatch => Self::AccountMismatch,
            ConsentError::AuthorizationFailed | ConsentError::AuthorizationUnavailable(_) => Self::AuthorizationFailed,
            ConsentError::AuthorizationExpired => Self::AuthorizationExpired,
            ConsentError::OwnerKindNotEnabled => Self::OwnerKindNotEnabled,
            ConsentError::ScopeNotAllowed => Self::ScopeNotAllowed,
            ConsentError::RequestExpired => Self::RequestExpired,
            ConsentError::RateLimited => Self::RateLimited,
            ConsentError::OutcomeUnknown => Self::OutcomeUnknown,
            ConsentError::Custody(message) | ConsentError::Unavailable(message) => Self::Unavailable(message),
            ConsentError::Internal(message) => Self::Internal(message),
        }
    }
}

impl From<crate::PageCursorError> for ConnectionControlError {
    fn from(_error: crate::PageCursorError) -> Self {
        Self::InvalidArgument("invalid page cursor".to_owned())
    }
}

impl ConnectionControlError {
    pub fn failure_reason(&self) -> control_v1::ControlFailureReason {
        match self {
            ConnectionControlError::InvalidArgument(_) => Reason::InvalidArgument,
            ConnectionControlError::ResourceNotAvailable => Reason::ResourceNotAvailable,
            ConnectionControlError::PermissionDenied => Reason::PermissionDenied,
            ConnectionControlError::RevisionConflict => Reason::RevisionConflict,
            ConnectionControlError::IdempotencyConflict => Reason::IdempotencyConflict,
            ConnectionControlError::RequestExpired => Reason::RequestExpired,
            ConnectionControlError::AttemptInProgress => Reason::AttemptInProgress,
            ConnectionControlError::NotCancellable => Reason::NotCancellable,
            ConnectionControlError::TerminalConnection => Reason::TerminalConnection,
            ConnectionControlError::UnsupportedMethod => Reason::UnsupportedMethod,
            ConnectionControlError::ProviderUnavailable => Reason::ProviderUnavailable,
            ConnectionControlError::ProviderRejected => Reason::ProviderRejected,
            ConnectionControlError::AccountAlreadyConnected => Reason::AccountAlreadyConnected,
            ConnectionControlError::AccountMismatch => Reason::AccountMismatch,
            ConnectionControlError::AuthorizationFailed => Reason::AuthorizationFailed,
            ConnectionControlError::AuthorizationExpired => Reason::AuthorizationExpired,
            ConnectionControlError::OwnerKindNotEnabled => Reason::OwnerKindNotEnabled,
            ConnectionControlError::ScopeNotAllowed => Reason::ScopeNotAllowed,
            ConnectionControlError::RateLimited => Reason::RateLimited,
            ConnectionControlError::OutcomeUnknown => Reason::OutcomeUnknown,
            ConnectionControlError::Unavailable(_) | ConnectionControlError::Internal(_) => Reason::Unavailable,
        }
    }

    pub fn canonical_code(&self) -> trogonai_base_proto::google::rpc::Code {
        match self {
            ConnectionControlError::InvalidArgument(_) => Code::INVALID_ARGUMENT,
            ConnectionControlError::ResourceNotAvailable => Code::NOT_FOUND,
            ConnectionControlError::PermissionDenied => Code::PERMISSION_DENIED,
            ConnectionControlError::RevisionConflict | ConnectionControlError::IdempotencyConflict => Code::ABORTED,
            ConnectionControlError::RequestExpired
            | ConnectionControlError::AttemptInProgress
            | ConnectionControlError::NotCancellable
            | ConnectionControlError::TerminalConnection
            | ConnectionControlError::UnsupportedMethod
            | ConnectionControlError::AccountAlreadyConnected
            | ConnectionControlError::AccountMismatch
            | ConnectionControlError::AuthorizationExpired
            | ConnectionControlError::OwnerKindNotEnabled
            | ConnectionControlError::ScopeNotAllowed
            | ConnectionControlError::ProviderRejected
            | ConnectionControlError::AuthorizationFailed => Code::FAILED_PRECONDITION,
            ConnectionControlError::ProviderUnavailable => Code::UNAVAILABLE,
            ConnectionControlError::RateLimited => Code::RESOURCE_EXHAUSTED,
            ConnectionControlError::OutcomeUnknown => Code::UNKNOWN,
            ConnectionControlError::Unavailable(_) => Code::UNAVAILABLE,
            ConnectionControlError::Internal(_) => Code::INTERNAL,
        }
    }
}

pub struct ConnectionControl<S, A, R> {
    store: S,
    authorizer: A,
    requests: R,
    clock: Box<dyn Clock + Send + Sync>,
    page_cursor_key: Option<PageCursorKey>,
    consent: Option<std::sync::Arc<dyn ConnectionConsentApi>>,
    static_receipts: Option<std::sync::Arc<dyn StaticControlReceiptReader>>,
}

impl<S, A, R> ConnectionControl<S, A, R>
where
    S: ConnectionControlStore,
    A: ConnectionAuthorizer,
    R: AdminMutationStore,
{
    pub fn new(store: S, authorizer: A, requests: R) -> Self {
        Self {
            store,
            authorizer,
            requests,
            clock: Box::new(SystemClock),
            page_cursor_key: None,
            consent: None,
            static_receipts: None,
        }
    }

    pub fn with_clock(mut self, clock: impl Clock + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    pub fn with_page_cursor_key(mut self, key: PageCursorKey) -> Self {
        self.page_cursor_key = Some(key);
        self
    }

    pub fn with_consent_api(mut self, consent: std::sync::Arc<dyn ConnectionConsentApi>) -> Self {
        self.consent = Some(consent);
        self
    }

    pub fn with_static_control_receipts(mut self, reader: std::sync::Arc<dyn StaticControlReceiptReader>) -> Self {
        self.static_receipts = Some(reader);
        self
    }

    pub async fn get_connection_status(
        &self,
        context: &AdminContext,
        request: control_v1::GetConnectionStatusRequest,
    ) -> Result<control_v1::GetConnectionStatusResponse, ConnectionControlError> {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("resource is required".to_owned()))?;
        let (parent, connection_id) = request_target(&resource)?;
        self.authorizer
            .authorize_project(context, ConnectionAction::ReadStatus, &parent)?;
        let (connection, revision) = self
            .load_authorized(context, ConnectionAction::ReadStatus, &parent, &connection_id)
            .await?;
        let status = connection_status(&connection, revision, self.clock.now_seconds())?;
        Ok(control_v1::GetConnectionStatusResponse { status: status.into() })
    }

    pub async fn disconnect(
        &self,
        context: &AdminContext,
        request: control_v1::DisconnectRequest,
    ) -> Result<control_v1::DisconnectResponse, ConnectionControlError>
    where
        S: ConnectionCommandRecovery,
    {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("resource is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("mutation is required".to_owned()))?;
        let (parent, connection_id) = request_target(&resource)?;
        let request_id = mutation
            .request_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ConnectionControlError::InvalidArgument("request_id is required".to_owned()))?;
        let issued_at = mutation
            .issued_at
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("issued_at is required".to_owned()))?;
        let expected_revision = mutation
            .expected_revision
            .ok_or_else(|| ConnectionControlError::InvalidArgument("expected revision is required".to_owned()))?;
        if expected_revision == 0 {
            return Err(ConnectionControlError::InvalidArgument(
                "expected revision must be positive".to_owned(),
            ));
        }

        self.authorizer
            .authorize_project(context, ConnectionAction::Disconnect, &parent)?;
        let (connection, observed_revision) = self
            .load_authorized(context, ConnectionAction::Disconnect, &parent, &connection_id)
            .await?;

        let key = mutation_key(context, &parent, &request_id);
        let intent = disconnect_intent(&parent, &connection_id, &request_id, &issued_at, expected_revision);
        let digest = intent_digest(&intent)?;
        let command_id = command_id_for(&key, &request_id)?;
        let target = AdminMutationTarget {
            kind: AdminMutationTargetKind::Connection,
            parent: project_id(&parent),
            resource_id: connection_id.value.clone(),
        };

        let claim = match self
            .requests
            .load(&key)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
        {
            Some(record) => {
                if !claim_matches(&record.claim, &key, &target, digest, command_id) {
                    return Err(ConnectionControlError::IdempotencyConflict);
                }
                match record.claim.phase {
                    AdminMutationPhase::Committed => {
                        let bytes = record.claim.response.ok_or_else(|| {
                            ConnectionControlError::Internal("committed disconnect has no response".to_owned())
                        })?;
                        return decode_disconnect_response(&bytes, &resource);
                    }
                    AdminMutationPhase::Claimed | AdminMutationPhase::OutcomeUnknown => {
                        let claim = DisconnectClaim {
                            key: key.clone(),
                            claim: record.claim,
                            revision: record.revision,
                        };
                        if let Some(command) = disconnect_recovery_command(&connection, &parent, &connection_id)?
                            && let Some(revision) = self
                                .store
                                .recover_connection_command(
                                    &parent,
                                    &connection_id.value,
                                    command_id,
                                    &command,
                                    expected_revision,
                                )
                                .await?
                        {
                            return self
                                .finish_disconnect(claim, &resource, &parent, &connection_id, revision)
                                .await;
                        }
                        claim
                    }
                }
            }
            None => {
                check_issuance_window(self.clock.now_seconds(), &issued_at)?;
                if observed_revision != expected_revision {
                    return Err(ConnectionControlError::RevisionConflict);
                }
                let now = self.clock.now_seconds();
                let accepted = accepted_receipt(&request_id, &resource, &parent, now);
                let claim = AdminMutationClaim {
                    method: key.method.clone(),
                    parent: key.parent.clone(),
                    target: target.clone(),
                    intent_digest: digest,
                    command_id: command_id.to_string(),
                    phase: AdminMutationPhase::Claimed,
                    response: Some(accepted.encode_to_vec()),
                };
                match self
                    .requests
                    .create(&key, &claim)
                    .await
                    .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
                {
                    AdminMutationCreate::Created(revision) => DisconnectClaim {
                        key: key.clone(),
                        claim,
                        revision,
                    },
                    AdminMutationCreate::AlreadyExists => {
                        let record = self
                            .requests
                            .load(&key)
                            .await
                            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
                            .ok_or_else(|| {
                                ConnectionControlError::Unavailable("disconnect claim disappeared".to_owned())
                            })?;
                        if !claim_matches(&record.claim, &key, &target, digest, command_id) {
                            return Err(ConnectionControlError::IdempotencyConflict);
                        }
                        if record.claim.phase == AdminMutationPhase::Committed {
                            let bytes = record.claim.response.ok_or_else(|| {
                                ConnectionControlError::Internal("committed disconnect has no response".to_owned())
                            })?;
                            return decode_disconnect_response(&bytes, &resource);
                        }
                        DisconnectClaim {
                            key: key.clone(),
                            claim: record.claim,
                            revision: record.revision,
                        }
                    }
                }
            }
        };

        if observed_revision != expected_revision {
            return Err(ConnectionControlError::RevisionConflict);
        }
        let lifecycle = connection
            .lifecycle
            .as_known()
            .ok_or_else(|| ConnectionControlError::Internal("connection has an unknown lifecycle".to_owned()))?;
        let command = disconnect_command(lifecycle, &parent, &connection_id)?;
        let committed_revision = if let Some(command) = command {
            let recovery_command = command.clone();
            match self
                .store
                .update_connection_with_command_id(command_id, command, expected_revision)
                .await
            {
                Ok(revision) => revision,
                Err(error) => {
                    if let Some(revision) = self
                        .store
                        .recover_connection_command(
                            &parent,
                            &connection_id.value,
                            command_id,
                            &recovery_command,
                            expected_revision,
                        )
                        .await?
                    {
                        revision
                    } else {
                        self.mark_disconnect_outcome_unknown(&claim).await;
                        let latest = self
                            .store
                            .load_connection(&parent, &connection_id.value)
                            .await
                            .map_err(|load_error| ConnectionControlError::Unavailable(load_error.to_string()))?;
                        if latest.is_some_and(|(_, revision)| revision != expected_revision) {
                            return Err(ConnectionControlError::RevisionConflict);
                        }
                        return Err(ConnectionControlError::Unavailable(error.to_string()));
                    }
                }
            }
        } else {
            observed_revision
        };
        if committed_revision == 0 {
            return Err(ConnectionControlError::Internal(
                "disconnect committed at an invalid revision".to_owned(),
            ));
        }
        self.finish_disconnect(claim, &resource, &parent, &connection_id, committed_revision)
            .await
    }

    async fn finish_disconnect(
        &self,
        claim: DisconnectClaim,
        resource: &types::ConnectionResourceName,
        parent: &types::ProjectResourceParent,
        connection_id: &types::ConnectionId,
        committed_revision: u64,
    ) -> Result<control_v1::DisconnectResponse, ConnectionControlError> {
        let DisconnectClaim {
            ref key,
            claim,
            revision: claim_revision,
        } = claim;
        let (final_connection, final_revision) = self
            .store
            .load_connection(parent, &connection_id.value)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
            .ok_or_else(|| ConnectionControlError::Internal("disconnected connection vanished".to_owned()))?;
        if final_revision < committed_revision
            || final_connection.id.as_option() != Some(connection_id)
            || final_connection.resource_parent.as_option() != Some(parent)
        {
            return Err(ConnectionControlError::Internal(
                "disconnected connection changed identity".to_owned(),
            ));
        }
        let status = connection_status(&final_connection, final_revision, self.clock.now_seconds())?;
        let accepted_at = claim
            .response
            .as_deref()
            .and_then(|bytes| control_v1::ControlRequestRecord::decode_from_slice(bytes).ok())
            .and_then(|receipt| receipt.accepted_at.into_option())
            .unwrap_or_else(|| timestamp(self.clock.now_seconds()));
        let receipt = control_v1::ControlRequestRecord {
            request_id: control_v1::ControlRequestId {
                value: key.request_id.clone(),
            }
            .into(),
            action: control_v1::ControlAction::Disconnect.into(),
            phase: control_v1::ControlRequestPhase::Committed.into(),
            connection: resource.clone().into(),
            authorization_attempt: Default::default(),
            accepted_at: accepted_at.into(),
            failure: Default::default(),
            resource_parent: parent.clone().into(),
        };
        let response = control_v1::DisconnectResponse {
            receipt: receipt.into(),
            status: status.into(),
        };
        let mut committed = claim;
        committed.phase = AdminMutationPhase::Committed;
        committed.response = Some(response.encode_to_vec());
        let mut revision = claim_revision;
        for _ in 0..4 {
            if self
                .requests
                .compare_and_swap(key, revision, &committed)
                .await
                .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
            {
                return Ok(response);
            }
            let current = self
                .requests
                .load(key)
                .await
                .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
                .ok_or_else(|| ConnectionControlError::Unavailable("disconnect claim disappeared".to_owned()))?;
            if current.claim.phase == AdminMutationPhase::Committed {
                let bytes = current.claim.response.ok_or_else(|| {
                    ConnectionControlError::Internal("committed disconnect has no response".to_owned())
                })?;
                return decode_disconnect_response(&bytes, resource);
            }
            if !claim_matches(
                &current.claim,
                key,
                &committed.target,
                committed.intent_digest,
                command_id_for(key, &key.request_id)?,
            ) {
                return Err(ConnectionControlError::IdempotencyConflict);
            }
            revision = current.revision;
        }
        Err(ConnectionControlError::Unavailable(
            "disconnect receipt compare-and-swap did not settle".to_owned(),
        ))
    }

    async fn mark_disconnect_outcome_unknown(&self, claim: &DisconnectClaim) {
        let mut unknown = claim.claim.clone();
        unknown.phase = AdminMutationPhase::OutcomeUnknown;
        let mut revision = claim.revision;
        for _ in 0..4 {
            match self.requests.compare_and_swap(&claim.key, revision, &unknown).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(_) => return,
            }
            let Ok(Some(current)) = self.requests.load(&claim.key).await else {
                return;
            };
            if current.claim.phase == AdminMutationPhase::Committed {
                return;
            }
            revision = current.revision;
        }
    }

    pub async fn get_authorization_status(
        &self,
        context: &AdminContext,
        request: control_v1::GetAuthorizationStatusRequest,
    ) -> Result<control_v1::GetAuthorizationStatusResponse, ConnectionControlError>
    where
        S: AuthorizationStatusStore,
    {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("resource is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("resource parent is required".to_owned()))?;
        let attempt_id = resource
            .attempt_id
            .as_option()
            .cloned()
            .filter(|id| !id.value.is_empty())
            .ok_or_else(|| ConnectionControlError::InvalidArgument("attempt id is required".to_owned()))?;
        self.authorizer
            .authorize_project(context, ConnectionAction::ReadStatus, &parent)?;
        let (state, revision) = self
            .store
            .load_authorization_attempt(&parent, &attempt_id.value)
            .await?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let attempt = state.present().ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if attempt.resource_parent.as_option() != Some(&parent) || attempt.attempt_id.as_option() != Some(&attempt_id) {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let owner = attempt
            .target
            .as_option()
            .and_then(|target| target.owner.as_option())
            .cloned()
            .ok_or_else(|| ConnectionControlError::Internal("attempt has no owner".to_owned()))?;
        let authority = ConnectionAuthority {
            resource_parent: parent,
            owner,
        };
        authority.require_project_owner()?;
        self.authorizer
            .authorize_owner(context, ConnectionAction::ReadStatus, &authority)?;
        let status = authorization_status(attempt, revision, timestamp(self.clock.now_seconds()))
            .ok_or_else(|| ConnectionControlError::Internal("attempt status is invalid".to_owned()))?;
        Ok(control_v1::GetAuthorizationStatusResponse { status: status.into() })
    }

    pub async fn list_connection_statuses(
        &self,
        context: &AdminContext,
        request: control_v1::ListConnectionStatusesRequest,
    ) -> Result<control_v1::ListConnectionStatusesResponse, ConnectionControlError>
    where
        S: ConnectionStatusListing,
    {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("parent is required".to_owned()))?;
        self.authorizer
            .authorize_project(context, ConnectionAction::ReadStatus, &parent)?;
        let cursor_key = self.page_cursor_key.as_ref().ok_or_else(|| {
            ConnectionControlError::Unavailable("connection status cursor is not configured".to_owned())
        })?;
        let page = request.page.as_option();
        let page_size = page.and_then(|page| page.page_size).unwrap_or(50);
        if !(1..=200).contains(&page_size) {
            return Err(ConnectionControlError::InvalidArgument(
                "page size must be between 1 and 200".to_owned(),
            ));
        }
        let filter = request.filter.as_option().cloned();
        validate_status_filter(filter.as_ref())?;
        let fingerprint = filter_fingerprint(filter.as_ref());
        let now = self.clock.now_seconds();
        let (position, expires_at) = match page.and_then(|page| page.page_token.as_deref()) {
            Some(token) => {
                let (position, expires_at) = cursor_key.open(
                    context,
                    &crate::admin::AdminParent::Connection(parent.clone()),
                    token,
                    now,
                )?;
                let position = position
                    .strip_prefix(&fingerprint)
                    .ok_or_else(|| ConnectionControlError::InvalidArgument("invalid page cursor".to_owned()))?;
                (Some(position.to_owned()), expires_at)
            }
            None => (None, now.saturating_add(600)),
        };
        let (connections, next) = self
            .store
            .list_connections(&parent, page_size, position.as_deref())
            .await?;
        let mut statuses = Vec::new();
        for (connection, revision) in connections {
            if connection.resource_parent.as_option() != Some(&parent) {
                return Err(ConnectionControlError::Internal(
                    "listed connection belongs to another parent".to_owned(),
                ));
            }
            let authority = match ConnectionAuthority::from_connection(&connection) {
                Ok(authority) => authority,
                Err(ConnectionControlError::OwnerKindNotEnabled) => continue,
                Err(error) => return Err(error),
            };
            match self
                .authorizer
                .authorize_owner(context, ConnectionAction::ReadStatus, &authority)
            {
                Ok(()) => {}
                Err(ConnectionControlError::PermissionDenied | ConnectionControlError::OwnerKindNotEnabled) => {
                    continue;
                }
                Err(error) => return Err(error),
            }
            let status = connection_status(&connection, revision, now)?;
            if status_matches_filter(&status, filter.as_ref()) {
                statuses.push(status);
            }
        }
        let next_page_token = next
            .map(|position| {
                cursor_key.seal(
                    context,
                    &crate::admin::AdminParent::Connection(parent.clone()),
                    &format!("{fingerprint}{position}"),
                    expires_at,
                )
            })
            .transpose()?;
        Ok(control_v1::ListConnectionStatusesResponse {
            parent: parent.into(),
            statuses,
            next_page_token,
            filter: filter.into(),
        })
    }

    pub async fn get_control_request(
        &self,
        context: &AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, ConnectionControlError> {
        let action = request
            .action
            .as_known()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("action is required".to_owned()))?;
        if matches!(
            action,
            control_v1::ControlAction::ProvisionStaticConnection | control_v1::ControlAction::ReplaceStaticCredential
        ) {
            let reader = self
                .static_receipts
                .as_ref()
                .ok_or(ConnectionControlError::UnsupportedMethod)?;
            return reader
                .get_static_control_receipt(context, request)
                .await
                .map_err(Into::into);
        }
        if action != control_v1::ControlAction::Disconnect {
            let consent = self.consent.as_ref().ok_or(ConnectionControlError::UnsupportedMethod)?;
            return consent.get_consent_receipt(context.clone(), request).await;
        }
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("parent is required".to_owned()))?;
        let request_id = request
            .request_id
            .as_option()
            .cloned()
            .filter(|id| !id.value.is_empty())
            .ok_or_else(|| ConnectionControlError::InvalidArgument("request_id is required".to_owned()))?;
        self.authorizer
            .authorize_project(context, ConnectionAction::ReadStatus, &parent)?;
        let key = mutation_key(context, &parent, &request_id.value);
        let record = self
            .requests
            .load(&key)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if record.claim.method != key.method
            || record.claim.parent != key.parent
            || record.claim.target.kind != AdminMutationTargetKind::Connection
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let connection_id = types::ConnectionId {
            value: record.claim.target.resource_id.clone(),
        };
        let (connection, _) = self.load_verified(&parent, &connection_id).await?;
        let authority = ConnectionAuthority::from_connection(&connection)?;
        self.authorizer
            .authorize_owner(context, ConnectionAction::ReadStatus, &authority)?;
        let receipt = match record.claim.phase {
            AdminMutationPhase::Committed => {
                let bytes = record.claim.response.ok_or_else(|| {
                    ConnectionControlError::Internal("committed disconnect has no response".to_owned())
                })?;
                control_v1::DisconnectResponse::decode_from_slice(&bytes)
                    .map_err(|error| ConnectionControlError::Internal(error.to_string()))?
                    .receipt
                    .into_option()
                    .ok_or_else(|| ConnectionControlError::Internal("stored disconnect has no receipt".to_owned()))?
            }
            AdminMutationPhase::Claimed | AdminMutationPhase::OutcomeUnknown => {
                let resource = types::ConnectionResourceName {
                    resource_parent: parent.clone().into(),
                    connection_id: types::ConnectionId {
                        value: record.claim.target.resource_id.clone(),
                    }
                    .into(),
                };
                let mut receipt = record
                    .claim
                    .response
                    .as_deref()
                    .and_then(|bytes| control_v1::ControlRequestRecord::decode_from_slice(bytes).ok())
                    .unwrap_or_else(|| {
                        accepted_receipt(&request_id.value, &resource, &parent, self.clock.now_seconds())
                    });
                receipt.phase = match record.claim.phase {
                    AdminMutationPhase::Claimed => control_v1::ControlRequestPhase::Accepted.into(),
                    AdminMutationPhase::OutcomeUnknown => control_v1::ControlRequestPhase::OutcomeUnknown.into(),
                    AdminMutationPhase::Committed => unreachable!(),
                };
                receipt
            }
        };
        if receipt.request_id.as_option() != Some(&request_id)
            || receipt.action.as_known() != Some(control_v1::ControlAction::Disconnect)
            || receipt.resource_parent.as_option() != Some(&parent)
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        Ok(control_v1::GetControlRequestResponse {
            receipt: receipt.into(),
        })
    }

    pub async fn start_connect(
        &self,
        context: &AdminContext,
        request: control_v1::StartConnectRequest,
    ) -> Result<control_v1::StartConnectResponse, ConnectionControlError> {
        self.consent
            .as_ref()
            .ok_or(ConnectionControlError::UnsupportedMethod)?
            .start_connect(context.clone(), request)
            .await
    }

    pub async fn reconnect(
        &self,
        context: &AdminContext,
        request: control_v1::ReconnectRequest,
    ) -> Result<control_v1::ReconnectResponse, ConnectionControlError> {
        self.consent
            .as_ref()
            .ok_or(ConnectionControlError::UnsupportedMethod)?
            .reconnect(context.clone(), request)
            .await
    }

    pub async fn cancel_connect(
        &self,
        context: &AdminContext,
        request: control_v1::CancelConnectRequest,
    ) -> Result<control_v1::CancelConnectResponse, ConnectionControlError> {
        self.consent
            .as_ref()
            .ok_or(ConnectionControlError::UnsupportedMethod)?
            .cancel_connect(context.clone(), request)
            .await
    }

    async fn load_authorized(
        &self,
        context: &AdminContext,
        action: ConnectionAction,
        parent: &types::ProjectResourceParent,
        connection_id: &types::ConnectionId,
    ) -> Result<(Connection, u64), ConnectionControlError> {
        let (connection, revision) = self.load_verified(parent, connection_id).await?;
        let authority = ConnectionAuthority::for_operation(&connection, context, action)?;
        self.authorizer.authorize_owner(context, action, &authority)?;
        Ok((connection, revision))
    }

    async fn load_verified(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &types::ConnectionId,
    ) -> Result<(Connection, u64), ConnectionControlError> {
        let (connection, revision) = self
            .store
            .load_connection(parent, &connection_id.value)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if connection.id.as_option() != Some(connection_id) || connection.resource_parent.as_option() != Some(parent) {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        if revision == 0 {
            return Err(ConnectionControlError::Internal(
                "connection stream has no revision".to_owned(),
            ));
        }
        Ok((connection, revision))
    }
}

/// Fold the authoritative Connection into the public status projection.
pub fn connection_status(
    connection: &Connection,
    stream_revision: u64,
    observed_at_seconds: i64,
) -> Result<control_v1::ConnectionStatus, ConnectionControlError> {
    if stream_revision == 0 {
        return Err(ConnectionControlError::Internal(
            "status requires a positive stream revision".to_owned(),
        ));
    }
    let resource_parent = connection
        .resource_parent
        .as_option()
        .cloned()
        .ok_or_else(|| ConnectionControlError::Internal("connection has no resource parent".to_owned()))?;
    let connection_id = connection
        .id
        .as_option()
        .cloned()
        .ok_or_else(|| ConnectionControlError::Internal("connection has no id".to_owned()))?;
    let connector_id = connection
        .connector_release_ref
        .as_option()
        .and_then(|release| release.resource_parent.as_option())
        .and_then(|parent| parent.connector_id.as_option())
        .cloned()
        .ok_or_else(|| ConnectionControlError::Internal("connection has no connector id".to_owned()))?;
    let lifecycle = connection
        .lifecycle
        .as_known()
        .ok_or_else(|| ConnectionControlError::Internal("connection has an unknown lifecycle".to_owned()))?;
    let authorization_generation = match lifecycle {
        connections_v1::ConnectionLifecycle::Pending | connections_v1::ConnectionLifecycle::Aborted => None,
        connections_v1::ConnectionLifecycle::Active
        | connections_v1::ConnectionLifecycle::Degraded
        | connections_v1::ConnectionLifecycle::ReconnectRequired
        | connections_v1::ConnectionLifecycle::Suspended
        | connections_v1::ConnectionLifecycle::Revoked => {
            let generation = connection
                .authorization
                .as_option()
                .map(|authorization| authorization.authorization_generation)
                .ok_or_else(|| {
                    ConnectionControlError::Internal("established connection has no authorization".to_owned())
                })?;
            if generation == 0 {
                return Err(ConnectionControlError::Internal(
                    "established connection has an invalid authorization generation".to_owned(),
                ));
            }
            Some(generation)
        }
        connections_v1::ConnectionLifecycle::Unspecified => {
            return Err(ConnectionControlError::Internal(
                "connection lifecycle is unspecified".to_owned(),
            ));
        }
    };

    let mut health_reasons: Vec<types::ConnectionHealthReason> = connection
        .health
        .iter()
        .filter_map(|observation| observation.reason.as_known())
        .filter(|reason| *reason != types::ConnectionHealthReason::Unspecified)
        .collect();
    health_reasons.sort_by_key(|reason| *reason as i32);
    health_reasons.dedup();

    let mut cleanup_obligations: Vec<types::CleanupObligationKind> = connection
        .cleanup_obligations
        .iter()
        .filter(|obligation| obligation.open)
        .filter_map(|obligation| obligation.obligation.as_option())
        .filter_map(|obligation| obligation.kind.as_known())
        .filter(|kind| *kind != types::CleanupObligationKind::Unspecified)
        .collect();
    cleanup_obligations.sort_by_key(|kind| *kind as i32);
    cleanup_obligations.dedup();

    Ok(control_v1::ConnectionStatus {
        resource: types::ConnectionResourceName {
            resource_parent: resource_parent.clone().into(),
            connection_id: connection_id.into(),
        }
        .into(),
        lifecycle: lifecycle.into(),
        authorization_generation,
        health_reasons: health_reasons.into_iter().map(Into::into).collect(),
        cleanup_obligations: cleanup_obligations.into_iter().map(Into::into).collect(),
        stream_revision,
        observed_at: timestamp(observed_at_seconds).into(),
        resource_parent: resource_parent.into(),
        connector_id: connector_id.into(),
    })
}

fn timestamp(seconds: i64) -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds,
        nanos: 0,
        ..Default::default()
    }
}

fn request_target(
    resource: &types::ConnectionResourceName,
) -> Result<(types::ProjectResourceParent, types::ConnectionId), ConnectionControlError> {
    let parent = resource
        .resource_parent
        .as_option()
        .cloned()
        .ok_or_else(|| ConnectionControlError::InvalidArgument("resource parent is required".to_owned()))?;
    if parent
        .project_id
        .as_option()
        .map(|id| id.value.is_empty())
        .unwrap_or(true)
    {
        return Err(ConnectionControlError::InvalidArgument(
            "project id is required".to_owned(),
        ));
    }
    let connection_id = resource
        .connection_id
        .as_option()
        .cloned()
        .ok_or_else(|| ConnectionControlError::InvalidArgument("connection id is required".to_owned()))?;
    if connection_id.value.is_empty() {
        return Err(ConnectionControlError::InvalidArgument(
            "connection id is required".to_owned(),
        ));
    }
    Ok((parent, connection_id))
}

struct DisconnectClaim {
    key: AdminMutationKey,
    claim: AdminMutationClaim,
    revision: u64,
}

fn project_id(parent: &types::ProjectResourceParent) -> String {
    parent
        .project_id
        .as_option()
        .map(|id| id.value.clone())
        .unwrap_or_default()
}

fn mutation_key(context: &AdminContext, parent: &types::ProjectResourceParent, request_id: &str) -> AdminMutationKey {
    let namespace = match &context.namespace {
        AdminNamespace::Platform => "platform".to_owned(),
        AdminNamespace::Tenant(tenant) => format!("tenant:{tenant}"),
    };
    AdminMutationKey {
        owner: namespace,
        principal: context.principal.clone(),
        method: "Disconnect".to_owned(),
        parent: project_id(parent),
        request_id: request_id.to_owned(),
    }
}

fn command_id_for(key: &AdminMutationKey, request_id: &str) -> Result<CommandId, ConnectionControlError> {
    let request = CommandId::from_str(request_id)
        .map_err(|_| ConnectionControlError::InvalidArgument("request_id must be a UUID".to_owned()))?;
    Ok(CommandId::derive(&request.as_uuid(), key.storage_key().as_bytes()))
}

fn claim_matches(
    claim: &AdminMutationClaim,
    key: &AdminMutationKey,
    target: &AdminMutationTarget,
    digest: [u8; 32],
    command_id: CommandId,
) -> bool {
    claim.method == key.method
        && claim.parent == key.parent
        && claim.target == *target
        && claim.intent_digest == digest
        && claim.command_id == command_id.to_string()
}

fn accepted_receipt(
    request_id: &str,
    resource: &types::ConnectionResourceName,
    parent: &types::ProjectResourceParent,
    now: i64,
) -> control_v1::ControlRequestRecord {
    control_v1::ControlRequestRecord {
        request_id: control_v1::ControlRequestId {
            value: request_id.to_owned(),
        }
        .into(),
        action: control_v1::ControlAction::Disconnect.into(),
        phase: control_v1::ControlRequestPhase::Accepted.into(),
        connection: resource.clone().into(),
        authorization_attempt: Default::default(),
        accepted_at: timestamp(now).into(),
        failure: Default::default(),
        resource_parent: parent.clone().into(),
    }
}

fn disconnect_command(
    lifecycle: connections_v1::ConnectionLifecycle,
    parent: &types::ProjectResourceParent,
    connection_id: &types::ConnectionId,
) -> Result<Option<UpdateConnection>, ConnectionControlError> {
    Ok(match lifecycle {
        connections_v1::ConnectionLifecycle::Pending => Some(
            UpdateConnection::try_from(connections_v1::AbortConnection {
                connection_id: connection_id.clone().into(),
                reason: connections_v1::AbortReason::AuthorizationUncompleted.into(),
                resource_parent: parent.clone().into(),
            })
            .map_err(|error| ConnectionControlError::Internal(error.to_string()))?,
        ),
        connections_v1::ConnectionLifecycle::Active
        | connections_v1::ConnectionLifecycle::Degraded
        | connections_v1::ConnectionLifecycle::ReconnectRequired
        | connections_v1::ConnectionLifecycle::Suspended => Some(
            UpdateConnection::try_from(connections_v1::RevokeConnection {
                connection_id: connection_id.clone().into(),
                trigger: connections_v1::RevocationTrigger::Disconnect.into(),
                resource_parent: parent.clone().into(),
            })
            .map_err(|error| ConnectionControlError::Internal(error.to_string()))?,
        ),
        connections_v1::ConnectionLifecycle::Revoked | connections_v1::ConnectionLifecycle::Aborted => None,
        connections_v1::ConnectionLifecycle::Unspecified => {
            return Err(ConnectionControlError::Internal(
                "connection lifecycle is unspecified".to_owned(),
            ));
        }
    })
}

fn disconnect_recovery_command(
    connection: &Connection,
    parent: &types::ProjectResourceParent,
    connection_id: &types::ConnectionId,
) -> Result<Option<UpdateConnection>, ConnectionControlError> {
    let lifecycle = connection
        .lifecycle
        .as_known()
        .ok_or_else(|| ConnectionControlError::Internal("connection has an unknown lifecycle".to_owned()))?;
    Ok(match lifecycle {
        connections_v1::ConnectionLifecycle::Revoked => Some(
            UpdateConnection::try_from(connections_v1::RevokeConnection {
                connection_id: connection_id.clone().into(),
                trigger: connections_v1::RevocationTrigger::Disconnect.into(),
                resource_parent: parent.clone().into(),
            })
            .map_err(|error| ConnectionControlError::Internal(error.to_string()))?,
        ),
        connections_v1::ConnectionLifecycle::Aborted => Some(
            UpdateConnection::try_from(connections_v1::AbortConnection {
                connection_id: connection_id.clone().into(),
                reason: connections_v1::AbortReason::AuthorizationUncompleted.into(),
                resource_parent: parent.clone().into(),
            })
            .map_err(|error| ConnectionControlError::Internal(error.to_string()))?,
        ),
        _ => disconnect_command(lifecycle, parent, connection_id)?,
    })
}

fn validate_status_filter(filter: Option<&control_v1::ConnectionStatusFilter>) -> Result<(), ConnectionControlError> {
    let Some(filter) = filter else {
        return Ok(());
    };
    if filter.lifecycles.iter().any(|lifecycle| {
        lifecycle.as_known().is_none() || lifecycle.as_known() == Some(connections_v1::ConnectionLifecycle::Unspecified)
    }) {
        return Err(ConnectionControlError::InvalidArgument(
            "lifecycle filter is invalid".to_owned(),
        ));
    }
    if filter
        .connector_id
        .as_option()
        .is_some_and(|connector| connector.value.is_empty())
    {
        return Err(ConnectionControlError::InvalidArgument(
            "connector filter is invalid".to_owned(),
        ));
    }
    Ok(())
}

fn filter_fingerprint(filter: Option<&control_v1::ConnectionStatusFilter>) -> String {
    let mut digest = Sha256::new();
    digest.update(b"connector.connection-status.filter.v1");
    if let Some(filter) = filter {
        digest.update(filter.encode_to_vec());
    }
    format!("v1:{}:", hex::encode(digest.finalize()))
}

fn status_matches_filter(
    status: &control_v1::ConnectionStatus,
    filter: Option<&control_v1::ConnectionStatusFilter>,
) -> bool {
    let Some(filter) = filter else {
        return true;
    };
    let lifecycle_matches = filter.lifecycles.is_empty()
        || filter
            .lifecycles
            .iter()
            .filter_map(|lifecycle| lifecycle.as_known())
            .any(|lifecycle| status.lifecycle.as_known() == Some(lifecycle));
    let connector_matches = filter
        .connector_id
        .as_option()
        .is_none_or(|connector| status.connector_id.as_option() == Some(connector));
    lifecycle_matches && connector_matches
}

#[derive(serde::Serialize)]
struct DisconnectIntent {
    action: &'static str,
    #[serde(rename = "additionalScopes")]
    additional_scopes: Vec<String>,
    #[serde(rename = "expectedAuthorizationGeneration")]
    expected_authorization_generation: Option<String>,
    #[serde(rename = "expectedRevision")]
    expected_revision: String,
    #[serde(rename = "issuedAt")]
    issued_at: IntentTimestamp,
    owner: Option<String>,
    profile: &'static str,
    project: String,
    #[serde(rename = "requestId")]
    request_id: String,
    resource: String,
    target: Option<String>,
}

#[derive(serde::Serialize)]
struct IntentTimestamp {
    nanos: String,
    seconds: String,
}

fn disconnect_intent(
    parent: &types::ProjectResourceParent,
    connection_id: &types::ConnectionId,
    request_id: &str,
    issued_at: &buffa_types::google::protobuf::Timestamp,
    expected_revision: u64,
) -> DisconnectIntent {
    let project = parent
        .project_id
        .as_option()
        .map(|id| id.value.clone())
        .unwrap_or_default();
    DisconnectIntent {
        action: "CONTROL_ACTION_DISCONNECT",
        additional_scopes: Vec::new(),
        expected_authorization_generation: None,
        expected_revision: expected_revision.to_string(),
        issued_at: IntentTimestamp {
            nanos: issued_at.nanos.to_string(),
            seconds: issued_at.seconds.to_string(),
        },
        owner: None,
        profile: "connector-control-intent-v1",
        project: project.clone(),
        request_id: request_id.to_owned(),
        resource: format!(
            "projects/{}/connections/{}",
            encode_segment(&project),
            encode_segment(&connection_id.value)
        ),
        target: None,
    }
}

fn intent_digest(intent: &DisconnectIntent) -> Result<[u8; 32], ConnectionControlError> {
    let bytes = serde_json::to_vec(intent).map_err(|error| ConnectionControlError::Internal(error.to_string()))?;
    Ok(Sha256::digest(&bytes).into())
}

fn encode_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

fn check_issuance_window(
    now_seconds: i64,
    issued_at: &buffa_types::google::protobuf::Timestamp,
) -> Result<(), ConnectionControlError> {
    if issued_at.seconds <= 0 || !(0..1_000_000_000).contains(&issued_at.nanos) {
        return Err(ConnectionControlError::InvalidArgument(
            "invalid issuance timestamp".to_owned(),
        ));
    }
    if issued_at.seconds < now_seconds.saturating_sub(600) || issued_at.seconds > now_seconds.saturating_add(30) {
        return Err(ConnectionControlError::RequestExpired);
    }
    Ok(())
}

fn decode_disconnect_response(
    bytes: &[u8],
    resource: &types::ConnectionResourceName,
) -> Result<control_v1::DisconnectResponse, ConnectionControlError> {
    let response = control_v1::DisconnectResponse::decode_from_slice(bytes)
        .map_err(|error| ConnectionControlError::Internal(error.to_string()))?;
    let receipt = response
        .receipt
        .as_option()
        .ok_or_else(|| ConnectionControlError::Internal("stored disconnect has no receipt".to_owned()))?;
    let status = response
        .status
        .as_option()
        .ok_or_else(|| ConnectionControlError::Internal("stored disconnect has no status".to_owned()))?;
    let terminal = matches!(
        status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Revoked | connections_v1::ConnectionLifecycle::Aborted)
    );
    if receipt.action.to_i32() != control_v1::ControlAction::Disconnect as i32
        || receipt.phase.to_i32() != control_v1::ControlRequestPhase::Committed as i32
        || receipt.connection.as_option() != Some(resource)
        || status.resource.as_option() != Some(resource)
        || !terminal
    {
        return Err(ConnectionControlError::Internal(
            "stored disconnect receipt is inconsistent".to_owned(),
        ));
    }
    Ok(response)
}

#[cfg(test)]
mod tests;
