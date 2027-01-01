//! Post-exchange orchestration for interactive OAuth (ADR#0094 Decisions 5 and
//! 6, ADR#0095 Decision 12).
//!
//! The callback slice ends with `CallbackOutcome::ExchangeStaged`. This module
//! continues from that durable point: it composes the staged custody receipt
//! with the release-reviewed identity probe, captures granted authority on the
//! attempt, holds and binds the durable provider-account claim, protects the
//! staged bundle, activates or reconnects the Connection at its observed
//! revision, promotes the bundle, and completes the attempt.
//!
//! Every step is idempotent and derived from the attempt, claim, connection and
//! staged streams, so a caller can retry or recover after a crash without
//! replaying a provider effect. The identity probe, stage custody and release
//! reads are ports because their production endpoints are owned elsewhere.
//! Missing endpoints fail closed before any durable write.

use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;

use buffa::{Enumeration as _, Message as _};
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::CommandId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::account_claims::v1alpha1 as claims_v1;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as attempt_state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1 as credentials_v1;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use super::decider::{AttemptTransition, AuthorizationAttemptCommandError, AuthorizationAttemptState};
use super::store::{AttemptStore as _, AuthorizationAttemptStore, AuthorizationAttemptStoreError};
use crate::connections::UpdateConnection;
use crate::consent_runtime::ConsentRuntime;
use crate::provider_account_claims::{
    BindProviderAccount, HoldProviderAccount, ProviderAccountClaimState, ProviderAccountClaimStore,
    ProviderAccountClaimStoreError, ReholdProviderAccount, claim_id_for_fingerprint,
};
use crate::runtime::{ConnectorRuntime, RuntimeError};

use self::constants::POST_EXCHANGE_COMMAND_NAMESPACE;

mod constants;
mod custody;
#[cfg(test)]
mod tests;

