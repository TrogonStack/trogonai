use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa_types::google::protobuf::Timestamp;
use trogon_secret_store::{TokenSetLocator, TokenSetRef};
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{AccessExpiry, access_expiry::Evidence};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::CredentialPurpose;

use super::BrokerMaterialError;

/// The custody lifecycle values this module understands.
pub type CredentialLifecycleView = trogonai_secrets_credentials_proto::v1alpha1::CredentialLifecycle;

/// Whether `token_set` addresses the live ADR 0095 token-set envelope for
/// `secret_ref`. The owner comes from the authoritative custody resolver; the
/// broker must not derive it from the tenant or the connection.
pub(crate) fn is_live_token_set_for(token_set: &TokenSetRef, secret_ref: &SecretRef) -> bool {
    matches!(
        token_set.locator(),
        TokenSetLocator::Live {
            secret_ref: locator_secret_ref,
            ..
        } if locator_secret_ref.as_str() == secret_ref.id
    )
}

/// Whether `token_set` is the exact live envelope version custody selected.
pub(crate) fn is_live_token_set_at(token_set: &TokenSetRef, secret_ref: &SecretRef, expected_version: u64) -> bool {
    expected_version != 0
        && token_set.version().get() == expected_version
        && is_live_token_set_for(token_set, secret_ref)
}

/// The authoritative tenant, object, purpose and generation bound into the
/// token-set sealing layout (`trogon/sealing/token-set/v1`).
#[derive(Clone, Debug, PartialEq)]
pub struct TokenSetSealBinding {
    pub tenant_id: NodeId,
    pub secret_ref: SecretRef,
    pub purpose: CredentialPurpose,
    pub bundle_generation: u64,
}

impl TokenSetSealBinding {
    pub fn new(
        tenant_id: NodeId,
        secret_ref: SecretRef,
        purpose: CredentialPurpose,
        bundle_generation: u64,
    ) -> Result<Self, BrokerMaterialError> {
        if tenant_id.value.is_empty()
            || !valid_secret_ref(&secret_ref)
            || purpose == CredentialPurpose::Unspecified
            || bundle_generation == 0
        {
            return Err(BrokerMaterialError::IntegrityFailure);
        }
        Ok(Self {
            tenant_id,
            secret_ref,
            purpose,
            bundle_generation,
        })
    }
}

/// A token set opened inside the custody boundary.
#[derive(Clone, Debug)]
pub struct OpenedTokenSet {
    pub access_token: SecretString,
    pub refresh_token: Option<SecretString>,
    pub access_expiry: AccessExpiry,
    pub refresh_token_expires_at: Option<SystemTime>,
    pub earliest_refresh_at: Option<SystemTime>,
    pub granted_scope: Option<Vec<String>>,
    pub bundle_generation: u64,
    pub operation_id: String,
    pub fence: u64,
}

/// The plaintext custody seals after a refresh. It exists only in memory.
#[derive(Clone, Debug)]
pub struct TokenSetPlaintext {
    pub access_token: SecretString,
    pub refresh_token: Option<SecretString>,
    pub token_type: String,
    pub access_expiry: AccessExpiry,
    pub refresh_token_expires_at: Option<SystemTime>,
    pub earliest_refresh_at: Option<SystemTime>,
    pub granted_scope: Option<Vec<String>>,
    pub issuer: String,
    pub resource: Option<String>,
    pub bundle_generation: u64,
    pub operation_id: String,
    pub fence: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenSetOpenError {
    KeyDenied,
    Unavailable,
    Integrity,
    Malformed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenSetSealError {
    KeyDenied,
    Unavailable,
    Internal,
}

/// Opens the ADR 0083 token-set envelope through KSM. The implementation must
/// derive the `AuthenticatedBinding` from `binding`, call `UnwrapDek`, and
/// authenticate the envelope before returning any plaintext.
pub trait TokenSetOpener: Send + Sync {
    fn open(
        &self,
        sealed: &[u8],
        binding: &TokenSetSealBinding,
        correlation_id: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
    ) -> impl Future<Output = Result<OpenedTokenSet, TokenSetOpenError>> + Send;
}

/// Seals a refreshed token set through KSM. The implementation must derive the
/// same authoritative binding and call `WrapDek`; no plaintext may be logged
/// or persisted outside the returned sealed value.
pub trait TokenSetSealer: Send + Sync {
    fn seal(
        &self,
        plaintext: &TokenSetPlaintext,
        binding: &TokenSetSealBinding,
        correlation_id: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
    ) -> impl Future<Output = Result<Vec<u8>, TokenSetSealError>> + Send;
}

/// Material acquired before refresh dispatch for sealing its one replacement.
pub trait PreparedTokenSetSeal: Send {
    fn deadline(&self) -> tokio::time::Instant;

    fn seal(self, plaintext: &TokenSetPlaintext) -> Result<Vec<u8>, TokenSetSealError>;
}

/// Acquires the sealing lease before dispatch can consume a refresh credential.
pub trait RefreshTokenSetSealer: Send + Sync {
    type Prepared: PreparedTokenSetSeal;

    fn prepare_refresh_seal(
        &self,
        binding: &TokenSetSealBinding,
        correlation_id: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
    ) -> impl Future<Output = Result<Self::Prepared, TokenSetSealError>> + Send;
}

/// The finite local validity bound and the skew applied to known provider
/// expiry. Both are supplied by the integrating service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidityPolicy {
    pub max_local: Duration,
    pub expiry_skew: Duration,
}

impl ValidityPolicy {
    pub const fn new(max_local: Duration, expiry_skew: Duration) -> Self {
        Self { max_local, expiry_skew }
    }
}

/// Computes the finite local validity of one released access credential.
pub struct TokenSetValidity;

impl TokenSetValidity {
    pub fn until(
        expiry: &AccessExpiry,
        now: SystemTime,
        policy: ValidityPolicy,
    ) -> Result<SystemTime, BrokerMaterialError> {
        if policy.max_local.is_zero() {
            return Err(BrokerMaterialError::Internal);
        }
        let local_bound = now.checked_add(policy.max_local).ok_or(BrokerMaterialError::Internal)?;
        let evidence = expiry.evidence.as_ref().ok_or(BrokerMaterialError::IntegrityFailure)?;
        let provider_expiry = match evidence {
            Evidence::ReportedExpiresAt(at) | Evidence::DocumentedExpiresAt(at) => timestamp(at)?,
            Evidence::Unknown(_) | Evidence::NonExpiring(_) => return Ok(local_bound),
        };
        let usable = provider_expiry
            .checked_sub(policy.expiry_skew)
            .ok_or(BrokerMaterialError::RefreshRequired)?;
        if usable <= now {
            return Err(BrokerMaterialError::RefreshRequired);
        }
        Ok(usable.min(local_bound))
    }
}

fn timestamp(value: &Timestamp) -> Result<SystemTime, BrokerMaterialError> {
    let seconds = u64::try_from(value.seconds).map_err(|_| BrokerMaterialError::IntegrityFailure)?;
    let nanos = u32::try_from(value.nanos).map_err(|_| BrokerMaterialError::IntegrityFailure)?;
    if nanos >= 1_000_000_000 {
        return Err(BrokerMaterialError::IntegrityFailure);
    }
    UNIX_EPOCH
        .checked_add(Duration::new(seconds, nanos))
        .ok_or(BrokerMaterialError::IntegrityFailure)
}

fn valid_secret_ref(secret_ref: &SecretRef) -> bool {
    secret_ref.id.len() == 43
        && secret_ref
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}
