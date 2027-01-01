use control_v1::ControlFailureReason as Reason;

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr as _;
use std::sync::Arc;

use async_nats::jetstream::kv;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::CommandId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use super::decider::{AttemptTransition, AuthorizationAttemptState, BeginAuthorization, authorization_status};
use super::store::AttemptStore;

mod reconnect;
#[cfg(test)]
mod tests;
pub use reconnect::ResolvedReconnect;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConsentError {
    #[error("invalid consent request: {0}")]
    InvalidArgument(String),
    #[error("permission denied")]
    PermissionDenied,
    #[error("resource is not available")]
    ResourceNotAvailable,
    #[error("stream revision conflict")]
    RevisionConflict,
    #[error("idempotency conflict")]
    IdempotencyConflict,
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
    #[error("this owner kind is not enabled")]
    OwnerKindNotEnabled,
    #[error("the requested scope is not allowed")]
    ScopeNotAllowed,
    #[error("request is outside the issuance window")]
    RequestExpired,
    #[error("rate limited")]
    RateLimited,
    #[error("mutation outcome is unknown")]
    OutcomeUnknown,
    #[error("custody boundary is unavailable: {0}")]
    Custody(String),
    #[error("authorization boundary is unavailable: {0}")]
    AuthorizationUnavailable(String),
    #[error("storage unavailable: {0}")]
    Unavailable(String),
    #[error("internal consent failure: {0}")]
    Internal(String),
}

