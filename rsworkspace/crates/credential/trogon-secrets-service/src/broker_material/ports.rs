use std::error::Error;
use std::future::Future;
use std::time::{Duration, SystemTime};

use trogon_credential_domain::AuditCorrelationId;
use trogon_secret_store::TokenSetRef;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialBinding, CredentialOperationId, GrantedAuthority,
};
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionRecipient, AcquisitionRef, SealedCredentialReply};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    RefreshRejectionReason, RefreshTrigger, TokenBundle, TokenEndpointError,
};

use crate::RequesterXkey;
use crate::broker::ports::CustodyMaterialRequest;
use crate::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderOperation, TokenEndpoint, VerifiedWriteAheadIntent,
};

use super::{BrokerMaterialError, CredentialLifecycleView, TokenSetSealBinding};

/// The authoritative credential selected for one admitted use.
///
/// The implementation must resolve this from the Connection's current
/// authorization record and the `secrets/credentials` state: the role's
/// `CredentialBinding`, the current store version, the bundle generation and
/// the sealing binding. The caller cannot supply any of it.
#[derive(Clone, Debug)]
pub struct SelectedCredential {
    pub secret_ref: SecretRef,
    /// The exact live ADR 0095 token-set version custody selected.
    pub store_ref: TokenSetRef,
    pub binding: CredentialBinding,
    pub lifecycle: CredentialLifecycleView,
    pub bundle_generation: u64,
    pub last_fence: u64,
    pub unsettled_refresh: bool,
    pub seal_binding: TokenSetSealBinding,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindingError {
    Denied,
    Unavailable,
    Stale,
}

impl From<BindingError> for BrokerMaterialError {
    fn from(error: BindingError) -> Self {
        match error {
            BindingError::Denied => Self::Denied,
            BindingError::Unavailable => Self::Unavailable,
            BindingError::Stale => Self::StaleGeneration,
        }
    }
}

/// Selects the service-owned credential binding for an admitted acquisition.
pub trait CredentialBindingSource: Send + Sync {
    fn select(
        &self,
        request: &CustodyMaterialRequest,
    ) -> impl Future<Output = Result<SelectedCredential, BindingError>> + Send;
}

/// The refresh parameters pinned by the reviewed release and ProviderApp.
///
/// The implementation must resolve the token endpoint, client authentication
/// and response mapping from the release/app, not from request data. It also
/// mints the refresh operation id and a fence greater than the credential
/// stream's `last_fence`.
#[derive(Clone, Debug)]
pub struct RefreshProfile {
    pub operation_id: CredentialOperationId,
    pub fence: u64,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub scope: Option<Vec<String>>,
    pub resource: Option<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
    pub refresh_token_omission: RefreshTokenOmission,
    pub granted_authority: GrantedAuthority,
    pub issuer: String,
    pub store_ref: TokenSetRef,
    pub seal_binding: TokenSetSealBinding,
}

/// Reviewed meaning of an omitted replacement refresh token.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshTokenOmission {
    Consumed,
    KeepCurrent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshProfileError {
    Denied,
    Unavailable,
    Invalid,
}

pub trait RefreshProfileSource: Send + Sync {
    fn profile(
        &self,
        request: &CustodyMaterialRequest,
        selected: &SelectedCredential,
    ) -> impl Future<Output = Result<RefreshProfile, RefreshProfileError>> + Send;
}

/// The durable write-ahead record of one refresh.
#[derive(Clone, Debug, PartialEq)]
pub struct RefreshDispatch {
    pub secret_ref: SecretRef,
    pub operation_id: CredentialOperationId,
    pub expected_bundle_generation: u64,
    pub fence: u64,
    pub trigger: RefreshTrigger,
    /// End of the sender's write authority, persisted before provider I/O.
    pub sender_expires_at: SystemTime,
}

/// Proof that `RefreshDispatch` was appended to the credential stream.
///
/// The constructor is crate-visible so a production journal in this crate can
/// only mint it after its durable append. `RefreshCoordinator` converts it to
/// the provider effect's `VerifiedWriteAheadIntent`.
#[derive(Debug, PartialEq)]
pub struct DurableRefreshDispatch {
    dispatch: RefreshDispatch,
}

impl DurableRefreshDispatch {
    pub(crate) fn from_durable_append(dispatch: RefreshDispatch) -> Self {
        Self { dispatch }
    }

    pub fn dispatch(&self) -> &RefreshDispatch {
        &self.dispatch
    }