pub use custody::{
    CustodyRouteError, DEFAULT_CUSTODY_TIMEOUT, NatsAccountIdentityReceipts, NatsSecretExchangeClient, NatsStageCustody,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PostExchangeError {
    #[error("invalid post-exchange request: {0}")]
    InvalidArgument(String),
    #[error("post-exchange boundary is unavailable: {0}")]
    Unavailable(String),
    #[error("post-exchange is blocked: {0}")]
    Blocked(String),
    #[error("internal post-exchange failure: {0}")]
    Internal(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PostExchangeStoreError {
    #[error("post-exchange store is unavailable: {0}")]
    Unavailable(String),
    #[error("the stream advanced concurrently")]
    Conflict,
    #[error("another connection holds or is bound to this provider account")]
    AlreadyHeld,
    #[error("the addressed stream does not exist")]
    NotFound,
    #[error("the stream rejected the command: {0}")]
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("identity boundary is unavailable: {0}")]
    Unavailable(String),
    #[error("identity boundary is not implemented: {0}")]
    Missing(String),
    #[error("the provider account could not be established: {0}")]
    ProbeFailed(String),
    #[error("the identity receipt is invalid: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StageError {
    #[error("stage custody is unavailable: {0}")]
    Unavailable(String),
    #[error("stage custody is not implemented: {0}")]
    Missing(String),
    #[error("the staged bundle does not exist")]
    NotFound,
    #[error("the staged bundle changed concurrently: {0}")]
    Conflict(String),
    #[error("stage custody refused the operation: {0}")]
    Refused(String),
    #[error("the staged bundle receipt is invalid: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReleaseError {
    #[error("release lookup is unavailable: {0}")]
    Unavailable(String),
    #[error("release lookup is not implemented: {0}")]
    Missing(String),
    #[error("the pinned release does not exist")]
    NotFound,
}

/// The release-reviewed identity probe request. The implementation resolves the
/// staged access token through custody, runs the fixed probe and returns
/// custody's authoritative account receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProbeRequest {
    pub attempt_ref: types::AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub connector_release: types::ConnectorReleaseRef,
    pub identity_probe: catalog_v1::IdentityProbe,
    pub correlation_id: types::AuditCorrelationId,
    pub observed_at: buffa_types::google::protobuf::Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProbedIdentity {
    pub receipt: exchange_v1::AccountIdentityReceipt,
    /// Present when the release's scope omission rule requires the probe to
    /// establish granted scope.
    pub granted_scopes: Option<Vec<types::ProviderScope>>,
}

/// Custody's authoritative account identity receipt, read by exact
/// attempt/stage/correlation before capture or claim writes.
pub trait AccountIdentity {
    fn probe(
        &self,
        request: IdentityProbeRequest,
    ) -> impl Future<Output = Result<ProbedIdentity, IdentityError>> + Send;

    fn receipt(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &types::AuditCorrelationId,
    ) -> impl Future<Output = Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError>> + Send;
}

/// Non-secret facts custody holds for the staged bundle and its promotion
/// target. The live SecretRef and generation are custody-assigned; the
/// orchestrator never invents them.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedBundleFacts {
    pub staged_bundle_ref: SecretVersionRef,
    pub bundle: credentials_v1::TokenBundle,
    pub live_secret_ref: SecretRef,
    pub live_bundle_generation: u64,
}

/// Custody's staged-bundle operations. Implementations must verify the exact
/// attempt/stage/target binding and make protection and promotion idempotent.
pub trait StageCustody {
    fn staged(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: Option<&SecretVersionRef>,
    ) -> impl Future<Output = Result<Option<StagedBundleFacts>, StageError>> + Send;

    fn protect(
        &self,
        binding: types::StagePromotionBinding,
    ) -> impl Future<Output = Result<types::StagePromotionProtection, StageError>> + Send;

    /// Promotes from the authoritative protection receipt. The ack confirms
    /// custody's live promotion and durable stage closure; the live SecretRef,
    /// bundle and generation come from custody's own history, never the caller.
    fn promote(
        &self,
        protection: types::StagePromotionProtection,
    ) -> impl Future<Output = Result<(), StageError>> + Send;

    fn discard(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        terminal_attempt_revision: u64,
        terminal_outcome: types::StageDiscardTerminalOutcome,
    ) -> impl Future<Output = Result<(), StageError>> + Send;
}

pub trait ReleaseReader {
    fn release(
        &self,
        release_ref: &types::ConnectorReleaseRef,
    ) -> impl Future<Output = Result<Option<ConnectorRelease>, ReleaseError>> + Send;
}

/// Production release reader over the Connector catalog's protected history.
#[derive(Clone)]
pub struct RuntimeReleaseReader {
    runtime: ConnectorRuntime,
}

impl RuntimeReleaseReader {
    pub fn new(runtime: ConnectorRuntime) -> Self {
        Self { runtime }
    }
}

impl ReleaseReader for RuntimeReleaseReader {
    async fn release(
        &self,
        release_ref: &types::ConnectorReleaseRef,
    ) -> Result<Option<ConnectorRelease>, ReleaseError> {
        let parent = release_ref.resource_parent.as_option().ok_or(ReleaseError::NotFound)?;
        let release_id = release_ref
            .release_id
            .as_option()
            .filter(|release_id| !release_id.value.is_empty())
            .ok_or(ReleaseError::NotFound)?;
        match self.runtime.load_release(parent, &release_id.value).await {
            Ok((state, _)) => Ok(state.present().cloned()),
            Err(RuntimeError::StreamIdentityMismatch) => Err(ReleaseError::NotFound),
            Err(error) => Err(ReleaseError::Unavailable(error.to_string())),
        }
    }
}

/// The durable streams post-exchange composes. Implementations must use the
/// existing Deciders and protected JetStream history.
pub trait PostExchangeStore {
    fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> impl Future<Output = Result<(AuthorizationAttemptState, Option<u64>), PostExchangeStoreError>> + Send;

    fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, PostExchangeStoreError>> + Send;

    fn load_claim(
        &self,
        claim_id: &types::ProviderAccountClaimId,
    ) -> impl Future<Output = Result<(ProviderAccountClaimState, Option<u64>), PostExchangeStoreError>> + Send;

    fn hold_claim(
        &self,
        command_id: CommandId,
        command: claims_v1::HoldProviderAccount,
    ) -> impl Future<Output = Result<u64, PostExchangeStoreError>> + Send;

    fn rehold_claim(
        &self,
        command_id: CommandId,
        command: claims_v1::HoldProviderAccount,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, PostExchangeStoreError>> + Send;

    fn bind_claim(
        &self,
        command_id: CommandId,
        command: claims_v1::BindProviderAccount,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, PostExchangeStoreError>> + Send;

    fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> impl Future<Output = Result<Option<(Connection, u64)>, PostExchangeStoreError>> + Send;

    fn update_connection(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, PostExchangeStoreError>> + Send;
}

/// Production composition of the existing protected JetStream stores.
#[derive(Clone)]
pub struct JetStreamPostExchangeStore {
    attempts: AuthorizationAttemptStore,
    connections: ConnectorRuntime,
    claims: ProviderAccountClaimStore,
}

impl JetStreamPostExchangeStore {
    pub fn new(
        attempts: AuthorizationAttemptStore,
        connections: ConnectorRuntime,
        claims: ProviderAccountClaimStore,
    ) -> Self {
        Self {
            attempts,
            connections,
            claims,
        }
    }

    pub fn from_consent_runtime(runtime: &ConsentRuntime, claims: ProviderAccountClaimStore) -> Self {
        Self {
            attempts: runtime.attempts().clone(),
            connections: runtime.connections().clone(),
            claims,
        }
    }

    pub fn release_reader(&self) -> RuntimeReleaseReader {
        RuntimeReleaseReader::new(self.connections.clone())
    }
}

fn map_attempt_store_error(error: AuthorizationAttemptStoreError) -> PostExchangeStoreError {
    match &error {
        AuthorizationAttemptStoreError::Conflict => PostExchangeStoreError::Conflict,
        AuthorizationAttemptStoreError::Command(AuthorizationAttemptCommandError::NotFound) => {
            PostExchangeStoreError::NotFound
        }
        AuthorizationAttemptStoreError::Command(_)
        | AuthorizationAttemptStoreError::IdentityMismatch
        | AuthorizationAttemptStoreError::InvalidStreamId(_) => PostExchangeStoreError::Rejected(error.to_string()),
        _ => PostExchangeStoreError::Unavailable(error.to_string()),
    }
}

fn map_claim_store_error(error: ProviderAccountClaimStoreError) -> PostExchangeStoreError {
    match &error {
        ProviderAccountClaimStoreError::AlreadyHeld => PostExchangeStoreError::AlreadyHeld,
        ProviderAccountClaimStoreError::Conflict => PostExchangeStoreError::Conflict,
        ProviderAccountClaimStoreError::Command(
            crate::provider_account_claims::ProviderAccountClaimCommandError::AlreadyHeld,
        ) => PostExchangeStoreError::AlreadyHeld,
        ProviderAccountClaimStoreError::Command(
            crate::provider_account_claims::ProviderAccountClaimCommandError::NotFound,
        ) => PostExchangeStoreError::NotFound,
        ProviderAccountClaimStoreError::Command(_)
        | ProviderAccountClaimStoreError::IdentityMismatch
        | ProviderAccountClaimStoreError::InvalidStreamId(_) => PostExchangeStoreError::Rejected(error.to_string()),
        _ => PostExchangeStoreError::Unavailable(error.to_string()),
    }
}

fn map_runtime_error(error: RuntimeError) -> PostExchangeStoreError {
    match &error {
        RuntimeError::CommandConflict => PostExchangeStoreError::Conflict,
        RuntimeError::StreamIdentityMismatch | RuntimeError::Revision(_) => {
            PostExchangeStoreError::Rejected(error.to_string())
        }
        _ => PostExchangeStoreError::Unavailable(error.to_string()),
    }
}

impl PostExchangeStore for JetStreamPostExchangeStore {
    async fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), PostExchangeStoreError> {
        self.attempts
            .load_attempt(parent, attempt_id)
            .await
            .map_err(map_attempt_store_error)
    }

    async fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, PostExchangeStoreError> {
        self.attempts
            .transition_attempt(command_id, command, expected_revision)
            .await
            .map_err(map_attempt_store_error)
    }

    async fn load_claim(
        &self,
        claim_id: &types::ProviderAccountClaimId,
    ) -> Result<(ProviderAccountClaimState, Option<u64>), PostExchangeStoreError> {
        self.claims.load(&claim_id.value).await.map_err(map_claim_store_error)
    }

    async fn hold_claim(
        &self,
        command_id: CommandId,
        command: claims_v1::HoldProviderAccount,
    ) -> Result<u64, PostExchangeStoreError> {
        self.claims
            .hold(
                command_id,
                &HoldProviderAccount::try_from(command)
                    .map_err(|error| PostExchangeStoreError::Rejected(error.to_string()))?,
            )
            .await
            .map_err(map_claim_store_error)
    }

    async fn rehold_claim(
        &self,
        command_id: CommandId,
        command: claims_v1::HoldProviderAccount,
        expected_revision: u64,
    ) -> Result<u64, PostExchangeStoreError> {
        self.claims
            .rehold(
                command_id,
                &ReholdProviderAccount::try_from(command)
                    .map_err(|error| PostExchangeStoreError::Rejected(error.to_string()))?,
                expected_revision,
            )
            .await
            .map_err(map_claim_store_error)
    }

    async fn bind_claim(
        &self,
        command_id: CommandId,
        command: claims_v1::BindProviderAccount,
        expected_revision: u64,
    ) -> Result<u64, PostExchangeStoreError> {
        self.claims
            .bind(
                command_id,
                &BindProviderAccount::try_from(command)
                    .map_err(|error| PostExchangeStoreError::Rejected(error.to_string()))?,
                expected_revision,
            )
            .await
            .map_err(map_claim_store_error)
    }

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, PostExchangeStoreError> {
        let (state, revision) = self
            .connections
            .load_connection(parent, connection_id)
            .await
            .map_err(map_runtime_error)?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn update_connection(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, PostExchangeStoreError> {
        self.connections
            .update_connection_with_command_id(&command, expected_revision, command_id)
            .await
            .map_err(map_runtime_error)
    }
}

/// Fail-closed adapters for the custody/executor endpoints that are not wired
/// yet. Composing these makes post-exchange stop before any durable write.
#[derive(Clone, Copy, Debug, Default)]
pub struct MissingAccountIdentity;

impl AccountIdentity for MissingAccountIdentity {
    async fn probe(&self, _request: IdentityProbeRequest) -> Result<ProbedIdentity, IdentityError> {
        Err(IdentityError::Missing(
            "trusted identity probe and FingerprintAccountIdentity endpoint".to_owned(),
        ))
    }

    async fn receipt(
        &self,
        _attempt_ref: &types::AuthorizationAttemptRef,
        _staged_bundle_ref: &SecretVersionRef,
        _correlation_id: &types::AuditCorrelationId,
    ) -> Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError> {
        Err(IdentityError::Missing(
            "authoritative AccountIdentityReceipt read".to_owned(),
        ))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MissingStageCustody;

impl StageCustody for MissingStageCustody {
    async fn staged(
        &self,
        _attempt_ref: &types::AuthorizationAttemptRef,
        _staged_bundle_ref: Option<&SecretVersionRef>,
    ) -> Result<Option<StagedBundleFacts>, StageError> {
        Err(StageError::Missing(
            "staged bundle metadata read and live token-set reference".to_owned(),
        ))
    }

    async fn protect(
        &self,
        _binding: types::StagePromotionBinding,
    ) -> Result<types::StagePromotionProtection, StageError> {
        Err(StageError::Missing("ProtectStagePromotion endpoint".to_owned()))
    }

    async fn promote(&self, _protection: types::StagePromotionProtection) -> Result<(), StageError> {
        Err(StageError::Missing(
            "PromoteTokenBundle and CloseStage endpoints".to_owned(),
        ))
    }

    async fn discard(
        &self,
        _attempt_ref: &types::AuthorizationAttemptRef,
        _staged_bundle_ref: &SecretVersionRef,
        _terminal_attempt_revision: u64,
        _terminal_outcome: types::StageDiscardTerminalOutcome,
    ) -> Result<(), StageError> {
        Err(StageError::Missing("CloseStage discard endpoint".to_owned()))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MissingReleaseReader;

impl ReleaseReader for MissingReleaseReader {
    async fn release(
        &self,
        _release_ref: &types::ConnectorReleaseRef,
    ) -> Result<Option<ConnectorRelease>, ReleaseError> {
        Err(ReleaseError::Missing(
            "reviewed ConnectorRelease read for post-exchange".to_owned(),
        ))
    }
}

/// MCP activation needs the validated protected-resource snapshot and the
/// owner's acknowledgement of its exact endpoint origins. The attempt pins
/// only the digest, so these bytes must come from the discovery/activation
/// owner.
#[derive(Clone, Debug, PartialEq)]
pub struct McpActivation {
    pub protected_resource: connections_v1::McpProtectedResource,
    pub egress_acknowledgement: connections_v1::EgressHostAcknowledgement,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PostExchangeRequest {
    pub attempt_id: types::AuthorizationAttemptId,
    pub staged_bundle_ref: SecretVersionRef,
    pub correlation_id: types::AuditCorrelationId,
    pub mcp: Option<McpActivation>,
}

impl PostExchangeRequest {
    pub fn new(attempt_id: types::AuthorizationAttemptId, staged_bundle_ref: SecretVersionRef) -> Self {
        let correlation_id = post_exchange_correlation(&attempt_id);
        Self {
            attempt_id,
            staged_bundle_ref,
            correlation_id,
            mcp: None,
        }
    }

    pub fn with_mcp(mut self, mcp: McpActivation) -> Self {
        self.mcp = Some(mcp);
        self
    }

    /// Builds the continuation for a callback that ended in
    /// `CallbackOutcome::ExchangeStaged`.
    pub fn from_claimed(claimed: &super::callback::ClaimedCallback) -> Option<Self> {
        match &claimed.outcome {
            super::callback::CallbackOutcome::ExchangeStaged { staged_bundle_ref } => {
                Some(Self::new(claimed.attempt_id.clone(), staged_bundle_ref.clone()))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PostExchangeOutcome {
    Completed {
        attempt_id: types::AuthorizationAttemptId,
        connection_id: types::ConnectionId,
        authorization_generation: u64,
        stream_revision: u64,
    },
    Failed {
        attempt_id: types::AuthorizationAttemptId,
        reason: attempts_v1::AuthorizationFailureReason,
        provider_error: Option<attempts_v1::ProviderOauthError>,
        stream_revision: u64,
    },
    Terminal {
        attempt_id: types::AuthorizationAttemptId,
        phase: attempts_v1::AuthorizationAttemptPhase,
        stream_revision: u64,
    },
    OutcomeUnknown {
        attempt_id: types::AuthorizationAttemptId,
        stream_revision: u64,
    },
    NotReady {
        phase: Option<attempts_v1::AuthorizationAttemptPhase>,
    },
}

/// Deterministic correlation for the identity probe, so recovery can re-read
/// the same authoritative receipt. This is not audit acceptance: the trusted
/// probe executor must durably accept the probe audit before it resolves
/// staged material.
pub fn post_exchange_correlation(attempt_id: &types::AuthorizationAttemptId) -> types::AuditCorrelationId {
    let digest = Sha256::digest(format!("post-exchange identity\0{}", attempt_id.value).as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    types::AuditCorrelationId {
        value: format!("post-exchange.{}", uuid::Uuid::from_bytes(bytes)),
    }
}

fn command_id(purpose: &str, attempt_id: &str) -> Result<CommandId, PostExchangeError> {
    let namespace = CommandId::from_str(POST_EXCHANGE_COMMAND_NAMESPACE)
        .map_err(|_| PostExchangeError::Internal("post-exchange command namespace is invalid".to_owned()))?;
    let mut key = Vec::with_capacity(purpose.len() + attempt_id.len() + 1);
    key.extend_from_slice(purpose.as_bytes());
    key.push(0);
    key.extend_from_slice(attempt_id.as_bytes());
    Ok(CommandId::derive(&namespace.as_uuid(), &key))
}

fn map_store_error(error: PostExchangeStoreError) -> PostExchangeError {
    match error {
        PostExchangeStoreError::Unavailable(message) => PostExchangeError::Unavailable(message),
        PostExchangeStoreError::Conflict => PostExchangeError::Unavailable("stream advanced concurrently".to_owned()),
        PostExchangeStoreError::AlreadyHeld => {
            PostExchangeError::Unavailable("provider account claim changed".to_owned())
        }
        PostExchangeStoreError::NotFound => PostExchangeError::Blocked("required stream is missing".to_owned()),
        PostExchangeStoreError::Rejected(message) => PostExchangeError::Internal(message),
    }
}

fn map_identity_error(error: IdentityError) -> PostExchangeError {
    match error {
        IdentityError::Unavailable(message) => PostExchangeError::Unavailable(message),
        IdentityError::Missing(message) => PostExchangeError::Blocked(message),
        IdentityError::Invalid(message) => PostExchangeError::Blocked(message),
        IdentityError::ProbeFailed(message) => PostExchangeError::Unavailable(message),
    }
}

fn map_stage_error(error: StageError) -> PostExchangeError {
    match error {
        StageError::Unavailable(message) => PostExchangeError::Unavailable(message),
        StageError::Missing(message) => PostExchangeError::Blocked(message),
        StageError::NotFound => PostExchangeError::Blocked("staged bundle is missing".to_owned()),
        StageError::Conflict(message) => PostExchangeError::Unavailable(message),
        StageError::Refused(message) => PostExchangeError::Blocked(message),
        StageError::Invalid(message) => PostExchangeError::Blocked(message),
    }
}

fn map_release_error(error: ReleaseError) -> PostExchangeError {
    match error {
        ReleaseError::Unavailable(message) => PostExchangeError::Unavailable(message),
        ReleaseError::Missing(message) => PostExchangeError::Blocked(message),
        ReleaseError::NotFound => PostExchangeError::Blocked("pinned connector release is missing".to_owned()),
    }
}

#[derive(Clone)]
struct ReviewedRelease {
    subject_kind: types::ProviderSubjectKind,
    scope_normalization: catalog_v1::ScopeNormalization,
    scope_omission: catalog_v1::ScopeOmission,
    role: types::CredentialRoleName,
    source_role: Option<types::CredentialRoleName>,
    identity_probe: catalog_v1::IdentityProbe,
}

fn review_release(
    release: &ConnectorRelease,
    target: &attempts_v1::AuthorizationTarget,
    request: &attempts_v1::AuthorizationRequest,
) -> Result<ReviewedRelease, PostExchangeError> {
    let pinned = target
        .connector_release
        .as_option()
        .ok_or_else(|| PostExchangeError::Internal("attempt target release is missing".to_owned()))?;
    let standing = release.standing.as_known();
    let standing_ok = match target.reconnect.as_option() {
        Some(_) => matches!(
            standing,
            Some(catalog_v1::ConnectorReleaseStanding::Published | catalog_v1::ConnectorReleaseStanding::Deprecated)
        ),
        None => standing == Some(catalog_v1::ConnectorReleaseStanding::Published),
    };
    if release.release_id.as_option() != pinned.release_id.as_option()
        || release.definition_digest.as_option() != pinned.definition_digest.as_option()
        || release.resource_parent.as_option() != pinned.resource_parent.as_option()
        || !standing_ok
    {
        return Err(PostExchangeError::Blocked(
            "pinned connector release is not the published reviewed release".to_owned(),
        ));
    }
    let definition = release
        .definition
        .as_option()
        .ok_or_else(|| PostExchangeError::Blocked("connector release has no definition".to_owned()))?;
    let identity_probe = definition
        .identity_probe
        .as_option()
        .cloned()
        .ok_or_else(|| PostExchangeError::Blocked("connector release has no reviewed identity probe".to_owned()))?;
    let subject_kind = identity_probe
        .subject_kind
        .as_known()
        .filter(|kind| *kind != types::ProviderSubjectKind::Unspecified)
        .ok_or_else(|| PostExchangeError::Blocked("identity probe subject kind is invalid".to_owned()))?;
    let own_grant = target.own_grant.as_option();
    if own_grant.is_some() && request.resource.is_set() {
        return Err(PostExchangeError::Blocked(
            "own-grant activation cannot also be an MCP authorization".to_owned(),
        ));
    }
    let method = if own_grant.is_some() {
        catalog_v1::AuthenticationMethod::UserExchange
    } else if request.resource.is_set() {
        catalog_v1::AuthenticationMethod::McpOauth
    } else {
        catalog_v1::AuthenticationMethod::OauthAuthorizationCode
    };
    if !definition.authentication_methods.contains(&method.into()) {
        return Err(PostExchangeError::Blocked(
            "connector release does not declare the attempt's authorization method".to_owned(),
        ));
    }
    let oauth = definition
        .oauth
        .as_option()
        .ok_or_else(|| PostExchangeError::Blocked("connector release has no OAuth profile".to_owned()))?;
    let scope_normalization = oauth
        .scope_normalization
        .as_known()
        .filter(|normalization| *normalization != catalog_v1::ScopeNormalization::Unspecified)
        .ok_or_else(|| PostExchangeError::Blocked("OAuth scope normalization is invalid".to_owned()))?;
    let scope_omission = oauth
        .scope_omission
        .as_known()
        .filter(|omission| *omission != catalog_v1::ScopeOmission::Unspecified)
        .ok_or_else(|| PostExchangeError::Blocked("OAuth scope omission rule is invalid".to_owned()))?;
    let mut roles = definition
        .credential_roles
        .iter()
        .filter(|role| {
            role.authentication_method.as_known() == Some(method)
                && role.kind.as_known() == Some(catalog_v1::CredentialRoleKind::OauthTokenSet)
        })
        .map(|role| role.role.as_option().cloned())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| PostExchangeError::Blocked("connector release has an incomplete OAuth role".to_owned()))?;
    if roles.len() != 1 {
        return Err(PostExchangeError::Blocked(
            "connector release must declare exactly one OAuth token-set role".to_owned(),
        ));
    }
    let role = roles.pop().unwrap_or_default();
    if role.value.is_empty() {
        return Err(PostExchangeError::Blocked(
            "connector release OAuth role is empty".to_owned(),
        ));
    }
    let source_role = own_grant
        .map(|own_grant| {
            let profile = definition.user_exchange.as_option().ok_or_else(|| {
                PostExchangeError::Blocked("connector release has no user-exchange profile".to_owned())
            })?;
            let source_role = match profile.subject_source.as_ref() {
                Some(catalog_v1::user_exchange_profile::SubjectSource::OwnGrantRole(role)) => (**role).clone(),
                _ => {
                    return Err(PostExchangeError::Blocked(
                        "connector release does not declare own-grant exchange".to_owned(),
                    ));
                }
            };
            if own_grant.source_role.as_option() != Some(&source_role) {
                return Err(PostExchangeError::Blocked(
                    "attempt own-grant source role differs from the pinned release".to_owned(),
                ));
            }
            let source_declared = definition.credential_roles.iter().any(|candidate| {
                candidate.role.as_option() == Some(&source_role)
                    && candidate.authentication_method.as_known()
                        == Some(catalog_v1::AuthenticationMethod::OauthAuthorizationCode)
                    && candidate.kind.as_known() == Some(catalog_v1::CredentialRoleKind::OauthTokenSet)
            });
            if !source_declared || source_role == role {
                return Err(PostExchangeError::Blocked(
                    "connector release own-grant source role is invalid".to_owned(),
                ));
            }
            let actor_required = match profile.protocol.as_ref() {
                Some(catalog_v1::user_exchange_profile::Protocol::TokenExchange(grant)) => grant.actor.is_set(),
                Some(catalog_v1::user_exchange_profile::Protocol::JwtBearer(_)) => false,
                None => {
                    return Err(PostExchangeError::Blocked(
                        "connector release user-exchange protocol is missing".to_owned(),
                    ));
                }
            };
            if actor_required != own_grant.actor_app_ref.is_set() {
                return Err(PostExchangeError::Blocked(
                    "attempt actor app does not match the pinned user-exchange profile".to_owned(),
                ));
            }
            Ok(source_role)
        })
        .transpose()?;
    Ok(ReviewedRelease {
        subject_kind,
        scope_normalization,
        scope_omission,
        role,
        source_role,
        identity_probe,
    })
}

fn normalize_scope(value: &str, normalization: catalog_v1::ScopeNormalization) -> String {
    match normalization {
        catalog_v1::ScopeNormalization::AsciiCaseInsensitive => value.to_ascii_lowercase(),
        _ => value.to_owned(),
    }
}

fn normalize_scopes(
    scopes: &[types::ProviderScope],
    normalization: catalog_v1::ScopeNormalization,
) -> Vec<types::ProviderScope> {
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::new();
    for scope in scopes {
        let value = normalize_scope(&scope.value, normalization);
        if !value.is_empty() && seen.insert(value.clone()) {
            normalized.push(types::ProviderScope { value });
        }
    }
    normalized
}

fn build_configuration(
    reviewed: &ReviewedRelease,
    target: &attempts_v1::AuthorizationTarget,
    request: &attempts_v1::AuthorizationRequest,
) -> Result<connections_v1::CommittedConfiguration, PostExchangeError> {
    let authority = request
        .authority
        .as_option()
        .ok_or_else(|| PostExchangeError::Internal("attempt requested authority is missing".to_owned()))?;
    let mut requested_scopes = authority.required_scopes.clone();
    requested_scopes.extend(authority.optional_scopes.iter().cloned());
    let authentication = if let Some(own_grant) = target.own_grant.as_option() {
        connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::UserExchange(Box::new(
                connections_v1::UserExchangeGrant {
                    actor_app_ref: own_grant.actor_app_ref.clone(),
                    subject_source: Some(connections_v1::user_exchange_grant::SubjectSource::OwnGrant(
                        Box::default(),
                    )),
                },
            ))),
        }
    } else if let Some(resource) = request.resource.as_option() {
        connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::McpOauth(Box::new(
                connections_v1::McpOAuthAuthorization {
                    resource_uri: resource.clone().into(),
                    issuer: request.expected_issuer.clone(),
                },
            ))),
        }
    } else {
        connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::OauthAuthorizationGrant(
                Box::new(connections_v1::OAuthAuthorizationGrant {}),
            )),
        }
    };
    let configuration = connections_v1::ConnectionConfiguration {
        contract_version: "1".to_owned(),
        connector_release_ref: target.connector_release.clone(),
        provider_app_ref: target.provider_app.clone(),
        actor_subject_kind: reviewed.subject_kind.into(),
        requested_scopes,
        authentication: authentication.into(),
    };
    let configuration_bytes = configuration.encode_to_vec();
    let configuration_digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&configuration_bytes).to_vec(),
    };
    Ok(connections_v1::CommittedConfiguration {
        configuration: configuration.into(),
        configuration_digest: configuration_digest.into(),
        configuration_bytes,
    })
}

fn build_bindings(
    reviewed: &ReviewedRelease,
    live_secret_ref: &SecretRef,
    existing: Option<&connections_v1::AuthorizationRecord>,
) -> Result<Vec<types::CredentialBinding>, PostExchangeError> {
    if live_secret_ref.id.len() != 43 {
        return Err(PostExchangeError::Blocked(
            "custody returned an invalid live token-set reference".to_owned(),
        ));
    }
    let mut roles = Vec::new();
    if let Some(source_role) = &reviewed.source_role {
        roles.push(source_role.clone());
    }
    roles.push(reviewed.role.clone());
    let Some(existing) = existing else {
        return Ok(roles
            .into_iter()
            .map(|role| types::CredentialBinding {
                role: role.into(),
                secret_ref: live_secret_ref.clone().into(),
                binding_generation: 1,
                borrowed: false,
            })
            .collect());
    };
    if existing.bindings.len() != roles.len() {
        return Err(PostExchangeError::Blocked(
            "reconnect bindings differ from the pinned release".to_owned(),
        ));
    }
    roles
        .into_iter()
        .map(|role| {
            let current = existing
                .bindings
                .iter()
                .find(|binding| binding.role.as_option() == Some(&role))
                .ok_or_else(|| {
                    PostExchangeError::Blocked("reconnect role differs from the pinned release".to_owned())
                })?;
            let binding_generation = if current.secret_ref.as_option() == Some(live_secret_ref) {
                current.binding_generation
            } else {
                current
                    .binding_generation
                    .checked_add(1)
                    .ok_or_else(|| PostExchangeError::Blocked("binding generation is exhausted".to_owned()))?
            };
            Ok(types::CredentialBinding {
                role: role.into(),
                secret_ref: live_secret_ref.clone().into(),
                binding_generation,
                borrowed: false,
            })
        })
        .collect()
}

fn missing_optional_scopes(
    request: &attempts_v1::AuthorizationRequest,
    granted: &types::GrantedAuthority,
    normalization: catalog_v1::ScopeNormalization,
) -> Vec<types::ProviderScope> {
    let granted = granted
        .scopes
        .iter()
        .map(|scope| normalize_scope(&scope.value, normalization))
        .collect::<BTreeSet<_>>();
    request
        .authority
        .as_option()
        .map(|authority| {
            authority
                .optional_scopes
                .iter()
                .filter(|scope| !granted.contains(&normalize_scope(&scope.value, normalization)))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn attempt_ref(
    attempt: &attempt_state_v1::AuthorizationAttempt,
) -> Result<types::AuthorizationAttemptRef, PostExchangeError> {
    Ok(types::AuthorizationAttemptRef {
        attempt_id: attempt
            .attempt_id
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Internal("attempt id is missing".to_owned()))?
            .into(),
        resource_parent: attempt
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Internal("attempt parent is missing".to_owned()))?
            .into(),
    })
}

fn connection_id_of(target: &attempts_v1::AuthorizationTarget) -> Result<types::ConnectionId, PostExchangeError> {
    target
        .connection_id
        .as_option()
        .cloned()
        .ok_or_else(|| PostExchangeError::Internal("attempt target connection is missing".to_owned()))
}

fn expected_generation(target: &attempts_v1::AuthorizationTarget) -> Result<u64, PostExchangeError> {
    match target.reconnect.as_option() {
        Some(reconnect) => reconnect
            .expected_authorization_generation
            .checked_add(1)
            .ok_or_else(|| PostExchangeError::Blocked("authorization generation is exhausted".to_owned())),
        None => Ok(1),
    }
}

fn activation_matches(connection: &Connection, attempt_id: &types::AuthorizationAttemptId, generation: u64) -> bool {
    connection.authorization.as_option().is_some_and(|authorization| {
        authorization.attempt_id.as_option() == Some(attempt_id) && authorization.authorization_generation == generation
    })
}

fn live_connection(connection: &Connection) -> bool {
    !matches!(
        connection.lifecycle.as_known(),
        Some(
            connections_v1::ConnectionLifecycle::Pending
                | connections_v1::ConnectionLifecycle::Revoked
                | connections_v1::ConnectionLifecycle::Aborted
        ) | None
    )
}

pub struct PostExchangeService<S, I, T, R> {
    parent: types::ProjectResourceParent,
    store: S,
    identity: I,
    stage: T,
    releases: R,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl<S, I, T, R> PostExchangeService<S, I, T, R>
where
    S: PostExchangeStore,
    I: AccountIdentity,
    T: StageCustody,
    R: ReleaseReader,
{
    pub fn new(parent: types::ProjectResourceParent, store: S, identity: I, stage: T, releases: R) -> Self {
        Self {
            parent,
            store,
            identity,
            stage,
            releases,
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

    /// Continues an attempt whose callback ended in `ExchangeStaged`.
    pub async fn continue_exchange(
        &self,
        request: PostExchangeRequest,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        self.continue_inner(request, None).await
    }

    async fn continue_inner(
        &self,
        request: PostExchangeRequest,
        preloaded_stage: Option<StagedBundleFacts>,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        validate_request(&request)?;
        let Some((attempt, revision)) = self.load_attempt(&request.attempt_id).await? else {
            return Ok(PostExchangeOutcome::NotReady { phase: None });
        };
        let phase = attempt
            .phase
            .as_known()
            .ok_or_else(|| PostExchangeError::Internal("attempt phase is invalid".to_owned()))?;
        match phase {
            attempts_v1::AuthorizationAttemptPhase::Completed => {
                return self.completed_outcome(&attempt, revision);
            }
            attempts_v1::AuthorizationAttemptPhase::Failed => {
                return self.failed_outcome(&attempt, revision);
            }
            attempts_v1::AuthorizationAttemptPhase::Expired | attempts_v1::AuthorizationAttemptPhase::Cancelled => {
                return Ok(PostExchangeOutcome::Terminal {
                    attempt_id: request.attempt_id,
                    phase,
                    stream_revision: revision,
                });
            }
            attempts_v1::AuthorizationAttemptPhase::AwaitingConsent
            | attempts_v1::AuthorizationAttemptPhase::CallbackClaimed => {
                return Ok(PostExchangeOutcome::NotReady { phase: Some(phase) });
            }
            attempts_v1::AuthorizationAttemptPhase::Exchanging
            | attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown => {}
            attempts_v1::AuthorizationAttemptPhase::Unspecified => {
                return Err(PostExchangeError::Internal("attempt phase is unspecified".to_owned()));
            }
        }
        let target = attempt
            .target
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Internal("attempt target is missing".to_owned()))?;
        let authorization_request = attempt
            .request
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Internal("attempt request is missing".to_owned()))?;
        let connection_id = connection_id_of(&target)?;
        let generation = expected_generation(&target)?;
        let release = self
            .releases
            .release(
                target
                    .connector_release
                    .as_option()
                    .ok_or_else(|| PostExchangeError::Internal("target release is missing".to_owned()))?,
            )
            .await
            .map_err(map_release_error)?
            .ok_or_else(|| PostExchangeError::Blocked("pinned connector release is missing".to_owned()))?;
        let reviewed = review_release(&release, &target, &authorization_request)?;

        let captured_step = match self
            .capture_if_needed(&request, &attempt, revision, &reviewed, preloaded_stage)
            .await?
        {
            Flow::Next(step) => step,
            Flow::Done(outcome) => return Ok(outcome),
        };

        let connection = self
            .store
            .load_connection(&self.parent, &connection_id.value)
            .await
            .map_err(map_store_error)?
            .ok_or_else(|| PostExchangeError::Blocked("target connection is missing".to_owned()))?;
        if let Flow::Done(outcome) = self
            .verify_connection_target(
                &captured_step.attempt,
                captured_step.revision,
                &target,
                &authorization_request,
                &reviewed,
                &connection,
                generation,
            )
            .await?
        {
            return Ok(outcome);
        }

        let claim_id = captured_step
            .receipt
            .claim_id
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Blocked("identity receipt has no claim id".to_owned()))?;
        let claim_fingerprint = captured_step
            .captured
            .provider_account
            .as_option()
            .and_then(|account| account.fingerprint.as_option())
            .cloned()
            .ok_or_else(|| PostExchangeError::Blocked("captured account has no fingerprint".to_owned()))?;
        if !target.reconnect.is_set() && claim_id_for_fingerprint(&claim_fingerprint).as_ref() != Some(&claim_id) {
            return Err(PostExchangeError::Blocked(
                "identity receipt claim id does not match its canonical fingerprint".to_owned(),
            ));
        }

        if target.reconnect.is_set() {
            if let Flow::Done(outcome) = self
                .verify_reconnect_claim(
                    &captured_step.attempt,
                    captured_step.revision,
                    &captured_step.captured,
                    &claim_id,
                    &connection,
                )
                .await?
            {
                return Ok(outcome);
            }
        } else if let Flow::Done(outcome) = self
            .ensure_fresh_claim(
                &captured_step.attempt,
                captured_step.revision,
                &claim_id,
                &claim_fingerprint,
                &connection_id,
            )
            .await?
        {
            return Ok(outcome);
        }

        let protection = match self
            .protect(
                &captured_step.attempt,
                captured_step.revision,
                &captured_step.captured,
                &connection_id,
                generation,
            )
            .await?
        {
            Flow::Next(protection) => protection,
            Flow::Done(outcome) => return Ok(outcome),
        };

        if !target.reconnect.is_set()
            && let Flow::Done(outcome) = self
                .bind_claim(
                    &captured_step.attempt,
                    captured_step.revision,
                    &claim_id,
                    &connection_id,
                )
                .await?
        {
            return Ok(outcome);
        }

        if !activation_matches(&connection.0, &request.attempt_id, generation)
            && let Flow::Done(outcome) = self
                .activate(
                    &captured_step.attempt,
                    captured_step.revision,
                    &target,
                    &authorization_request,
                    &reviewed,
                    &captured_step.captured,
                    &claim_id,
                    &protection,
                    &connection,
                    &request,
                    generation,
                    &captured_step.stage,
                )
                .await?
        {
            return Ok(outcome);
        }

        self.stage.promote(protection).await.map_err(map_stage_error)?;

        self.complete_attempt(&request.attempt_id, generation).await
    }

    /// Reconciles an attempt after a crash or an unknown exchange outcome.
    pub async fn recover(&self, attempt_id: &str) -> Result<PostExchangeOutcome, PostExchangeError> {
        self.recover_inner(attempt_id, None).await
    }

    /// Reconciles an attempt with the MCP activation inputs the attempt's
    /// digest cannot carry. Ordinary OAuth recovery does not need them.
    pub async fn recover_with(
        &self,
        attempt_id: &str,
        mcp: Option<McpActivation>,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        self.recover_inner(attempt_id, mcp).await
    }

    async fn recover_inner(
        &self,
        attempt_id: &str,
        mcp: Option<McpActivation>,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        if attempt_id.is_empty() {
            return Ok(PostExchangeOutcome::NotReady { phase: None });
        }
        let Some((attempt, revision)) = self
            .load_attempt(&types::AuthorizationAttemptId {
                value: attempt_id.to_owned(),
            })
            .await?
        else {
            return Ok(PostExchangeOutcome::NotReady { phase: None });
        };
        let phase = attempt
            .phase
            .as_known()
            .ok_or_else(|| PostExchangeError::Internal("attempt phase is invalid".to_owned()))?;
        match phase {
            attempts_v1::AuthorizationAttemptPhase::AwaitingConsent
            | attempts_v1::AuthorizationAttemptPhase::CallbackClaimed => {
                Ok(PostExchangeOutcome::NotReady { phase: Some(phase) })
            }
            attempts_v1::AuthorizationAttemptPhase::Completed => self.completed_outcome(&attempt, revision),
            attempts_v1::AuthorizationAttemptPhase::Failed => {
                self.cleanup_terminal(&attempt, revision, types::StageDiscardTerminalOutcome::Failed)
                    .await;
                self.failed_outcome(&attempt, revision)
            }
            attempts_v1::AuthorizationAttemptPhase::Expired | attempts_v1::AuthorizationAttemptPhase::Cancelled => {
                let terminal = if phase == attempts_v1::AuthorizationAttemptPhase::Expired {
                    types::StageDiscardTerminalOutcome::Expired
                } else {
                    types::StageDiscardTerminalOutcome::Cancelled
                };
                self.cleanup_terminal(&attempt, revision, terminal).await;
                Ok(PostExchangeOutcome::Terminal {
                    attempt_id: attempt.attempt_id.as_option().cloned().unwrap_or_else(|| {
                        types::AuthorizationAttemptId {
                            value: attempt_id.to_owned(),
                        }
                    }),
                    phase,
                    stream_revision: revision,
                })
            }
            attempts_v1::AuthorizationAttemptPhase::Exchanging
            | attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown => {
                let attempt_ref = attempt_ref(&attempt)?;
                let stage = self.stage.staged(&attempt_ref, None).await.map_err(map_stage_error)?;
                if let Some(stage) = stage {
                    let request = PostExchangeRequest {
                        attempt_id: attempt
                            .attempt_id
                            .as_option()
                            .cloned()
                            .ok_or_else(|| PostExchangeError::Internal("attempt id is missing".to_owned()))?,
                        staged_bundle_ref: stage.staged_bundle_ref.clone(),
                        correlation_id: post_exchange_correlation(&types::AuthorizationAttemptId {
                            value: attempt_id.to_owned(),
                        }),
                        mcp,
                    };
                    return self.continue_inner(request, Some(stage)).await;
                }
                let revision = if phase == attempts_v1::AuthorizationAttemptPhase::Exchanging {
                    let record = attempts_v1::RecordExchangeUnknown {
                        attempt_id: attempt
                            .attempt_id
                            .as_option()
                            .cloned()
                            .ok_or_else(|| PostExchangeError::Internal("attempt id is missing".to_owned()))?
                            .into(),
                        resource_parent: self.parent.clone().into(),
                    };
                    let command_id = command_id("recover-exchange-unknown", attempt_id)?;
                    match self
                        .store
                        .transition_attempt(
                            command_id,
                            AttemptTransition::try_from(record)
                                .map_err(|error| PostExchangeError::Internal(error.to_string()))?,
                            revision,
                        )
                        .await
                    {
                        Ok(revision) => revision,
                        Err(_) => {
                            let (reloaded, reloaded_revision) = self
                                .load_attempt(&types::AuthorizationAttemptId {
                                    value: attempt_id.to_owned(),
                                })
                                .await?
                                .ok_or_else(|| {
                                    PostExchangeError::Internal("attempt disappeared during recovery".to_owned())
                                })?;
                            match reloaded.phase.as_known() {
                                Some(attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown) => reloaded_revision,
                                Some(attempts_v1::AuthorizationAttemptPhase::Completed) => {
                                    return self.completed_outcome(&reloaded, reloaded_revision);
                                }
                                Some(attempts_v1::AuthorizationAttemptPhase::Failed) => {
                                    return self.failed_outcome(&reloaded, reloaded_revision);
                                }
                                Some(attempts_v1::AuthorizationAttemptPhase::Expired)
                                | Some(attempts_v1::AuthorizationAttemptPhase::Cancelled) => {
                                    return Ok(PostExchangeOutcome::Terminal {
                                        attempt_id: reloaded.attempt_id.as_option().cloned().unwrap_or_default(),
                                        phase: reloaded.phase.as_known().unwrap_or_default(),
                                        stream_revision: reloaded_revision,
                                    });
                                }
                                _ => {
                                    return Err(PostExchangeError::Unavailable(
                                        "exchange outcome could not be recorded".to_owned(),
                                    ));
                                }
                            }
                        }
                    }
                } else {
                    revision
                };
                self.fail_attempt(
                    &attempt,
                    revision,
                    attempts_v1::AuthorizationFailureReason::ExchangeOutcomeLost,
                    None,
                )
                .await
            }
            attempts_v1::AuthorizationAttemptPhase::Unspecified => {
                Err(PostExchangeError::Internal("attempt phase is unspecified".to_owned()))
            }
        }
    }

    async fn load_attempt(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
    ) -> Result<Option<(attempt_state_v1::AuthorizationAttempt, u64)>, PostExchangeError> {
        let (state, revision) = self
            .store
            .load_attempt(&self.parent, &attempt_id.value)
            .await
            .map_err(map_store_error)?;
        let Some(attempt) = state.present().cloned() else {
            return Ok(None);
        };
        if attempt.attempt_id.as_option() != Some(attempt_id)
            || attempt.resource_parent.as_option() != Some(&self.parent)
        {
            return Err(PostExchangeError::Internal(
                "loaded attempt identity does not match the request".to_owned(),
            ));
        }
        let revision =
            revision.ok_or_else(|| PostExchangeError::Internal("present attempt has no stream revision".to_owned()))?;
        Ok(Some((attempt, revision)))
    }

    async fn capture_if_needed(
        &self,
        request: &PostExchangeRequest,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        revision: u64,
        reviewed: &ReviewedRelease,
        preloaded_stage: Option<StagedBundleFacts>,
    ) -> Result<Flow<CapturedStep>, PostExchangeError> {
        let attempt_ref = attempt_ref(attempt)?;
        if let Some(captured) = attempt.captured.as_option().cloned() {
            if captured.staged_bundle_ref.as_option() != Some(&request.staged_bundle_ref) {
                return Err(PostExchangeError::Blocked(
                    "captured staged bundle differs from the callback receipt".to_owned(),
                ));
            }
            let receipt = self
                .identity
                .receipt(&attempt_ref, &request.staged_bundle_ref, &request.correlation_id)
                .await
                .map_err(map_identity_error)?
                .ok_or_else(|| PostExchangeError::Blocked("authoritative identity receipt is missing".to_owned()))?;
            self.verify_receipt(&receipt, attempt, &request.staged_bundle_ref, reviewed.subject_kind)?;
            if receipt.provider_account.as_option() != captured.provider_account.as_option() {
                return Err(PostExchangeError::Blocked(
                    "authoritative identity receipt differs from the captured account".to_owned(),
                ));
            }
            let stage = match preloaded_stage {
                Some(stage) => stage,
                None => self
                    .stage
                    .staged(&attempt_ref, Some(&request.staged_bundle_ref))
                    .await
                    .map_err(map_stage_error)?
                    .ok_or_else(|| PostExchangeError::Blocked("staged bundle is missing".to_owned()))?,
            };
            self.verify_staged(&stage, &request.staged_bundle_ref)?;
            return Ok(Flow::Next(CapturedStep {
                attempt: attempt.clone(),
                revision,
                captured,
                receipt,
                stage,
            }));
        }

        let stage = match preloaded_stage {
            Some(stage) => stage,
            None => self
                .stage
                .staged(&attempt_ref, Some(&request.staged_bundle_ref))
                .await
                .map_err(map_stage_error)?
                .ok_or_else(|| PostExchangeError::Blocked("staged bundle is missing".to_owned()))?,
        };
        self.verify_staged(&stage, &request.staged_bundle_ref)?;
        let probe = match self
            .identity
            .probe(IdentityProbeRequest {
                attempt_ref: attempt_ref.clone(),
                staged_bundle_ref: request.staged_bundle_ref.clone(),
                connector_release: attempt
                    .target
                    .as_option()
                    .and_then(|target| target.connector_release.as_option())
                    .cloned()
                    .ok_or_else(|| PostExchangeError::Internal("target release is missing".to_owned()))?,
                identity_probe: reviewed.identity_probe.clone(),
                correlation_id: request.correlation_id.clone(),
                observed_at: buffa_types::google::protobuf::Timestamp {
                    seconds: (self.clock)(),
                    nanos: 0,
                    ..Default::default()
                },
            })
            .await
        {
            Ok(probe) => probe,
            Err(IdentityError::ProbeFailed(message)) => {
                return self
                    .fail_attempt(
                        attempt,
                        revision,
                        attempts_v1::AuthorizationFailureReason::IdentityProbeFailed,
                        None,
                    )
                    .await
                    .map(Flow::Done)
                    .map_err(|error| match error {
                        PostExchangeError::Unavailable(_) => PostExchangeError::Unavailable(message),
                        other => other,
                    });
            }
            Err(error) => return Err(map_identity_error(error)),
        };
        self.verify_receipt(
            &probe.receipt,
            attempt,
            &request.staged_bundle_ref,
            reviewed.subject_kind,
        )?;
        let granted_authority = self.granted_authority(reviewed, &stage, &probe)?;
        let captured = attempts_v1::CapturedAuthority {
            staged_bundle_ref: request.staged_bundle_ref.clone().into(),
            provider_account: probe.receipt.provider_account.clone(),
            granted_authority: granted_authority.into(),
            resource_parent: self.parent.clone().into(),
        };
        let command = attempts_v1::CaptureGrantedAuthority {
            attempt_id: attempt
                .attempt_id
                .as_option()
                .cloned()
                .ok_or_else(|| PostExchangeError::Internal("attempt id is missing".to_owned()))?
                .into(),
            captured: captured.clone().into(),
            resource_parent: self.parent.clone().into(),
        };
        let command_id = command_id("capture-authority", &request.attempt_id.value)?;
        let capture_revision = match self
            .store
            .transition_attempt(
                command_id,
                AttemptTransition::try_from(command).map_err(|error| PostExchangeError::Internal(error.to_string()))?,
                revision,
            )
            .await
        {
            Ok(revision) => revision,
            Err(error) => {
                let (reloaded, reloaded_revision) = self
                    .load_attempt(&request.attempt_id)
                    .await?
                    .ok_or_else(|| PostExchangeError::Internal("attempt disappeared after capture".to_owned()))?;
                if reloaded.captured.is_set() {
                    reloaded_revision
                } else if reloaded.phase.as_known() == Some(attempts_v1::AuthorizationAttemptPhase::Failed) {
                    self.cleanup_terminal(&reloaded, reloaded_revision, types::StageDiscardTerminalOutcome::Failed)
                        .await;
                    return self.failed_outcome(&reloaded, reloaded_revision).map(Flow::Done);
                } else {
                    return Err(map_store_error(error));
                }
            }
        };
        let (reloaded, reloaded_revision) = self
            .load_attempt(&request.attempt_id)
            .await?
            .ok_or_else(|| PostExchangeError::Internal("attempt disappeared after capture".to_owned()))?;
        if reloaded.phase.as_known() == Some(attempts_v1::AuthorizationAttemptPhase::Failed) {
            self.cleanup_terminal(&reloaded, reloaded_revision, types::StageDiscardTerminalOutcome::Failed)
                .await;
            return self.failed_outcome(&reloaded, reloaded_revision).map(Flow::Done);
        }
        let captured = reloaded
            .captured
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Internal("capture did not record authority".to_owned()))?;
        if captured.staged_bundle_ref.as_option() != Some(&request.staged_bundle_ref) {
            return Err(PostExchangeError::Internal(
                "capture recorded a different staged bundle".to_owned(),
            ));
        }
        Ok(Flow::Next(CapturedStep {
            attempt: reloaded,
            revision: capture_revision.max(reloaded_revision),
            captured,
            receipt: probe.receipt,
            stage,
        }))
    }

    fn verify_staged(
        &self,
        stage: &StagedBundleFacts,
        staged_bundle_ref: &SecretVersionRef,
    ) -> Result<(), PostExchangeError> {
        if &stage.staged_bundle_ref != staged_bundle_ref
            || stage.bundle.secret_version_ref.as_option() != Some(staged_bundle_ref)
            || staged_bundle_ref
                .secret
                .as_option()
                .is_none_or(|secret| secret.id.len() != 43)
            || staged_bundle_ref.version == 0
            || stage.live_secret_ref.id.len() != 43
            || stage.live_bundle_generation == 0
        {
            return Err(PostExchangeError::Blocked(
                "staged bundle facts do not match the callback receipt".to_owned(),
            ));
        }
        Ok(())
    }

    fn verify_receipt(
        &self,
        receipt: &exchange_v1::AccountIdentityReceipt,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        staged_bundle_ref: &SecretVersionRef,
        expected_subject_kind: types::ProviderSubjectKind,
    ) -> Result<(), PostExchangeError> {
        let expected_attempt = attempt_ref(attempt)?;
        let receipt_attempt = receipt
            .attempt_ref
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("identity receipt has no attempt ref".to_owned()))?;
        if receipt_attempt.attempt.as_option() != Some(&expected_attempt)
            || receipt_attempt.staged_bundle_ref.as_option() != Some(staged_bundle_ref)
        {
            return Err(PostExchangeError::Blocked(
                "identity receipt belongs to another attempt or stage".to_owned(),
            ));
        }
        if receipt.registry_epoch == 0 || receipt.registry_revision == 0 {
            return Err(PostExchangeError::Blocked(
                "identity receipt has no registry position".to_owned(),
            ));
        }
        if receipt
            .valid_until
            .as_option()
            .is_none_or(|valid_until| valid_until.seconds <= (self.clock)())
        {
            return Err(PostExchangeError::Blocked("identity receipt has expired".to_owned()));
        }
        let account = receipt
            .provider_account
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("identity receipt has no account".to_owned()))?;
        if account.subject_kind.as_known() != Some(expected_subject_kind) {
            return Err(PostExchangeError::Blocked(
                "identity receipt subject kind differs from the reviewed probe".to_owned(),
            ));
        }
        let fingerprint = account
            .fingerprint
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("identity receipt has no fingerprint".to_owned()))?;
        let claim_id = receipt
            .claim_id
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("identity receipt has no claim id".to_owned()))?;
        if claim_id.value.is_empty() {
            return Err(PostExchangeError::Blocked(
                "identity receipt claim id is empty".to_owned(),
            ));
        }
        let reconnect = attempt
            .target
            .as_option()
            .is_some_and(|target| target.reconnect.is_set());
        if !reconnect && claim_id_for_fingerprint(fingerprint).as_ref() != Some(claim_id) {
            return Err(PostExchangeError::Blocked(
                "identity receipt claim id is not canonical".to_owned(),
            ));
        }
        Ok(())
    }

    fn granted_authority(
        &self,
        reviewed: &ReviewedRelease,
        stage: &StagedBundleFacts,
        probe: &ProbedIdentity,
    ) -> Result<types::GrantedAuthority, PostExchangeError> {
        match reviewed.scope_omission {
            catalog_v1::ScopeOmission::Probe => {
                let scopes = probe.granted_scopes.as_ref().ok_or_else(|| {
                    PostExchangeError::Blocked("identity probe did not establish granted scope".to_owned())
                })?;
                let resource_refs = stage
                    .bundle
                    .granted_authority
                    .as_option()
                    .map(|authority| authority.resource_refs.clone())
                    .unwrap_or_default();
                Ok(types::GrantedAuthority {
                    scopes: normalize_scopes(scopes, reviewed.scope_normalization),
                    resource_refs,
                    evidence: types::ScopeEvidence::Probed.into(),
                })
            }
            catalog_v1::ScopeOmission::GrantEqualsRequest => {
                let authority =
                    stage.bundle.granted_authority.as_option().ok_or_else(|| {
                        PostExchangeError::Blocked("staged bundle has no granted authority".to_owned())
                    })?;
                let evidence = authority
                    .evidence
                    .as_known()
                    .filter(|evidence| *evidence != types::ScopeEvidence::Unspecified)
                    .ok_or_else(|| {
                        PostExchangeError::Blocked("staged bundle granted authority is invalid".to_owned())
                    })?;
                Ok(types::GrantedAuthority {
                    scopes: normalize_scopes(&authority.scopes, reviewed.scope_normalization),
                    resource_refs: authority.resource_refs.clone(),
                    evidence: evidence.into(),
                })
            }
            catalog_v1::ScopeOmission::Unspecified => Err(PostExchangeError::Blocked(
                "OAuth scope omission rule is unspecified".to_owned(),
            )),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "continuity is checked against the attempt, release, request and connection together"
    )]
    async fn verify_connection_target(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        target: &attempts_v1::AuthorizationTarget,
        authorization_request: &attempts_v1::AuthorizationRequest,
        reviewed: &ReviewedRelease,
        connection: &(Connection, u64),
        generation: u64,
    ) -> Result<Flow<()>, PostExchangeError> {
        let connection = &connection.0;
        let already_active = attempt
            .attempt_id
            .as_option()
            .is_some_and(|attempt_id| activation_matches(connection, attempt_id, generation));
        let mut valid = connection.resource_parent.as_option() == Some(&self.parent)
            && connection.id.as_option() == target.connection_id.as_option()
            && connection.owner.as_option() == target.owner.as_option()
            && connection.connector_release_ref.as_option() == target.connector_release.as_option()
            && connection.provider_app_ref.as_option() == target.provider_app.as_option();
        if let Some(reconnect) = target.reconnect.as_option() {
            valid &= live_connection(connection);
            if let Some(configuration) = connection
                .configuration
                .as_option()
                .and_then(|committed| committed.configuration.as_option())
            {
                valid &= configuration.connector_release_ref.as_option() == target.connector_release.as_option()
                    && configuration.provider_app_ref.as_option() == target.provider_app.as_option()
                    && configuration.actor_subject_kind.as_known() == Some(reviewed.subject_kind);
                if let Some(own_grant) = target.own_grant.as_option() {
                    valid &= configuration
                        .authentication
                        .as_option()
                        .and_then(|authentication| authentication.method.as_ref())
                        .is_some_and(|method| {
                            matches!(
                                method,
                                connections_v1::authentication::Method::UserExchange(exchange)
                                    if exchange.actor_app_ref.as_option() == own_grant.actor_app_ref.as_option()
                                        && matches!(
                                            exchange.subject_source,
                                            Some(connections_v1::user_exchange_grant::SubjectSource::OwnGrant(_))
                                        )
                            )
                        });
                } else if let Some(resource) = authorization_request.resource.as_option() {
                    valid &= configuration
                        .authentication
                        .as_option()
                        .and_then(|authentication| authentication.method.as_ref())
                        .is_some_and(|method| {
                            matches!(
                                method,
                                connections_v1::authentication::Method::McpOauth(mcp)
                                    if mcp.resource_uri.as_option() == Some(resource)
                                        && mcp.issuer.as_option() == authorization_request.expected_issuer.as_option()
                            )
                        });
                } else {
                    valid &= configuration
                        .authentication
                        .as_option()
                        .and_then(|authentication| authentication.method.as_ref())
                        .is_some_and(|method| {
                            matches!(
                                method,
                                connections_v1::authentication::Method::OauthAuthorizationGrant(_)
                            )
                        });
                }
            } else {
                valid = false;
            }
            if let Some(authorization) = connection.authorization.as_option() {
                valid &= authorization.authorization_generation == reconnect.expected_authorization_generation
                    || (authorization.authorization_generation == generation
                        && authorization.attempt_id.as_option() == attempt.attempt_id.as_option());
                valid &= authorization
                    .provider_account
                    .as_option()
                    .and_then(|account| account.fingerprint.as_option())
                    == reconnect.expected_fingerprint.as_option();
            } else {
                valid = false;
            }
        } else {
            valid &= matches!(
                connection.lifecycle.as_known(),
                Some(connections_v1::ConnectionLifecycle::Pending)
            ) || already_active;
        }
        if valid {
            return Ok(Flow::Next(()));
        }
        let reason = match target.reconnect.as_option() {
            Some(reconnect)
                if connection.authorization.as_option().is_some_and(|authorization| {
                    authorization.authorization_generation != reconnect.expected_authorization_generation
                }) && !already_active =>
            {
                attempts_v1::AuthorizationFailureReason::AuthorizationGenerationStale
            }
            _ => attempts_v1::AuthorizationFailureReason::ActivationRefused,
        };
        self.fail_attempt(attempt, attempt_revision, reason, None)
            .await
            .map(Flow::Done)
    }

    async fn ensure_fresh_claim(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        claim_id: &types::ProviderAccountClaimId,
        fingerprint: &types::ProviderAccountFingerprint,
        connection_id: &types::ConnectionId,
    ) -> Result<Flow<()>, PostExchangeError> {
        let (state, claim_revision) = self.store.load_claim(claim_id).await.map_err(map_store_error)?;
        let claim = state.present();
        let lifecycle = claim.and_then(|claim| claim.lifecycle.as_known());
        match (claim, lifecycle) {
            (None, _) => {
                let hold = claims_v1::HoldProviderAccount {
                    claim_id: claim_id.clone().into(),
                    fingerprint: fingerprint.clone().into(),
                    connection_id: connection_id.clone().into(),
                    attempt_id: attempt.attempt_id.as_option().cloned().unwrap_or_default().into(),
                    resource_parent: self.parent.clone().into(),
                };
                let command_id = command_id(
                    "hold-account",
                    &attempt
                        .attempt_id
                        .as_option()
                        .map(|id| id.value.clone())
                        .unwrap_or_default(),
                )?;
                match self.store.hold_claim(command_id, hold).await {
                    Ok(_) => Ok(Flow::Next(())),
                    Err(PostExchangeStoreError::AlreadyHeld | PostExchangeStoreError::Conflict) => {
                        self.resolve_claim_race(attempt, attempt_revision, claim_id, connection_id)
                            .await
                    }
                    Err(error) => Err(map_store_error(error)),
                }
            }
            (Some(_), Some(claims_v1::ProviderAccountClaimLifecycle::Released)) => {
                let hold = claims_v1::HoldProviderAccount {
                    claim_id: claim_id.clone().into(),
                    fingerprint: fingerprint.clone().into(),
                    connection_id: connection_id.clone().into(),
                    attempt_id: attempt.attempt_id.as_option().cloned().unwrap_or_default().into(),
                    resource_parent: self.parent.clone().into(),
                };
                let revision = claim_revision
                    .ok_or_else(|| PostExchangeError::Internal("released claim has no stream revision".to_owned()))?;
                let command_id = command_id(
                    "rehold-account",
                    &attempt
                        .attempt_id
                        .as_option()
                        .map(|id| id.value.clone())
                        .unwrap_or_default(),
                )?;
                match self.store.rehold_claim(command_id, hold, revision).await {
                    Ok(_) => Ok(Flow::Next(())),
                    Err(PostExchangeStoreError::AlreadyHeld | PostExchangeStoreError::Conflict) => {
                        self.resolve_claim_race(attempt, attempt_revision, claim_id, connection_id)
                            .await
                    }
                    Err(error) => Err(map_store_error(error)),
                }
            }
            (Some(claim), Some(claims_v1::ProviderAccountClaimLifecycle::Held)) => {
                if claim.holder.as_option() == Some(connection_id) {
                    Ok(Flow::Next(()))
                } else {
                    self.fail_attempt(
                        attempt,
                        attempt_revision,
                        attempts_v1::AuthorizationFailureReason::AccountAlreadyConnected,
                        None,
                    )
                    .await
                    .map(Flow::Done)
                }
            }
            (Some(claim), Some(claims_v1::ProviderAccountClaimLifecycle::Bound)) => {
                if claim.holder.as_option() == Some(connection_id) {
                    Ok(Flow::Next(()))
                } else {
                    self.fail_attempt(
                        attempt,
                        attempt_revision,
                        attempts_v1::AuthorizationFailureReason::AccountAlreadyConnected,
                        None,
                    )
                    .await
                    .map(Flow::Done)
                }
            }
            _ => Err(PostExchangeError::Blocked(
                "provider account claim lifecycle is invalid".to_owned(),
            )),
        }
    }

    async fn resolve_claim_race(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        claim_id: &types::ProviderAccountClaimId,
        connection_id: &types::ConnectionId,
    ) -> Result<Flow<()>, PostExchangeError> {
        let (state, _) = self.store.load_claim(claim_id).await.map_err(map_store_error)?;
        let Some(claim) = state.present() else {
            return Err(PostExchangeError::Unavailable(
                "provider account claim disappeared after a concurrent hold".to_owned(),
            ));
        };
        match claim.lifecycle.as_known() {
            Some(claims_v1::ProviderAccountClaimLifecycle::Held | claims_v1::ProviderAccountClaimLifecycle::Bound)
                if claim.holder.as_option() == Some(connection_id) =>
            {
                Ok(Flow::Next(()))
            }
            Some(claims_v1::ProviderAccountClaimLifecycle::Held | claims_v1::ProviderAccountClaimLifecycle::Bound) => {
                self.fail_attempt(
                    attempt,
                    attempt_revision,
                    attempts_v1::AuthorizationFailureReason::AccountAlreadyConnected,
                    None,
                )
                .await
                .map(Flow::Done)
            }
            _ => Err(PostExchangeError::Unavailable(
                "provider account claim changed during the hold".to_owned(),
            )),
        }
    }

    async fn verify_reconnect_claim(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        captured: &attempts_v1::CapturedAuthority,
        claim_id: &types::ProviderAccountClaimId,
        connection: &(Connection, u64),
    ) -> Result<Flow<()>, PostExchangeError> {
        let fingerprint = captured
            .provider_account
            .as_option()
            .and_then(|account| account.fingerprint.as_option());
        let authorization = connection.0.authorization.as_option();
        let claim_matches = authorization.is_some_and(|authorization| {
            authorization.account_claim_id.as_option() == Some(claim_id)
                && authorization
                    .provider_account
                    .as_option()
                    .and_then(|account| account.fingerprint.as_option())
                    == fingerprint
        });
        let (state, _) = self.store.load_claim(claim_id).await.map_err(map_store_error)?;
        let claim = state.present();
        let bound = claim.is_some_and(|claim| {
            claim.lifecycle.as_known() == Some(claims_v1::ProviderAccountClaimLifecycle::Bound)
                && claim.holder.as_option() == connection.0.id.as_option()
                && claim.fingerprint.as_option() == fingerprint
        });
        if claim_matches && bound {
            return Ok(Flow::Next(()));
        }
        self.fail_attempt(
            attempt,
            attempt_revision,
            attempts_v1::AuthorizationFailureReason::ActivationRefused,
            None,
        )
        .await
        .map(Flow::Done)
    }

    async fn protect(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        captured: &attempts_v1::CapturedAuthority,
        connection_id: &types::ConnectionId,
        generation: u64,
    ) -> Result<Flow<types::StagePromotionProtection>, PostExchangeError> {
        let binding = types::StagePromotionBinding {
            attempt_ref: attempt_ref(attempt)?.into(),
            staged_bundle_ref: captured.staged_bundle_ref.clone(),
            connection_id: connection_id.clone().into(),
            authorization_generation: generation,
        };
        let mut result = self.stage.protect(binding.clone()).await;
        if matches!(result, Err(StageError::Conflict(_))) {
            result = self.stage.protect(binding.clone()).await;
        }
        match result {
            Ok(protection) => {
                if protection.binding.as_option() != Some(&binding) || protection.stage_stream_revision == 0 {
                    return Err(PostExchangeError::Blocked(
                        "stage protection receipt does not match the requested binding".to_owned(),
                    ));
                }
                Ok(Flow::Next(protection))
            }
            Err(StageError::Refused(message)) => {
                let _ = message;
                self.fail_attempt(
                    attempt,
                    attempt_revision,
                    attempts_v1::AuthorizationFailureReason::ActivationRefused,
                    None,
                )
                .await
                .map(Flow::Done)
            }
            Err(error) => Err(map_stage_error(error)),
        }
    }

    async fn bind_claim(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        claim_id: &types::ProviderAccountClaimId,
        connection_id: &types::ConnectionId,
    ) -> Result<Flow<()>, PostExchangeError> {
        let (state, revision) = self.store.load_claim(claim_id).await.map_err(map_store_error)?;
        let Some(claim) = state.present() else {
            return self
                .fail_attempt(
                    attempt,
                    attempt_revision,
                    attempts_v1::AuthorizationFailureReason::ActivationRefused,
                    None,
                )
                .await
                .map(Flow::Done);
        };
        if claim.lifecycle.as_known() == Some(claims_v1::ProviderAccountClaimLifecycle::Bound)
            && claim.holder.as_option() == Some(connection_id)
        {
            return Ok(Flow::Next(()));
        }
        if claim.lifecycle.as_known() != Some(claims_v1::ProviderAccountClaimLifecycle::Held)
            || claim.holder.as_option() != Some(connection_id)
        {
            return self
                .fail_attempt(
                    attempt,
                    attempt_revision,
                    attempts_v1::AuthorizationFailureReason::ActivationRefused,
                    None,
                )
                .await
                .map(Flow::Done);
        }
        let revision =
            revision.ok_or_else(|| PostExchangeError::Internal("held claim has no stream revision".to_owned()))?;
        let bind = claims_v1::BindProviderAccount {
            claim_id: claim_id.clone().into(),
            connection_id: connection_id.clone().into(),
            resource_parent: self.parent.clone().into(),
        };
        let command_id = command_id(
            "bind-account",
            &attempt
                .attempt_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
        )?;
        match self.store.bind_claim(command_id, bind, revision).await {
            Ok(_) => Ok(Flow::Next(())),
            Err(PostExchangeStoreError::Conflict | PostExchangeStoreError::AlreadyHeld) => {
                let (state, _) = self.store.load_claim(claim_id).await.map_err(map_store_error)?;
                let bound = state.present().is_some_and(|claim| {
                    claim.lifecycle.as_known() == Some(claims_v1::ProviderAccountClaimLifecycle::Bound)
                        && claim.holder.as_option() == Some(connection_id)
                });
                if bound {
                    Ok(Flow::Next(()))
                } else {
                    self.fail_attempt(
                        attempt,
                        attempt_revision,
                        attempts_v1::AuthorizationFailureReason::ActivationRefused,
                        None,
                    )
                    .await
                    .map(Flow::Done)
                }
            }
            Err(error) => Err(map_store_error(error)),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "activation binds the attempt, release, claim and protection into one command"
    )]
    async fn activate(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        attempt_revision: u64,
        target: &attempts_v1::AuthorizationTarget,
        authorization_request: &attempts_v1::AuthorizationRequest,
        reviewed: &ReviewedRelease,
        captured: &attempts_v1::CapturedAuthority,
        claim_id: &types::ProviderAccountClaimId,
        protection: &types::StagePromotionProtection,
        connection: &(Connection, u64),
        request: &PostExchangeRequest,
        generation: u64,
        stage: &StagedBundleFacts,
    ) -> Result<Flow<()>, PostExchangeError> {
        let (connection_state, connection_revision) = connection;
        let existing_authorization = connection_state.authorization.as_option();
        let bindings = build_bindings(reviewed, &stage.live_secret_ref, existing_authorization)?;
        let granted = captured
            .granted_authority
            .as_option()
            .cloned()
            .ok_or_else(|| PostExchangeError::Internal("captured granted authority is missing".to_owned()))?;
        let missing_optional_scopes =
            missing_optional_scopes(authorization_request, &granted, reviewed.scope_normalization);
        let authorization = connections_v1::AuthorizationRecord {
            provider_account: captured.provider_account.clone(),
            account_claim_id: claim_id.clone().into(),
            granted_authority: granted.into(),
            bindings,
            authorization_generation: generation,
            attempt_id: attempt.attempt_id.clone(),
            missing_optional_scopes,
            stage_promotion_protection: protection.clone().into(),
            provisioning: Default::default(),
        };
        let command = if target.reconnect.is_set() {
            let mcp_protected_resource = match request.mcp.as_ref() {
                Some(mcp) => {
                    self.validate_mcp(
                        authorization_request,
                        mcp,
                        connection_state.mcp_protected_resource.as_option(),
                    )?;
                    mcp.protected_resource.clone().into()
                }
                None => connection_state.mcp_protected_resource.clone(),
            };
            UpdateConnection::try_from(connections_v1::CompleteReconnect {
                connection_id: connection_state.id.as_option().cloned().unwrap_or_default().into(),
                authorization: authorization.into(),
                mcp_protected_resource,
                resource_parent: self.parent.clone().into(),
            })
            .map_err(|error| PostExchangeError::Internal(error.to_string()))?
        } else {
            let configuration = build_configuration(reviewed, target, authorization_request)?;
            let (mcp_protected_resource, egress_acknowledgement) = if authorization_request.resource.is_set() {
                let mcp = request.mcp.as_ref().ok_or_else(|| {
                    PostExchangeError::Blocked(
                        "MCP activation requires the protected-resource snapshot and egress acknowledgement".to_owned(),
                    )
                })?;
                self.validate_mcp(authorization_request, mcp, None)?;
                (
                    mcp.protected_resource.clone().into(),
                    mcp.egress_acknowledgement.clone().into(),
                )
            } else {
                if request.mcp.is_some() {
                    return Err(PostExchangeError::InvalidArgument(
                        "MCP activation inputs were supplied for an ordinary OAuth attempt".to_owned(),
                    ));
                }
                (Default::default(), Default::default())
            };
            UpdateConnection::try_from(connections_v1::ActivateConnection {
                connection_id: connection_state.id.as_option().cloned().unwrap_or_default().into(),
                configuration: configuration.into(),
                authorization: authorization.into(),
                mcp_protected_resource,
                egress_acknowledgement,
                resource_parent: self.parent.clone().into(),
            })
            .map_err(|error| PostExchangeError::Internal(error.to_string()))?
        };
        let command_id = command_id(
            "activate-connection",
            &attempt
                .attempt_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
        )?;
        match self
            .store
            .update_connection(command_id, command.clone(), *connection_revision)
            .await
        {
            Ok(_) => Ok(Flow::Next(())),
            Err(error) => {
                let (reloaded, _) = self
                    .store
                    .load_connection(
                        &self.parent,
                        &connection_state
                            .id
                            .as_option()
                            .map(|id| id.value.clone())
                            .unwrap_or_default(),
                    )
                    .await
                    .map_err(map_store_error)?
                    .ok_or_else(|| PostExchangeError::Internal("connection disappeared after activation".to_owned()))?;
                if activation_matches(&reloaded, &request.attempt_id, generation) {
                    return Ok(Flow::Next(()));
                }
                if target.reconnect.is_set()
                    && reloaded
                        .authorization
                        .as_option()
                        .is_some_and(|authorization| authorization.authorization_generation >= generation)
                {
                    return self
                        .fail_attempt(
                            attempt,
                            attempt_revision,
                            attempts_v1::AuthorizationFailureReason::AuthorizationGenerationStale,
                            None,
                        )
                        .await
                        .map(Flow::Done);
                }
                match error {
                    PostExchangeStoreError::Conflict => Err(PostExchangeError::Unavailable(
                        "connection advanced during activation".to_owned(),
                    )),
                    other => Err(map_store_error(other)),
                }
            }
        }
    }

    fn validate_mcp(
        &self,
        request: &attempts_v1::AuthorizationRequest,
        mcp: &McpActivation,
        existing: Option<&connections_v1::McpProtectedResource>,
    ) -> Result<(), PostExchangeError> {
        let resource = request
            .resource
            .as_option()
            .ok_or_else(|| PostExchangeError::InvalidArgument("MCP inputs require an MCP attempt".to_owned()))?;
        let _ = resource;
        let discovery = request
            .discovery
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("MCP attempt has no discovery pin".to_owned()))?;
        let pinned_digest = discovery
            .protected_resource_metadata_digest
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("MCP attempt has no protected-resource digest".to_owned()))?;
        let snapshot = mcp
            .protected_resource
            .snapshot
            .as_option()
            .ok_or_else(|| PostExchangeError::Blocked("MCP protected-resource snapshot is missing".to_owned()))?;
        if snapshot.digest.as_option() != Some(pinned_digest)
            || snapshot.issuer.as_option() != request.expected_issuer.as_option()
            || mcp.protected_resource.endpoint_origins.is_empty()
        {
            return Err(PostExchangeError::Blocked(
                "MCP protected-resource snapshot does not match the attempt pin".to_owned(),
            ));
        }
        let origins = mcp
            .protected_resource
            .endpoint_origins
            .iter()
            .map(|origin| (origin.host.clone(), origin.port))
            .collect::<BTreeSet<_>>();
        let acknowledged = mcp
            .egress_acknowledgement
            .hosts
            .iter()
            .map(|host| (host.host.clone(), host.port))
            .collect::<BTreeSet<_>>();
        if origins != acknowledged {
            return Err(PostExchangeError::Blocked(
                "MCP egress acknowledgement does not match the pinned origins".to_owned(),
            ));
        }
        if let Some(existing) = existing {
            let existing_origins = existing
                .endpoint_origins
                .iter()
                .map(|origin| (origin.host.clone(), origin.port))
                .collect::<BTreeSet<_>>();
            if existing_origins != origins {
                return Err(PostExchangeError::Blocked(
                    "reconnect cannot change the acknowledged MCP origins".to_owned(),
                ));
            }
        }
        Ok(())
    }

    async fn complete_attempt(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
        generation: u64,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        let Some((attempt, revision)) = self.load_attempt(attempt_id).await? else {
            return Ok(PostExchangeOutcome::NotReady { phase: None });
        };
        match attempt.phase.as_known() {
            Some(attempts_v1::AuthorizationAttemptPhase::Completed) => {
                return self.completed_outcome(&attempt, revision);
            }
            Some(attempts_v1::AuthorizationAttemptPhase::Failed) => {
                return self.failed_outcome(&attempt, revision);
            }
            Some(
                attempts_v1::AuthorizationAttemptPhase::Exchanging
                | attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown,
            ) => {}
            Some(phase) => {
                return Ok(PostExchangeOutcome::Terminal {
                    attempt_id: attempt_id.clone(),
                    phase,
                    stream_revision: revision,
                });
            }
            None => return Err(PostExchangeError::Internal("attempt phase is invalid".to_owned())),
        }
        let complete = attempts_v1::CompleteAuthorization {
            attempt_id: attempt_id.clone().into(),
            authorization_generation: generation,
            resource_parent: self.parent.clone().into(),
        };
        let command_id = command_id("complete-attempt", &attempt_id.value)?;
        match self
            .store
            .transition_attempt(
                command_id,
                AttemptTransition::try_from(complete)
                    .map_err(|error| PostExchangeError::Internal(error.to_string()))?,
                revision,
            )
            .await
        {
            Ok(stream_revision) => Ok(PostExchangeOutcome::Completed {
                attempt_id: attempt_id.clone(),
                connection_id: attempt
                    .target
                    .as_option()
                    .and_then(|target| target.connection_id.as_option())
                    .cloned()
                    .unwrap_or_default(),
                authorization_generation: generation,
                stream_revision,
            }),
            Err(_) => {
                let Some((reloaded, revision)) = self.load_attempt(attempt_id).await? else {
                    return Ok(PostExchangeOutcome::NotReady { phase: None });
                };
                match reloaded.phase.as_known() {
                    Some(attempts_v1::AuthorizationAttemptPhase::Completed) => {
                        self.completed_outcome(&reloaded, revision)
                    }
                    Some(attempts_v1::AuthorizationAttemptPhase::Failed) => self.failed_outcome(&reloaded, revision),
                    _ => Err(PostExchangeError::Unavailable(
                        "attempt completion did not commit".to_owned(),
                    )),
                }
            }
        }
    }

    async fn fail_attempt(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        revision: u64,
        reason: attempts_v1::AuthorizationFailureReason,
        provider_error: Option<attempts_v1::ProviderOauthError>,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        let fail = attempts_v1::FailAuthorization {
            attempt_id: attempt
                .attempt_id
                .as_option()
                .cloned()
                .ok_or_else(|| PostExchangeError::Internal("attempt id is missing".to_owned()))?
                .into(),
            reason: reason.into(),
            provider_error: provider_error.map(Into::into),
            resource_parent: self.parent.clone().into(),
        };
        let attempt_id = attempt.attempt_id.as_option().cloned().unwrap_or_default();
        let command_id = command_id(&format!("fail-attempt-{}", reason.to_i32()), &attempt_id.value)?;
        let revision = match self
            .store
            .transition_attempt(
                command_id,
                AttemptTransition::try_from(fail).map_err(|error| PostExchangeError::Internal(error.to_string()))?,
                revision,
            )
            .await
        {
            Ok(revision) => revision,
            Err(_) => {
                let Some((reloaded, reloaded_revision)) = self.load_attempt(&attempt_id).await? else {
                    return Ok(PostExchangeOutcome::NotReady { phase: None });
                };
                match reloaded.phase.as_known() {
                    Some(attempts_v1::AuthorizationAttemptPhase::Failed) => {
                        self.cleanup_terminal(&reloaded, reloaded_revision, types::StageDiscardTerminalOutcome::Failed)
                            .await;
                        return self.failed_outcome(&reloaded, reloaded_revision);
                    }
                    Some(attempts_v1::AuthorizationAttemptPhase::Completed) => {
                        return self.completed_outcome(&reloaded, reloaded_revision);
                    }
                    _ => {
                        return Err(PostExchangeError::Unavailable(
                            "attempt failure did not commit".to_owned(),
                        ));
                    }
                }
            }
        };
        self.cleanup_terminal(attempt, revision, types::StageDiscardTerminalOutcome::Failed)
            .await;
        Ok(PostExchangeOutcome::Failed {
            attempt_id,
            reason,
            provider_error,
            stream_revision: revision,
        })
    }

    async fn cleanup_terminal(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        terminal_revision: u64,
        terminal: types::StageDiscardTerminalOutcome,
    ) {
        let Some(target) = attempt.target.as_option() else {
            return;
        };
        let Some(attempt_id) = attempt.attempt_id.as_option() else {
            return;
        };
        let attempt_ref = types::AuthorizationAttemptRef {
            attempt_id: attempt_id.clone().into(),
            resource_parent: self.parent.clone().into(),
        };
        let staged_ref = match attempt
            .captured
            .as_option()
            .and_then(|captured| captured.staged_bundle_ref.as_option())
        {
            Some(staged) => Some(staged.clone()),
            None => self
                .stage
                .staged(&attempt_ref, None)
                .await
                .ok()
                .flatten()
                .map(|stage| stage.staged_bundle_ref),
        };
        if let Some(staged) = staged_ref {
            let _ = self
                .stage
                .discard(&attempt_ref, &staged, terminal_revision, terminal)
                .await;
        }
        if target.reconnect.is_set() {
            return;
        }
        let Some(connection_id) = target.connection_id.as_option() else {
            return;
        };
        let Ok(Some((connection, revision))) = self.store.load_connection(&self.parent, &connection_id.value).await
        else {
            return;
        };
        if connection.lifecycle.as_known() != Some(connections_v1::ConnectionLifecycle::Pending) {
            return;
        }
        let abort = connections_v1::AbortConnection {
            connection_id: connection_id.clone().into(),
            reason: connections_v1::AbortReason::AuthorizationUncompleted.into(),
            resource_parent: self.parent.clone().into(),
        };
        if let Ok(command_id) = command_id("abort-connection", &attempt_id.value)
            && let Ok(command) = UpdateConnection::try_from(abort)
        {
            let _ = self.store.update_connection(command_id, command, revision).await;
        }
    }

    fn completed_outcome(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        stream_revision: u64,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        let generation = attempt
            .authorization_generation
            .ok_or_else(|| PostExchangeError::Internal("completed attempt has no generation".to_owned()))?;
        Ok(PostExchangeOutcome::Completed {
            attempt_id: attempt
                .attempt_id
                .as_option()
                .cloned()
                .ok_or_else(|| PostExchangeError::Internal("attempt id is missing".to_owned()))?,
            connection_id: attempt
                .target
                .as_option()
                .and_then(|target| target.connection_id.as_option())
                .cloned()
                .unwrap_or_default(),
            authorization_generation: generation,
            stream_revision,
        })
    }

    fn failed_outcome(
        &self,
        attempt: &attempt_state_v1::AuthorizationAttempt,
        stream_revision: u64,
    ) -> Result<PostExchangeOutcome, PostExchangeError> {
        let failure = attempt
            .failure
            .as_option()
            .ok_or_else(|| PostExchangeError::Internal("failed attempt has no failure".to_owned()))?;
        let reason = failure
            .reason
            .as_known()
            .ok_or_else(|| PostExchangeError::Internal("failure reason is invalid".to_owned()))?;
        Ok(PostExchangeOutcome::Failed {
            attempt_id: attempt.attempt_id.as_option().cloned().unwrap_or_default(),
            reason,
            provider_error: failure.provider_error.as_ref().and_then(|error| error.as_known()),
            stream_revision,
        })
    }
}

fn validate_request(request: &PostExchangeRequest) -> Result<(), PostExchangeError> {
    if request.attempt_id.value.is_empty()
        || request
            .staged_bundle_ref
            .secret
            .as_option()
            .is_none_or(|secret| secret.id.len() != 43)
        || request.staged_bundle_ref.version == 0
        || request.correlation_id.value.is_empty()
    {
        return Err(PostExchangeError::InvalidArgument(
            "attempt id, staged bundle ref and correlation id are required".to_owned(),
        ));
    }
    Ok(())
}

struct CapturedStep {
    attempt: attempt_state_v1::AuthorizationAttempt,
    revision: u64,
    captured: attempts_v1::CapturedAuthority,
    receipt: exchange_v1::AccountIdentityReceipt,
    stage: StagedBundleFacts,
}

enum Flow<T> {
    Next(T),
    Done(PostExchangeOutcome),
}