impl ConsentError {
    pub fn failure_reason(&self) -> control_v1::ControlFailureReason {
        match self {
            Self::InvalidArgument(_) => Reason::InvalidArgument,
            Self::PermissionDenied => Reason::PermissionDenied,
            Self::ResourceNotAvailable => Reason::ResourceNotAvailable,
            Self::RevisionConflict => Reason::RevisionConflict,
            Self::IdempotencyConflict => Reason::IdempotencyConflict,
            Self::AttemptInProgress => Reason::AttemptInProgress,
            Self::NotCancellable => Reason::NotCancellable,
            Self::TerminalConnection => Reason::TerminalConnection,
            Self::UnsupportedMethod => Reason::UnsupportedMethod,
            Self::ProviderUnavailable => Reason::ProviderUnavailable,
            Self::ProviderRejected => Reason::ProviderRejected,
            Self::AccountAlreadyConnected => Reason::AccountAlreadyConnected,
            Self::AccountMismatch => Reason::AccountMismatch,
            Self::AuthorizationFailed | Self::AuthorizationUnavailable(_) => Reason::AuthorizationFailed,
            Self::AuthorizationExpired => Reason::AuthorizationExpired,
            Self::OwnerKindNotEnabled => Reason::OwnerKindNotEnabled,
            Self::ScopeNotAllowed => Reason::ScopeNotAllowed,
            Self::RequestExpired => Reason::RequestExpired,
            Self::RateLimited => Reason::RateLimited,
            Self::OutcomeUnknown => Reason::OutcomeUnknown,
            Self::Custody(_) | Self::Unavailable(_) | Self::Internal(_) => Reason::Unavailable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentContext {
    pub tenant: String,
    pub principal: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ConsentAction {
    StartConnect,
    Reconnect,
    CancelConnect,
}

impl ConsentAction {
    fn label(self) -> &'static str {
        match self {
            Self::StartConnect => "StartConnect",
            Self::Reconnect => "Reconnect",
            Self::CancelConnect => "CancelConnect",
        }
    }

    fn control_action(self) -> control_v1::ControlAction {
        match self {
            Self::StartConnect => control_v1::ControlAction::StartConnect,
            Self::Reconnect => control_v1::ControlAction::Reconnect,
            Self::CancelConnect => control_v1::ControlAction::CancelConnect,
        }
    }
}

pub trait ConsentAuthorizer {
    fn authorize(
        &self,
        context: &ConsentContext,
        action: ConsentAction,
        parent: &types::ProjectResourceParent,
        owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError>;
}

pub struct DenyAll;

impl ConsentAuthorizer for DenyAll {
    fn authorize(
        &self,
        _context: &ConsentContext,
        _action: ConsentAction,
        _parent: &types::ProjectResourceParent,
        _owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError> {
        Err(ConsentError::PermissionDenied)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserProof {
    pub state_nonce_id: attempts_v1::StateNonceId,
    pub state_signing_version: attempts_v1::StateSigningKeyVersion,
    pub browser_binding_digest: attempts_v1::BrowserBindingDigest,
    pub initiator_binding: attempts_v1::SessionInitiatorBinding,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedStartConnect {
    pub owner: types::ConnectionOwner,
    pub release: types::ConnectorReleaseRef,
    pub app: types::ProviderAppRef,
    pub authority: attempts_v1::RequestedAuthority,
    pub redirect_uri: attempts_v1::RedirectUri,
    pub expected_issuer: types::Issuer,
    pub response_issuer_required: bool,
    pub discovery: Option<attempts_v1::DiscoveryPin>,
    pub resource: Option<types::CanonicalResourceUri>,
    pub own_grant: Option<attempts_v1::OwnGrantAuthorization>,
    pub browser: BrowserProof,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ConsentMutationKey {
    pub tenant: String,
    pub principal: String,
    pub action: ConsentAction,
    pub parent: String,
    pub request_id: String,
}

impl ConsentMutationKey {
    pub fn new(
        context: &ConsentContext,
        action: ConsentAction,
        parent: &types::ProjectResourceParent,
        request_id: &str,
    ) -> Self {
        Self {
            tenant: context.tenant.clone(),
            principal: context.principal.clone(),
            action,
            parent: parent
                .project_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
            request_id: request_id.to_owned(),
        }
    }

    fn stable_id(&self, domain: &[u8]) -> String {
        let mut digest = Sha256::new();
        digest.update(domain);
        digest.update((self.storage_key().len() as u64).to_be_bytes());
        digest.update(self.storage_key().as_bytes());
        hex::encode(digest.finalize())
    }

    /// The browser initiator binding and the Decider must use the same attempt.
    pub fn attempt_id(&self) -> types::AuthorizationAttemptId {
        types::AuthorizationAttemptId {
            value: self.stable_id(b"connector.authorization_attempt.v1"),
        }
    }

    /// Only StartConnect allocates a connection. Reconnect preserves the existing id.
    pub fn new_connection_id(&self) -> Option<types::ConnectionId> {
        (self.action == ConsentAction::StartConnect).then(|| types::ConnectionId {
            value: self.stable_id(b"connector.connection.v1"),
        })
    }

    pub fn storage_key(&self) -> String {
        format!(
            "{}.{}.{}.{}.{}",
            hex::encode(&self.tenant),
            hex::encode(&self.principal),
            self.action.label(),
            hex::encode(&self.parent),
            hex::encode(&self.request_id)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConsentMutationPhase {
    Claimed,
    Committed,
    OutcomeUnknown,
    AttemptInProgress,
}

/// Durable preparation state for the PKCE capsule a reconnect opens before
/// its attempt stream exists. The slot is the authority: `Opening` means the
/// capsule may exist, while `Opened` records its exact reference for cleanup.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConsentCapsulePreparation {
    NotStarted,
    Opening { expires_at: i64 },
    Opened { capsule_ref: String, expires_at: i64 },
}

/// A durable cleanup obligation for a capsule whose attempt never reached
/// genesis. `capsule_ref` is absent when the open outcome is unproved and the
/// obligation is only satisfied by the capsule's expiry.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConsentCapsuleCleanup {
    pub capsule_ref: Option<String>,
    pub not_before: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConsentMutationClaim {
    pub action: ConsentAction,
    pub parent: String,
    pub target: String,
    pub intent_digest: [u8; 32],
    pub command_id: String,
    pub phase: ConsentMutationPhase,
    pub response: Option<Vec<u8>>,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub accepted_at: i64,
    #[serde(default)]
    pub capsule: Option<ConsentCapsulePreparation>,
    #[serde(default)]
    pub cleanup: Option<ConsentCapsuleCleanup>,
    /// A released connection reservation can be claimed by another reconnect.
    #[serde(default)]
    pub released: bool,
}

impl ConsentMutationClaim {
    #[allow(
        clippy::too_many_arguments,
        reason = "the mutation binding is one cohesive claim record"
    )]
    pub fn new(
        action: ConsentAction,
        parent: String,
        target: String,
        connection_id: Option<String>,
        intent_digest: [u8; 32],
        command_id: String,
        accepted_at: i64,
    ) -> Self {
        Self {
            action,
            parent,
            target,
            intent_digest,
            command_id,
            phase: ConsentMutationPhase::Claimed,
            response: None,
            connection_id,
            accepted_at,
            capsule: None,
            cleanup: None,
            released: false,
        }
    }

    pub fn matches(
        &self,
        action: ConsentAction,
        parent: &str,
        target: &str,
        intent_digest: [u8; 32],
        command_id: CommandId,
    ) -> bool {
        self.action == action
            && self.parent == parent
            && self.target == target
            && self.intent_digest == intent_digest
            && self.command_id == command_id.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentMutation {
    pub claim: ConsentMutationClaim,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentMutationCreate {
    Created(u64),
    AlreadyExists,
}

pub trait ConsentMutationStore {
    type Error: std::error::Error + Send + Sync + 'static;

    fn create(
        &self,
        key: &ConsentMutationKey,
        claim: &ConsentMutationClaim,
    ) -> impl Future<Output = Result<ConsentMutationCreate, Self::Error>> + Send;

    fn load(
        &self,
        key: &ConsentMutationKey,
    ) -> impl Future<Output = Result<Option<ConsentMutation>, Self::Error>> + Send;

    fn compare_and_swap(
        &self,
        key: &ConsentMutationKey,
        expected_revision: u64,
        claim: &ConsentMutationClaim,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

#[derive(Clone, Default)]
pub struct InMemoryConsentMutations {
    entries: Arc<std::sync::Mutex<HashMap<ConsentMutationKey, ConsentMutation>>>,
}

impl InMemoryConsentMutations {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ConsentMutationStore for InMemoryConsentMutations {
    type Error = std::convert::Infallible;

    async fn create(
        &self,
        key: &ConsentMutationKey,
        claim: &ConsentMutationClaim,
    ) -> Result<ConsentMutationCreate, Self::Error> {
        let mut entries = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.contains_key(key) {
            return Ok(ConsentMutationCreate::AlreadyExists);
        }
        entries.insert(
            key.clone(),
            ConsentMutation {
                claim: claim.clone(),
                revision: 1,
            },
        );
        Ok(ConsentMutationCreate::Created(1))
    }

    async fn load(&self, key: &ConsentMutationKey) -> Result<Option<ConsentMutation>, Self::Error> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned())
    }

    async fn compare_and_swap(
        &self,
        key: &ConsentMutationKey,
        expected_revision: u64,
        claim: &ConsentMutationClaim,
    ) -> Result<bool, Self::Error> {
        let mut entries = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(current) = entries.get_mut(key) else {
            return Ok(false);
        };
        if current.revision != expected_revision {
            return Ok(false);
        }
        current.claim = claim.clone();
        current.revision = current.revision.saturating_add(1);
        Ok(true)
    }
}

#[derive(Clone)]
pub struct KvConsentMutations {
    bucket: kv::Store,
}

impl KvConsentMutations {
    pub fn new(bucket: kv::Store) -> Self {
        Self { bucket }
    }

    fn key(key: &ConsentMutationKey) -> String {
        format!("consent-mutation.v1.{}", hex::encode(key.storage_key()))
    }
}

impl ConsentMutationStore for KvConsentMutations {
    type Error = ConsentError;

    async fn create(
        &self,
        key: &ConsentMutationKey,
        claim: &ConsentMutationClaim,
    ) -> Result<ConsentMutationCreate, Self::Error> {
        let value = serde_json::to_vec(claim).map_err(|error| ConsentError::Internal(error.to_string()))?;
        match self.bucket.create(Self::key(key), value.into()).await {
            Ok(revision) => Ok(ConsentMutationCreate::Created(revision)),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                Ok(ConsentMutationCreate::AlreadyExists)
            }
            Err(error) => Err(ConsentError::Unavailable(error.to_string())),
        }
    }

    async fn load(&self, key: &ConsentMutationKey) -> Result<Option<ConsentMutation>, Self::Error> {
        let Some(entry) = self
            .bucket
            .entry(Self::key(key))
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?
        else {
            return Ok(None);
        };
        let claim = serde_json::from_slice(&entry.value).map_err(|error| ConsentError::Internal(error.to_string()))?;
        Ok(Some(ConsentMutation {
            claim,
            revision: entry.revision,
        }))
    }

    async fn compare_and_swap(
        &self,
        key: &ConsentMutationKey,
        expected_revision: u64,
        claim: &ConsentMutationClaim,
    ) -> Result<bool, Self::Error> {
        let value = serde_json::to_vec(claim).map_err(|error| ConsentError::Internal(error.to_string()))?;
        match self
            .bucket
            .update(Self::key(key), value.into(), expected_revision)
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
            Err(error) => Err(ConsentError::Unavailable(error.to_string())),
        }
    }
}

pub trait ConsentCustody {
    type Error: std::error::Error + Send + Sync + 'static;

    fn open_capsule(
        &self,
        request: exchange_v1::OpenTransactionCapsuleRequest,
    ) -> impl Future<Output = Result<exchange_v1::TransactionCapsule, Self::Error>> + Send;
}

pub trait ConsentConnection {
    type Error: std::error::Error + Send + Sync + 'static;

    fn reserve_connection(
        &self,
        command_id: CommandId,
        command: connections_v1::ReserveConnection,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> impl Future<Output = Result<Option<(Connection, u64)>, Self::Error>> + Send;

    fn abort_connection(
        &self,
        command_id: CommandId,
        command: connections_v1::AbortConnection,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
}

pub trait ConsentStore: AttemptStore + ConsentConnection {}

impl<T> ConsentStore for T where T: AttemptStore + ConsentConnection {}

pub trait ConsentRedirect {
    type Error: std::error::Error + Send + Sync + 'static;

    fn redirect(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> impl Future<Output = Result<control_v1::BrowserAuthorizationRedirect, Self::Error>> + Send;
}

pub struct StartConnectPrerequisites {
    pub parent: types::ProjectResourceParent,
    pub connection_id: types::ConnectionId,
    pub attempt_id: types::AuthorizationAttemptId,
    pub reserve_connection: connections_v1::ReserveConnection,
    pub capsule_request: exchange_v1::OpenTransactionCapsuleRequest,
    target: attempts_v1::AuthorizationTarget,
    request: attempts_v1::AuthorizationRequest,
    callback: attempts_v1::CallbackBinding,
    expires_at: buffa_types::google::protobuf::Timestamp,
}

pub struct ReadyStartConnect {
    pub reserve_connection: connections_v1::ReserveConnection,
    pub begin: BeginAuthorization,
    pub connection: types::ConnectionResourceName,
    pub attempt: resources_v1::AuthorizationAttemptResourceName,
}

impl StartConnectPrerequisites {
    pub fn new(
        request: &control_v1::StartConnectRequest,
        resolved: ResolvedStartConnect,
        connection_id: types::ConnectionId,
        attempt_id: types::AuthorizationAttemptId,
        expires_at: buffa_types::google::protobuf::Timestamp,
    ) -> Result<Self, ConsentError> {
        Self::for_principal(request, resolved, connection_id, attempt_id, expires_at, None)
    }

    // Only the service can supply the principal, after authenticating and
    // authorizing this request. Unbound callers retain project-only OAuth.
    fn for_principal(
        request: &control_v1::StartConnectRequest,
        resolved: ResolvedStartConnect,
        connection_id: types::ConnectionId,
        attempt_id: types::AuthorizationAttemptId,
        expires_at: buffa_types::google::protobuf::Timestamp,
        principal: Option<&str>,
    ) -> Result<Self, ConsentError> {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("parent is required".to_owned()))?;
        let owner = request
            .owner
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("owner is required".to_owned()))?;
        let target = request
            .target
            .as_option()
            .ok_or_else(|| ConsentError::InvalidArgument("target is required".to_owned()))?;
        if owner != resolved.owner || target.connector_release.as_option() != Some(&resolved.release) {
            return Err(ConsentError::InvalidArgument(
                "resolved consent does not match the request".to_owned(),
            ));
        }
        if connection_id.value.is_empty() || attempt_id.value.is_empty() {
            return Err(ConsentError::InvalidArgument("stable ids are required".to_owned()));
        }
        if expires_at.seconds <= 0 || !(0..1_000_000_000).contains(&expires_at.nanos) {
            return Err(ConsentError::InvalidArgument("expiry is invalid".to_owned()));
        }
        validate_owner_enabled(&owner)?;
        let (method, optional_scopes) = match target.method.as_ref() {
            Some(control_v1::connect_target::Method::Oauth(options)) => ("oauth", &options.optional_scopes),
            Some(control_v1::connect_target::Method::Mcp(options)) => ("mcp", &options.optional_scopes),
            Some(control_v1::connect_target::Method::OwnGrantExchange(options)) => {
                ("own_grant_exchange", &options.optional_scopes)
            }
            None => return Err(ConsentError::InvalidArgument("method is required".to_owned())),
        };
        if method == "mcp" && resolved.resource.is_none() {
            return Err(ConsentError::UnsupportedMethod);
        }
        if method != "mcp" && resolved.resource.is_some() {
            return Err(ConsentError::InvalidArgument(
                "only MCP consent carries a protected resource".to_owned(),
            ));
        }
        if method == "own_grant_exchange" && resolved.own_grant.is_none() {
            return Err(ConsentError::UnsupportedMethod);
        }
        if method == "own_grant_exchange" && !matches!(&owner.owner, Some(types::connection_owner::Owner::Person(_))) {
            return Err(ConsentError::OwnerKindNotEnabled);
        }
        if let Some(types::connection_owner::Owner::Person(person)) = owner.owner.as_ref() {
            match method {
                "own_grant_exchange" => {}
                "oauth"
                    if principal.is_some_and(|principal| {
                        !principal.is_empty() && person.principal_id.as_option().is_some_and(|id| id.value == principal)
                    }) => {}
                _ => return Err(ConsentError::OwnerKindNotEnabled),
            }
        }
        if method != "own_grant_exchange" && resolved.own_grant.is_some() {
            return Err(ConsentError::InvalidArgument(
                "own-grant pins require the own-grant method".to_owned(),
            ));
        }
        let mut normalized = optional_scopes
            .iter()
            .map(|scope| scope.value.as_str())
            .collect::<Vec<_>>();
        normalized.sort_unstable();
        normalized.dedup();
        if normalized.len() != optional_scopes.len() {
            return Err(ConsentError::ScopeNotAllowed);
        }
        let mut resolved_optional = resolved
            .authority
            .optional_scopes
            .iter()
            .map(|scope| scope.value.as_str())
            .collect::<Vec<_>>();
        resolved_optional.sort_unstable();
        if normalized != resolved_optional {
            return Err(ConsentError::ScopeNotAllowed);
        }
        let target = attempts_v1::AuthorizationTarget {
            connection_id: connection_id.clone().into(),
            owner: owner.clone().into(),
            connector_release: resolved.release.into(),
            provider_app: resolved.app.into(),
            reconnect: None.into(),
            resource_parent: parent.clone().into(),
            own_grant: resolved.own_grant.into(),
        };
        let request = attempts_v1::AuthorizationRequest {
            authority: resolved.authority.into(),
            resource: resolved.resource.into(),
            redirect_uri: resolved.redirect_uri.into(),
            expected_issuer: resolved.expected_issuer.into(),
            response_issuer_required: resolved.response_issuer_required,
            discovery: resolved.discovery.into(),
        };
        let callback = attempts_v1::CallbackBinding {
            state_nonce_id: resolved.browser.state_nonce_id.into(),
            state_signing_version: resolved.browser.state_signing_version.into(),
            browser_binding_digest: resolved.browser.browser_binding_digest.into(),
            initiator_binding: resolved.browser.initiator_binding.into(),
        };
        let reserve_connection = connections_v1::ReserveConnection {
            connection_id: connection_id.clone().into(),
            owner: owner.into(),
            connector_release_ref: target.connector_release.clone(),
            provider_app_ref: target.provider_app.clone(),
            resource_parent: parent.clone().into(),
        };
        let capsule_request = exchange_v1::OpenTransactionCapsuleRequest {
            attempt_ref: types::AuthorizationAttemptRef {
                attempt_id: attempt_id.clone().into(),
                resource_parent: parent.clone().into(),
            }
            .into(),
            expires_at: expires_at.clone().into(),
        };
        Ok(Self {
            parent,
            connection_id,
            attempt_id,
            reserve_connection,
            capsule_request,
            target,
            request,
            callback,
            expires_at,
        })
    }

    pub fn with_capsule(
        self,
        capsule_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef,
    ) -> Result<ReadyStartConnect, ConsentError> {
        if capsule_ref.id.len() != 43 {
            return Err(ConsentError::Custody("invalid capsule reference".to_owned()));
        }
        let begin = BeginAuthorization::try_from(attempts_v1::BeginAuthorization {
            attempt_id: self.attempt_id.clone().into(),
            target: self.target.into(),
            request: self.request.into(),
            callback: self.callback.into(),
            capsule_ref: capsule_ref.into(),
            expires_at: self.expires_at.into(),
            resource_parent: self.parent.clone().into(),
        })
        .map_err(|error| ConsentError::InvalidArgument(error.to_string()))?;
        let connection = types::ConnectionResourceName {
            resource_parent: self.parent.clone().into(),
            connection_id: self.connection_id.into(),
        };
        let attempt = resources_v1::AuthorizationAttemptResourceName {
            resource_parent: self.parent.into(),
            attempt_id: self.attempt_id.into(),
        };
        Ok(ReadyStartConnect {
            reserve_connection: self.reserve_connection,
            begin,
            connection,
            attempt,
        })
    }
}

fn validate_owner_enabled(owner: &types::ConnectionOwner) -> Result<(), ConsentError> {
    match owner.owner.as_ref() {
        Some(types::connection_owner::Owner::Project(_)) => Ok(()),
        Some(types::connection_owner::Owner::Person(_)) => Ok(()),
        Some(types::connection_owner::Owner::Workspace(_)) => Err(ConsentError::OwnerKindNotEnabled),
        None => Err(ConsentError::InvalidArgument("owner is required".to_owned())),
    }
}

pub struct CancelConnectPrerequisites {
    pub cancel: AttemptTransition,
    pub abort: Option<(connections_v1::AbortConnection, u64)>,
}

impl CancelConnectPrerequisites {
    pub fn new(
        request: &control_v1::CancelConnectRequest,
        state: &AuthorizationAttemptState,
        stream_revision: u64,
        connection: Option<(&Connection, u64)>,
    ) -> Result<Self, ConsentError> {
        let resource = request
            .resource
            .as_option()
            .ok_or_else(|| ConsentError::InvalidArgument("attempt resource is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("attempt parent is required".to_owned()))?;
        let attempt_id = resource
            .attempt_id
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("attempt id is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .ok_or_else(|| ConsentError::InvalidArgument("mutation is required".to_owned()))?;
        let expected_revision = mutation
            .expected_revision
            .ok_or_else(|| ConsentError::InvalidArgument("expected revision is required".to_owned()))?;
        if expected_revision != stream_revision {
            return Err(ConsentError::RevisionConflict);
        }
        let attempt = state.present().ok_or(ConsentError::ResourceNotAvailable)?;
        if attempt.resource_parent.as_option() != Some(&parent) || attempt.attempt_id.as_option() != Some(&attempt_id) {
            return Err(ConsentError::ResourceNotAvailable);
        }
        let phase = attempt
            .phase
            .as_known()
            .ok_or_else(|| ConsentError::Internal("attempt phase is invalid".to_owned()))?;
        if phase == attempts_v1::AuthorizationAttemptPhase::Cancelled {
            return Ok(Self {
                cancel: AttemptTransition::try_from(attempts_v1::CancelAuthorization {
                    attempt_id: attempt_id.into(),
                    resource_parent: parent.into(),
                })
                .map_err(|error| ConsentError::InvalidArgument(error.to_string()))?,
                abort: None,
            });
        }
        if !matches!(
            phase,
            attempts_v1::AuthorizationAttemptPhase::AwaitingConsent
                | attempts_v1::AuthorizationAttemptPhase::CallbackClaimed
        ) {
            return Err(ConsentError::NotCancellable);
        }
        let target = attempt
            .target
            .as_option()
            .ok_or_else(|| ConsentError::Internal("attempt target is missing".to_owned()))?;
        let abort = if target.reconnect.as_option().is_none() {
            match connection {
                Some((connection, revision))
                    if connection.lifecycle.as_known() == Some(connections_v1::ConnectionLifecycle::Pending) =>
                {
                    if connection.id != target.connection_id
                        || connection.owner != target.owner
                        || connection.resource_parent != target.resource_parent
                        || connection.connector_release_ref != target.connector_release
                        || connection.provider_app_ref != target.provider_app
                    {
                        return Err(ConsentError::ResourceNotAvailable);
                    }
                    Some((
                        connections_v1::AbortConnection {
                            connection_id: target.connection_id.clone(),
                            reason: connections_v1::AbortReason::AuthorizationUncompleted.into(),
                            resource_parent: parent.clone().into(),
                        },
                        revision,
                    ))
                }
                _ => None,
            }
        } else {
            None
        };
        Ok(Self {
            cancel: AttemptTransition::try_from(attempts_v1::CancelAuthorization {
                attempt_id: attempt_id.into(),
                resource_parent: parent.into(),
            })
            .map_err(|error| ConsentError::InvalidArgument(error.to_string()))?,
            abort,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartConnectOutcome {
    pub consent: control_v1::ConsentStart,
    pub replay: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CancelConnectOutcome {
    pub response: control_v1::CancelConnectResponse,
    pub replay: bool,
}

pub struct ConsentService<S, C, M, A, R> {
    store: S,
    custody: C,
    mutations: M,
    authorizer: A,
    redirects: R,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl<S, C, M, A, R> ConsentService<S, C, M, A, R>
where
    S: ConsentStore,
    C: ConsentCustody,
    M: ConsentMutationStore,
    A: ConsentAuthorizer,
    R: ConsentRedirect,
{
    pub fn new(store: S, custody: C, mutations: M, authorizer: A, redirects: R) -> Self {
        Self {
            store,
            custody,
            mutations,
            authorizer,
            redirects,
            clock: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs() as i64)
                    .unwrap_or_default()
            }),
        }
    }

    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn mutation_parts(
        &self,
        mutation: &control_v1::ControlMutation,
    ) -> Result<(String, i64, Option<u64>), ConsentError> {
        let request_id = mutation
            .request_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ConsentError::InvalidArgument("request_id is required".to_owned()))?;
        let issued_at = mutation
            .issued_at
            .as_option()
            .ok_or_else(|| ConsentError::InvalidArgument("issued_at is required".to_owned()))?;
        if !(0..1_000_000_000).contains(&issued_at.nanos) {
            return Err(ConsentError::InvalidArgument("invalid issuance timestamp".to_owned()));
        }
        Ok((request_id, issued_at.seconds, mutation.expected_revision))
    }

    fn command_id(&self, key: &ConsentMutationKey, request_id: &str) -> Result<CommandId, ConsentError> {
        let request = CommandId::from_str(request_id)
            .map_err(|_| ConsentError::InvalidArgument("request_id must be a UUID".to_owned()))?;
        Ok(CommandId::derive(&request.as_uuid(), key.storage_key().as_bytes()))
    }

    fn intent_digest<T: serde::Serialize>(value: &T) -> Result<[u8; 32], ConsentError> {
        let value = serde_json::to_value(value).map_err(|error| ConsentError::Internal(error.to_string()))?;
        Ok(Sha256::digest(canonical_json(&value).as_bytes()).into())
    }

    fn check_issuance_window(&self, issued_at: i64) -> Result<(), ConsentError> {
        let now = self.now();
        if issued_at < now.saturating_sub(600) || issued_at > now.saturating_add(30) {
            return Err(ConsentError::RequestExpired);
        }
        Ok(())
    }

    fn claim_matches(
        claim: &ConsentMutationClaim,
        action: ConsentAction,
        parent: &str,
        target: &str,
        digest: [u8; 32],
        command_id: CommandId,
    ) -> bool {
        claim.action == action
            && claim.parent == parent
            && claim.target == target
            && claim.intent_digest == digest
            && claim.command_id == command_id.to_string()
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the mutation binding is one cohesive claim record"
    )]
    async fn begin_mutation(
        &self,
        key: &ConsentMutationKey,
        action: ConsentAction,
        parent: &str,
        target: &str,
        connection_id: &str,
        digest: [u8; 32],
        command_id: CommandId,
        issued_at: i64,
    ) -> Result<MutationGate, ConsentError> {
        if let Some(record) = self
            .mutations
            .load(key)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?
        {
            return self
                .resume_mutation(record, action, parent, target, digest, command_id)
                .await;
        }
        self.check_issuance_window(issued_at)?;
        let claim = ConsentMutationClaim::new(
            action,
            parent.to_owned(),
            target.to_owned(),
            Some(connection_id.to_owned()),
            digest,
            command_id.to_string(),
            self.now(),
        );
        match self
            .mutations
            .create(key, &claim)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?
        {
            ConsentMutationCreate::Created(revision) => Ok(MutationGate::Execute(Box::new(MutationPermit {
                key: key.clone(),
                claim,
                revision,
            }))),
            ConsentMutationCreate::AlreadyExists => {
                let record = self
                    .mutations
                    .load(key)
                    .await
                    .map_err(|error| ConsentError::Unavailable(error.to_string()))?
                    .ok_or_else(|| ConsentError::Unavailable("mutation claim disappeared".to_owned()))?;
                self.resume_mutation(record, action, parent, target, digest, command_id)
                    .await
            }
        }
    }

    async fn resume_mutation(
        &self,
        record: ConsentMutation,
        action: ConsentAction,
        parent: &str,
        target: &str,
        digest: [u8; 32],
        command_id: CommandId,
    ) -> Result<MutationGate, ConsentError> {
        if !Self::claim_matches(&record.claim, action, parent, target, digest, command_id) {
            return Err(ConsentError::IdempotencyConflict);
        }
        if record.claim.phase == ConsentMutationPhase::Committed {
            return record
                .claim
                .response
                .map(MutationGate::Replay)
                .ok_or_else(|| ConsentError::Internal("committed mutation has no response".to_owned()));
        }
        if record.claim.phase == ConsentMutationPhase::AttemptInProgress {
            return Err(ConsentError::AttemptInProgress);
        }
        let recovered = self
            .store
            .recover_attempt_command(
                &types::ProjectResourceParent {
                    project_id: ProjectId {
                        value: parent.to_owned(),
                    }
                    .into(),
                },
                target,
                command_id,
            )
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
        if let Some(revision) = recovered {
            return Ok(MutationGate::Recovered(revision));
        }
        Err(ConsentError::OutcomeUnknown)
    }

    async fn finish_mutation(&self, permit: MutationPermit, response: Vec<u8>) -> Result<(), ConsentError> {
        let mut settled = permit.claim.clone();
        settled.phase = ConsentMutationPhase::Committed;
        settled.response = Some(response);
        let mut revision = permit.revision;
        for _ in 0..4 {
            if self
                .mutations
                .compare_and_swap(&permit.key, revision, &settled)
                .await
                .map_err(|error| ConsentError::Unavailable(error.to_string()))?
            {
                return Ok(());
            }
            let current = self
                .mutations
                .load(&permit.key)
                .await
                .map_err(|error| ConsentError::Unavailable(error.to_string()))?
                .ok_or_else(|| ConsentError::Unavailable("mutation claim disappeared".to_owned()))?;
            if !Self::claim_matches(
                &current.claim,
                permit.claim.action,
                &permit.claim.parent,
                &permit.claim.target,
                permit.claim.intent_digest,
                CommandId::from_str(&permit.claim.command_id)
                    .map_err(|error| ConsentError::Internal(error.to_string()))?,
            ) {
                return Err(ConsentError::IdempotencyConflict);
            }
            if current.claim.phase == ConsentMutationPhase::Committed {
                return if current.claim.response == settled.response {
                    Ok(())
                } else {
                    Err(ConsentError::Internal(
                        "committed mutation response differs from the executed command".to_owned(),
                    ))
                };
            }
            revision = current.revision;
        }
        Err(ConsentError::Unavailable(
            "mutation receipt compare-and-swap did not settle".to_owned(),
        ))
    }

    async fn mark_outcome_unknown(&self, permit: &MutationPermit) {
        self.mark_unsettled(permit, ConsentMutationPhase::OutcomeUnknown).await;
    }

    async fn mark_unsettled(&self, permit: &MutationPermit, phase: ConsentMutationPhase) {
        let mut unknown = permit.claim.clone();
        unknown.phase = phase;
        let mut revision = permit.revision;
        for _ in 0..4 {
            match self.mutations.compare_and_swap(&permit.key, revision, &unknown).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(_) => return,
            }
            let Ok(Some(current)) = self.mutations.load(&permit.key).await else {
                return;
            };
            if current.claim.phase == ConsentMutationPhase::Committed {
                return;
            }
            revision = current.revision;
        }
    }

    pub async fn start_connect(
        &self,
        context: &ConsentContext,
        request: control_v1::StartConnectRequest,
        resolved: ResolvedStartConnect,
    ) -> Result<StartConnectOutcome, ConsentError> {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("parent is required".to_owned()))?;
        let owner = request
            .owner
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("owner is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("mutation is required".to_owned()))?;
        if mutation.expected_revision.is_some() {
            return Err(ConsentError::InvalidArgument("start requires a new attempt".to_owned()));
        }
        self.authorizer
            .authorize(context, ConsentAction::StartConnect, &parent, Some(&owner))?;
        let (request_id, issued_at, _) = self.mutation_parts(&mutation)?;
        let key = ConsentMutationKey::new(context, ConsentAction::StartConnect, &parent, &request_id);
        let command_id = self.command_id(&key, &request_id)?;
        let attempt_id = key.attempt_id();
        let connection_id = key.new_connection_id().ok_or(ConsentError::PermissionDenied)?;
        let digest = Self::intent_digest(&request)?;
        let expires_at = buffa_types::google::protobuf::Timestamp {
            seconds: self.now().saturating_add(600),
            nanos: 0,
            ..Default::default()
        };
        let prerequisites = StartConnectPrerequisites::for_principal(
            &request,
            resolved,
            connection_id.clone(),
            attempt_id.clone(),
            expires_at,
            Some(&context.principal),
        )?;
        let parent_key = key.parent.clone();
        let permit = match self
            .begin_mutation(
                &key,
                ConsentAction::StartConnect,
                &parent_key,
                &attempt_id.value,
                &connection_id.value,
                digest,
                command_id,
                issued_at,
            )
            .await?
        {
            MutationGate::Replay(response) => {
                let consent = control_v1::ConsentStart::decode_from_slice(&response)
                    .map_err(|error| ConsentError::Internal(error.to_string()))?;
                return Ok(StartConnectOutcome { consent, replay: true });
            }
            MutationGate::Recovered(revision) => {
                let (state, _) = self
                    .store
                    .load_attempt(&parent, &attempt_id.value)
                    .await
                    .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
                let attempt = state
                    .present()
                    .ok_or_else(|| ConsentError::Internal("recovered attempt is missing".to_owned()))?;
                let status = authorization_status(
                    attempt,
                    revision,
                    buffa_types::google::protobuf::Timestamp {
                        seconds: self.now(),
                        nanos: 0,
                        ..Default::default()
                    },
                )
                .ok_or_else(|| ConsentError::Internal("recovered attempt is invalid".to_owned()))?;
                let consent = self.consent_start(
                    ConsentAction::StartConnect,
                    &request_id,
                    &parent,
                    &connection_id,
                    &attempt_id,
                    status,
                );
                let response = consent.encode_to_vec();
                self.finish_mutation(
                    MutationPermit {
                        key,
                        claim: ConsentMutationClaim {
                            action: ConsentAction::StartConnect,
                            parent: parent_key,
                            target: attempt_id.value.clone(),
                            intent_digest: digest,
                            command_id: command_id.to_string(),
                            phase: ConsentMutationPhase::Claimed,
                            response: None,
                            connection_id: Some(connection_id.value.clone()),
                            accepted_at: self.now(),
                            capsule: None,
                            cleanup: None,
                            released: false,
                        },
                        revision: 0,
                    },
                    response,
                )
                .await?;
                return Ok(StartConnectOutcome { consent, replay: true });
            }
            MutationGate::Execute(permit) => permit,
        };

        let permit = *permit;
        let executed = async {
            let existing = self
                .store
                .load_connection(&parent, &connection_id.value)
                .await
                .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
            if let Some((connection, _)) = existing {
                if connection.id != prerequisites.reserve_connection.connection_id
                    || connection.owner != prerequisites.reserve_connection.owner
                    || connection.resource_parent != prerequisites.reserve_connection.resource_parent
                    || connection.connector_release_ref != prerequisites.reserve_connection.connector_release_ref
                    || connection.provider_app_ref != prerequisites.reserve_connection.provider_app_ref
                {
                    return Err(ConsentError::IdempotencyConflict);
                }
            } else {
                self.store
                    .reserve_connection(command_id, prerequisites.reserve_connection.clone())
                    .await
                    .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
            }

            let capsule = self
                .custody
                .open_capsule(prerequisites.capsule_request.clone())
                .await
                .map_err(|error| ConsentError::Custody(error.to_string()))?;
            let capsule_ref = capsule
                .capsule_ref
                .clone()
                .into_option()
                .ok_or_else(|| ConsentError::Custody("custody returned no capsule reference".to_owned()))?;
            let ready = prerequisites.with_capsule(capsule_ref)?;
            let revision = self
                .store
                .begin_attempt(command_id, ready.begin)
                .await
                .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
            let (state, _) = self
                .store
                .load_attempt(&parent, &attempt_id.value)
                .await
                .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
            let attempt = state
                .present()
                .ok_or_else(|| ConsentError::Internal("begun attempt is missing".to_owned()))?;
            let status = authorization_status(
                attempt,
                revision,
                buffa_types::google::protobuf::Timestamp {
                    seconds: self.now(),
                    nanos: 0,
                    ..Default::default()
                },
            )
            .ok_or_else(|| ConsentError::Internal("begun attempt is invalid".to_owned()))?;
            let redirect = self
                .redirects
                .redirect(attempt, &capsule)
                .await
                .map_err(|error| ConsentError::AuthorizationUnavailable(error.to_string()))?;
            let consent = self.consent_start(
                ConsentAction::StartConnect,
                &request_id,
                &parent,
                &connection_id,
                &attempt_id,
                status,
            );
            Ok::<_, ConsentError>((consent, redirect))
        }
        .await;
        let (mut consent, redirect) = match executed {
            Ok(value) => value,
            Err(error) => {
                self.mark_outcome_unknown(&permit).await;
                return Err(error);
            }
        };
        let stored = consent.encode_to_vec();
        self.finish_mutation(permit, stored).await?;
        consent.redirect = redirect.into();
        Ok(StartConnectOutcome { consent, replay: false })
    }

    fn consent_start(
        &self,
        action: ConsentAction,
        request_id: &str,
        parent: &types::ProjectResourceParent,
        connection_id: &types::ConnectionId,
        attempt_id: &types::AuthorizationAttemptId,
        status: control_v1::AuthorizationStatus,
    ) -> control_v1::ConsentStart {
        let receipt = control_v1::ControlRequestRecord {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            action: action.control_action().into(),
            phase: control_v1::ControlRequestPhase::Committed.into(),
            connection: types::ConnectionResourceName {
                resource_parent: parent.clone().into(),
                connection_id: connection_id.clone().into(),
            }
            .into(),
            authorization_attempt: Some(resources_v1::AuthorizationAttemptResourceName {
                resource_parent: parent.clone().into(),
                attempt_id: attempt_id.clone().into(),
            })
            .into(),
            accepted_at: buffa_types::google::protobuf::Timestamp {
                seconds: self.now(),
                nanos: 0,
                ..Default::default()
            }
            .into(),
            failure: Default::default(),
            resource_parent: parent.clone().into(),
        };
        control_v1::ConsentStart {
            receipt: receipt.into(),
            status: status.into(),
            redirect: Default::default(),
        }
    }

    pub async fn cancel_connect(
        &self,
        context: &ConsentContext,
        request: control_v1::CancelConnectRequest,
    ) -> Result<CancelConnectOutcome, ConsentError> {
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("attempt resource is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("attempt parent is required".to_owned()))?;
        let attempt_id = resource
            .attempt_id
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("attempt id is required".to_owned()))?;
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::InvalidArgument("mutation is required".to_owned()))?;
        if mutation.expected_revision.is_none() {
            return Err(ConsentError::InvalidArgument(
                "expected revision is required".to_owned(),
            ));
        }
        self.authorizer
            .authorize(context, ConsentAction::CancelConnect, &parent, None)?;
        let (request_id, issued_at, _) = self.mutation_parts(&mutation)?;
        let (state, revision) = self
            .store
            .load_attempt(&parent, &attempt_id.value)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
        let revision = revision.ok_or(ConsentError::ResourceNotAvailable)?;
        let attempt = state.present().ok_or(ConsentError::ResourceNotAvailable)?;
        if attempt.resource_parent.as_option() != Some(&parent) || attempt.attempt_id.as_option() != Some(&attempt_id) {
            return Err(ConsentError::ResourceNotAvailable);
        }
        let owner = attempt.target.as_option().and_then(|target| target.owner.as_option());
        self.authorizer
            .authorize(context, ConsentAction::CancelConnect, &parent, owner)?;
        let key = ConsentMutationKey::new(context, ConsentAction::CancelConnect, &parent, &request_id);
        let command_id = self.command_id(&key, &request_id)?;
        let digest = Self::intent_digest(&request)?;
        if let Some(record) = self
            .mutations
            .load(&key)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?
            && record.claim.phase == ConsentMutationPhase::Committed
        {
            let gate = self
                .resume_mutation(
                    record,
                    ConsentAction::CancelConnect,
                    &key.parent,
                    &attempt_id.value,
                    digest,
                    command_id,
                )
                .await?;
            if let MutationGate::Replay(response) = gate {
                let response = control_v1::CancelConnectResponse::decode_from_slice(&response)
                    .map_err(|error| ConsentError::Internal(error.to_string()))?;
                return Ok(CancelConnectOutcome { response, replay: true });
            }
        }
        let connection = self
            .store
            .load_connection(
                &parent,
                attempt
                    .target
                    .as_option()
                    .and_then(|target| target.connection_id.as_option())
                    .map(|id| id.value.as_str())
                    .unwrap_or_default(),
            )
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
        let prerequisites = CancelConnectPrerequisites::new(
            &request,
            &state,
            revision,
            connection
                .as_ref()
                .map(|(connection, revision)| (connection, *revision)),
        )?;
        let already_cancelled = state.phase() == Some(attempts_v1::AuthorizationAttemptPhase::Cancelled);
        let parent_key = key.parent.clone();
        let permit = match self
            .begin_mutation(
                &key,
                ConsentAction::CancelConnect,
                &parent_key,
                &attempt_id.value,
                attempt
                    .target
                    .as_option()
                    .and_then(|target| target.connection_id.as_option())
                    .map(|id| id.value.as_str())
                    .unwrap_or_default(),
                digest,
                command_id,
                issued_at,
            )
            .await?
        {
            MutationGate::Replay(response) => {
                let response = control_v1::CancelConnectResponse::decode_from_slice(&response)
                    .map_err(|error| ConsentError::Internal(error.to_string()))?;
                return Ok(CancelConnectOutcome { response, replay: true });
            }
            MutationGate::Recovered(_) => {
                let (state, revision) = self
                    .store
                    .load_attempt(&parent, &attempt_id.value)
                    .await
                    .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
                let revision = revision.ok_or(ConsentError::ResourceNotAvailable)?;
                let response = self.cancel_response(&request_id, &parent, &attempt_id, &state, revision)?;
                let bytes = response.encode_to_vec();
                self.finish_mutation(
                    MutationPermit {
                        key,
                        claim: ConsentMutationClaim {
                            action: ConsentAction::CancelConnect,
                            parent: parent_key,
                            target: attempt_id.value.clone(),
                            intent_digest: digest,
                            command_id: command_id.to_string(),
                            phase: ConsentMutationPhase::Claimed,
                            response: None,
                            connection_id: attempt
                                .target
                                .as_option()
                                .and_then(|target| target.connection_id.as_option())
                                .map(|id| id.value.clone()),
                            accepted_at: self.now(),
                            capsule: None,
                            cleanup: None,
                            released: false,
                        },
                        revision: 0,
                    },
                    bytes,
                )
                .await?;
                return Ok(CancelConnectOutcome { response, replay: true });
            }
            MutationGate::Execute(permit) => permit,
        };
        let revision = if already_cancelled {
            revision
        } else {
            match self
                .store
                .transition_attempt(command_id, prerequisites.cancel.clone(), revision)
                .await
            {
                Ok(revision) => revision,
                Err(error) => {
                    self.mark_outcome_unknown(&permit).await;
                    return Err(ConsentError::Unavailable(error.to_string()));
                }
            }
        };
        if let Some((abort, connection_revision)) = prerequisites.abort
            && let Err(error) = self
                .store
                .abort_connection(command_id, abort, connection_revision)
                .await
        {
            self.mark_outcome_unknown(&permit).await;
            return Err(ConsentError::Unavailable(error.to_string()));
        }
        let (state, _) = self
            .store
            .load_attempt(&parent, &attempt_id.value)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
        let response = self.cancel_response(&request_id, &parent, &attempt_id, &state, revision)?;
        let bytes = response.encode_to_vec();
        self.finish_mutation(*permit, bytes).await?;
        Ok(CancelConnectOutcome {
            response,
            replay: false,
        })
    }

    fn cancel_response(
        &self,
        request_id: &str,
        parent: &types::ProjectResourceParent,
        attempt_id: &types::AuthorizationAttemptId,
        state: &AuthorizationAttemptState,
        revision: u64,
    ) -> Result<control_v1::CancelConnectResponse, ConsentError> {
        let attempt = state
            .present()
            .ok_or_else(|| ConsentError::Internal("cancelled attempt is missing".to_owned()))?;
        let target = attempt
            .target
            .as_option()
            .ok_or_else(|| ConsentError::Internal("cancelled attempt target is missing".to_owned()))?;
        let connection_id = target
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| ConsentError::Internal("cancelled attempt connection is missing".to_owned()))?;
        let status = authorization_status(
            attempt,
            revision,
            buffa_types::google::protobuf::Timestamp {
                seconds: self.now(),
                nanos: 0,
                ..Default::default()
            },
        )
        .ok_or_else(|| ConsentError::Internal("cancelled attempt is invalid".to_owned()))?;
        let receipt = control_v1::ControlRequestRecord {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            action: control_v1::ControlAction::CancelConnect.into(),
            phase: control_v1::ControlRequestPhase::Committed.into(),
            connection: types::ConnectionResourceName {
                resource_parent: parent.clone().into(),
                connection_id: connection_id.into(),
            }
            .into(),
            authorization_attempt: Some(resources_v1::AuthorizationAttemptResourceName {
                resource_parent: parent.clone().into(),
                attempt_id: attempt_id.clone().into(),
            })
            .into(),
            accepted_at: buffa_types::google::protobuf::Timestamp {
                seconds: self.now(),
                nanos: 0,
                ..Default::default()
            }
            .into(),
            failure: Default::default(),
            resource_parent: parent.clone().into(),
        };
        Ok(control_v1::CancelConnectResponse {
            receipt: receipt.into(),
            status: status.into(),
        })
    }
}

struct MutationPermit {
    key: ConsentMutationKey,
    claim: ConsentMutationClaim,
    revision: u64,
}

enum MutationGate {
    Execute(Box<MutationPermit>),
    Replay(Vec<u8>),
    Recovered(u64),
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_owned(),
        serde_json::Value::Bool(value) => value.to_string(),
        serde_json::Value::Number(value) => value.to_string(),
        serde_json::Value::String(value) => serde_json::to_string(value).unwrap_or_default(),
        serde_json::Value::Array(values) => {
            let values = values.iter().map(canonical_json).collect::<Vec<_>>().join(",");
            format!("[{values}]")
        }
        serde_json::Value::Object(values) => {
            let sorted = values.iter().collect::<BTreeMap<_, _>>();
            let values = sorted
                .into_iter()
                .map(|(key, value)| {
                    let key = serde_json::to_string(key).unwrap_or_default();
                    format!("{key}:{}", canonical_json(value))
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{values}}}")
        }
    }
}