    pub(super) fn into_provider_intent(self) -> VerifiedWriteAheadIntent {
        VerifiedWriteAheadIntent::from_custody(self.dispatch.operation_id.value, ProviderOperation::Refresh)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshRejection {
    InvalidGrant,
    ProviderRateLimited { retry_after: Option<Duration> },
    ProviderUnreachable,
    ClientAuthenticationRejected,
    ProviderRejected { error: TokenEndpointError },
}

#[derive(Clone, Debug, PartialEq)]
pub struct RefreshRejectedRecord {
    pub secret_ref: SecretRef,
    pub operation_id: CredentialOperationId,
    pub rejection: RefreshRejection,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthorityWidened {
    pub secret_ref: SecretRef,
    pub operation_id: CredentialOperationId,
    pub granted_authority: GrantedAuthority,
}

/// Durable refresh settlement. Implementations append to the authoritative
/// `secrets/credentials` stream with the required optimistic concurrency.
pub trait RefreshJournal: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    /// Appends `CredentialRefreshDispatched` before any provider I/O.
    /// Only a fresh, acknowledged append grants a send right.
    fn append_dispatched(
        &self,
        dispatch: RefreshDispatch,
    ) -> impl Future<Output = Result<DurableRefreshDispatch, Self::Error>> + Send;

    /// Appends `CredentialRefreshCommitted` after the compare-and-set write.
    fn append_committed(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        bundle_generation: u64,
        bundle: TokenBundle,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Appends `CredentialRefreshOutcomeUnknown`.
    fn append_outcome_unknown(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Appends `CredentialRefreshRejected`. For `InvalidGrant` the same
    /// atomic append must also record `CredentialInvalidated{INVALID_GRANT}`.
    fn append_rejected(&self, record: RefreshRejectedRecord) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Appends `CredentialInvalidated{AUTHORITY_WIDENED}` and the cleanup debt
    /// for the unattributable provider grant.
    fn append_authority_widened(
        &self,
        record: AuthorityWidened,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

#[derive(Clone, PartialEq)]
pub struct TokenSetRotation {
    pub secret_ref: SecretRef,
    pub expected_store_ref: TokenSetRef,
    pub correlation_id: AuditCorrelationId,
    pub new_generation: u64,
    pub operation_id: CredentialOperationId,
    pub fence: u64,
    pub sealed_value: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RotatedTokenSet {
    pub secret_version_ref: SecretVersionRef,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RotationError {
    Conflict,
    Unavailable,
    Integrity,
}

/// Updates the exact selected store version and returns its successor.
pub trait TokenSetRotationStore: Send + Sync {
    fn compare_and_set(
        &self,
        rotation: TokenSetRotation,
    ) -> impl Future<Output = Result<RotatedTokenSet, RotationError>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreDispatchRefusal {
    Denied,
    Unavailable,
    KeyDenied,
    ReconnectRequired,
    RefreshPending,
    NoRefreshCredential,
    RefreshTokenExpired,
    InvalidProfile,
    StaleGeneration,
    IntegrityFailure,
    MalformedMaterial,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RefreshSettlement {
    NotDispatched {
        reason: PreDispatchRefusal,
    },
    Committed {
        bundle_generation: u64,
        secret_version_ref: SecretVersionRef,
    },
    OutcomeUnknown {
        operation_id: CredentialOperationId,
    },
    InvalidGrant {
        operation_id: CredentialOperationId,
    },
    Rejected {
        reason: RefreshRejectionReason,
        retry_after: Option<Duration>,
    },
    AuthorityWidened {
        operation_id: CredentialOperationId,
    },
}

/// One refresh request. `material` is the admitted custody operation; the
/// trigger is service-selected, never caller-selected.
#[derive(Clone, Debug)]
pub struct RefreshRequest {
    pub material: CustodyMaterialRequest,
    pub trigger: RefreshTrigger,
}

/// Resolves the registered recipient's current public reply key.
pub struct RegisteredRecipient {
    pub principal_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId,
    pub registration_revision: u64,
    pub recovery_fence: u64,
    pub xkey: RequesterXkey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecipientError {
    NotFound,
    Unavailable,
}

pub trait RecipientKeySource: Send + Sync {
    /// Looks up the accepted recipient in the committed acquisition's tenant and execution project.
    fn resolve_recipient(
        &self,
        acquisition: &AcquisitionRef,
        recipient: &AcquisitionRecipient,
    ) -> impl Future<Output = Result<RegisteredRecipient, RecipientError>> + Send;
}

/// Seals the exact encoded `CredentialReply` to the registered recipient.
pub trait ReplySealer: Send + Sync {
    fn seal_reply(
        &self,
        plaintext: &[u8],
        recipient: &RequesterXkey,
    ) -> Result<SealedCredentialReply, crate::SealError>;
}
