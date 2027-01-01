use std::error::Error;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use nkeys::XKey;
use trogon_std::{EpochClock, SecretString};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptRef, ConnectorReleaseRef, ProviderAppRef,
};
use trogonai_connections_proto::catalog::v1alpha1::ScopeOmission;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{TokenBundle, TokenEndpointError};
use trogonai_secrets_exchange_proto::v1alpha1::ExchangeFailureReason;

use crate::broker::admission::UnavailableFacts;
use crate::capsule::{
    CapsuleAdmission, CapsuleCaller, CapsuleConsumeRequest, CapsuleCustody, CapsuleError, CapsuleScope, CapsuleStore,
};
use crate::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderGrantError, ProviderTokens, TokenEndpoint,
};
use crate::{RequesterXkey, SealedValue, Sealer};

use super::admission::{AdmittedAuthorizationCodeExchange, AdmittedExchangeCaller};

/// Identifies one authorization-code exchange operation.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ExchangeOperationId(String);

impl ExchangeOperationId {
    pub fn new(value: impl Into<String>) -> Result<Self, ExchangeOperationIdError> {
        let value = value.into();
        if value.is_empty() || value.len() > 160 || value.chars().any(char::is_control) {
            return Err(ExchangeOperationIdError);
        }
        Ok(Self(value))
    }

    pub fn for_attempt(attempt_id: &str) -> Result<Self, ExchangeOperationIdError> {
        Self::new(format!("authorization-code-{attempt_id}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExchangeOperationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("exchange operation id is empty, too long, or has control characters")]
pub struct ExchangeOperationIdError;

/// The exact attempt one claim authorizes.
#[derive(Clone, Debug, PartialEq)]
pub struct ExchangeClaim {
    pub attempt_ref: AuthorizationAttemptRef,
    pub operation_id: ExchangeOperationId,
}

/// Proof that the exchange claim and write-ahead intent are durable. Only the
/// journal that won the claim can mint it.
#[derive(Clone, Debug, PartialEq)]
pub struct DurableExchangeClaim {
    claim: ExchangeClaim,
}

impl DurableExchangeClaim {
    pub(crate) fn from_durable_append(claim: ExchangeClaim) -> Self {
        Self { claim }
    }

    pub fn claim(&self) -> &ExchangeClaim {
        &self.claim
    }

    pub fn intent(&self) -> VerifiedExchangeIntent {
        VerifiedExchangeIntent {
            operation_id: self.claim.operation_id.clone(),
        }
    }
}

/// The write-ahead authority handed to the provider effect. It is not a
/// `provider_grants::VerifiedWriteAheadIntent` until the provider_grants
/// authorization-code operation exists; the adapter maps it then.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedExchangeIntent {
    operation_id: ExchangeOperationId,
}

impl VerifiedExchangeIntent {
    pub fn operation_id(&self) -> &ExchangeOperationId {
        &self.operation_id
    }
}

/// A definite failure recorded against a claim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedExchangeFailure {
    pub reason: ExchangeFailureReason,
    pub provider_error: Option<TokenEndpointError>,
    pub retry_after: Option<Duration>,
}

/// The durable state of one attempt's exchange.
#[derive(Clone, Debug, PartialEq)]
pub enum ExchangeRecord {
    Pending {
        claim: ExchangeClaim,
    },
    OutcomeUnknown {
        claim: ExchangeClaim,
    },
    Staged {
        claim: ExchangeClaim,
        staged: StagedAuthorizationCode,
    },
    Failed {
        claim: ExchangeClaim,
        failure: RecordedExchangeFailure,
    },
}

impl ExchangeRecord {
    pub fn claim(&self) -> &ExchangeClaim {
        match self {
            Self::Pending { claim }
            | Self::OutcomeUnknown { claim }
            | Self::Staged { claim, .. }
            | Self::Failed { claim, .. } => claim,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClaimOutcome {
    /// This caller won the one-shot claim and may perform the external effect.
    Claimed(DurableExchangeClaim),
    /// A prior claim owns the attempt. It grants no send right.
    Existing(ExchangeRecord),
}

/// Durable one-shot claim and write-ahead settlement for code exchanges.
pub trait ExchangeJournal: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    /// Atomically creates the claim. Only a fresh create returns `Claimed`.
    fn claim(&self, claim: ExchangeClaim) -> impl Future<Output = Result<ClaimOutcome, Self::Error>> + Send;

    /// Records that the provider effect may have happened and has no
    /// attributable result. Never grants a send right.
    fn record_outcome_unknown(&self, claim: &ExchangeClaim) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Records the staged result.
    fn record_staged(
        &self,
        claim: &ExchangeClaim,
        staged: StagedAuthorizationCode,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Records a definite failure.
    fn record_failed(
        &self,
        claim: &ExchangeClaim,
        failure: RecordedExchangeFailure,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reads the durable record for recovery and reconciliation.
    fn load(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<Option<ExchangeRecord>, Self::Error>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleConsumeFailureError {
    #[error("the capsule reference is invalid")]
    Invalid,
    #[error(transparent)]
    Custody(#[from] CapsuleError),
}

pub use CapsuleConsumeFailureError as CapsuleConsumeFailure;

/// Consumes the attempt's scoped PKCE capsule and returns the verifier sealed
/// to this broker's registered recipient xkey.
pub trait PkceCapsuleConsumer: Send + Sync {
    fn consume(
        &self,
        capsule_ref: &SecretRef,
        scope: CapsuleScope,
    ) -> impl Future<Output = Result<SealedValue, CapsuleConsumeFailure>> + Send;
}

/// Shares capsule custody with the transport while retaining the broker identity.
pub struct CapsuleCustodyConsumer<S, A, X, K> {
    custody: Arc<CapsuleCustody<S, A, X, K>>,
    caller: CapsuleCaller,
    requester_xkey: RequesterXkey,
}

impl<S, A, X, K> CapsuleCustodyConsumer<S, A, X, K> {
    pub fn new(custody: Arc<CapsuleCustody<S, A, X, K>>, caller: CapsuleCaller, requester_xkey: RequesterXkey) -> Self {
        Self {
            custody,
            caller,
            requester_xkey,
        }
    }
}

impl<S, A, X, K> PkceCapsuleConsumer for CapsuleCustodyConsumer<S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer,
    K: EpochClock,
{
    async fn consume(
        &self,
        capsule_ref: &SecretRef,
        scope: CapsuleScope,
    ) -> Result<SealedValue, CapsuleConsumeFailure> {
        let request = CapsuleConsumeRequest::new(capsule_ref.id.clone(), scope, self.requester_xkey.clone())
            .map_err(|_| CapsuleConsumeFailure::Invalid)?;
        let consumed = self.custody.consume(&self.caller, request).await?;
        Ok(consumed.sealed_verifier().clone())
    }
}

/// The opened authorization code and signed state.
#[derive(Clone, Debug)]
pub struct OpenedAuthorizationCode {
    pub code: SecretString,
    pub state: SecretString,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenFailure {
    /// The sealed material is not for this caller or is malformed.
    Denied,
    /// The opening authority is unavailable.
    Unavailable,
    /// The material opened but failed an integrity check.
    Integrity,
}

/// Opens the connections service's sealed callback material. The sender is the
/// caller's registered xkey, never a request field.
pub trait SealedAuthorizationCodeOpener: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn open(
        &self,
        caller: &AdmittedExchangeCaller,
        sealed_code: &[u8],
        sealed_state: &[u8],
    ) -> impl Future<Output = Result<OpenedAuthorizationCode, Self::Error>> + Send;

    fn classify(&self, error: &Self::Error) -> OpenFailure;
}

/// Opens the PKCE verifier the capsule sealed to this broker.
pub trait SealedVerifierOpener: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn open(&self, sealed_verifier: &SealedValue) -> impl Future<Output = Result<SecretString, Self::Error>> + Send;

    fn classify(&self, error: &Self::Error) -> OpenFailure;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StateBindError {
    Denied,
    Unavailable,
}

/// Binds the opened signed state to the admitted attempt's callback binding.
pub trait ExchangeStateBinder: Send + Sync {
    fn bind(
        &self,
        exchange: &AdmittedAuthorizationCodeExchange,
        state: &SecretString,
    ) -> impl Future<Output = Result<(), StateBindError>> + Send;
}

impl ExchangeStateBinder for UnavailableFacts {
    async fn bind(
        &self,
        _exchange: &AdmittedAuthorizationCodeExchange,
        _state: &SecretString,
    ) -> Result<(), StateBindError> {
        Err(StateBindError::Unavailable)
    }
}

/// The provider code-exchange effect request. Its shape mirrors the
/// provider_grants authorization-code effect being added by the provider
/// profiles owner.
#[derive(Clone, Debug)]
pub struct AuthorizationCodeEffectRequest {
    pub intent: VerifiedExchangeIntent,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub code: SecretString,
    pub code_verifier: SecretString,
    pub redirect_uri: String,
    pub resource: Option<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
}

/// The one external effect. Implementations must perform at most one token
/// request and must never replay an uncertain outcome.
pub trait AuthorizationCodeEffect: Send + Sync {
    fn exchange(
        &self,
        request: AuthorizationCodeEffectRequest,
    ) -> impl Future<Output = Result<ProviderTokens, ProviderGrantError>> + Send;
}

/// Adapts a provider_grants authorization-code effect call into
/// [`AuthorizationCodeEffect`]. The closure must call the provider_grants
/// effect exactly once; it exists so this module does not depend on the
/// effect's not-yet-landed request type.
pub struct ProviderGrantCodeExchange<F> {
    dispatch: F,
}

impl<F> ProviderGrantCodeExchange<F> {
    pub fn new(dispatch: F) -> Self {
        Self { dispatch }
    }
}

impl<F, Fut> AuthorizationCodeEffect for ProviderGrantCodeExchange<F>
where
    F: Fn(AuthorizationCodeEffectRequest) -> Fut + Send + Sync,
    Fut: Future<Output = Result<ProviderTokens, ProviderGrantError>> + Send,
{
    async fn exchange(&self, request: AuthorizationCodeEffectRequest) -> Result<ProviderTokens, ProviderGrantError> {
        (self.dispatch)(request).await
    }
}

/// The token material and reviewed facts the stage lifecycle needs to write
/// the attempt-scoped staged bundle.
#[derive(Clone, Debug)]
pub struct StageAuthorizationCodeRequest {
    pub attempt_ref: AuthorizationAttemptRef,
    pub connector_release: ConnectorReleaseRef,
    pub provider_app: ProviderAppRef,
    pub issuer: String,
    pub resource: Option<String>,
    pub requested_scopes: Vec<String>,
    pub required_scopes: Vec<String>,
    pub scope_omission: ScopeOmission,
    pub tokens: ProviderTokens,
    pub operation_id: ExchangeOperationId,
}

/// The staged bundle facts returned to the connections service.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedAuthorizationCode {
    pub staged_secret_ref: SecretRef,
    pub bundle: TokenBundle,
}

impl StagedAuthorizationCode {
    /// The staged ref and the bundle's version ref must name the same version.
    pub fn is_consistent(&self) -> bool {
        self.bundle
            .secret_version_ref
            .as_option()
            .is_some_and(|version: &SecretVersionRef| {
                version.secret.as_option() == Some(&self.staged_secret_ref) && version.version > 0
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StageFailureError {
    #[error("the tenant key refused the stage write")]
    KeyDenied,
    #[error("the stage store is unavailable")]
    Unavailable,
    #[error("a stage already exists for this attempt")]
    Conflict,
    #[error("the stage lifecycle failed internally")]
    Internal,
}

pub use StageFailureError as StageFailure;

/// The stage lifecycle port. The concrete implementation owns the
/// attempt-keyed staged write; this module only hands it the exchange result.
pub trait AuthorizationCodeStage: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn stage(
        &self,
        request: StageAuthorizationCodeRequest,
    ) -> impl Future<Output = Result<StagedAuthorizationCode, Self::Error>> + Send;

    /// Metadata-only recovery read. It must not return token material.
    fn staged(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<Option<StagedAuthorizationCode>, Self::Error>> + Send;

    fn classify(&self, error: &Self::Error) -> StageFailure;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SealedMaterialOpenError {
    #[error("sealed material could not be opened")]
    Open,
    #[error("opened material is not UTF-8")]
    Encoding,
    #[error("opened material is empty")]
    Empty,
}

/// Opens callback code/state sealed by the connections service to the secrets
/// service xkey.
pub struct XkeySealedCodeOpener {
    service: XKey,
}

impl XkeySealedCodeOpener {
    pub fn from_seed(seed: &SecretString) -> Result<Self, crate::XkeySealerError> {
        Ok(Self {
            service: XKey::from_seed(seed.as_str()).map_err(|_| crate::XkeySealerError::NotACurveSeed)?,
        })
    }

    #[cfg(feature = "connector-authority")]
    pub(crate) fn public_key(&self) -> String {
        self.service.public_key()
    }

    fn open_with(&self, sealed: &[u8], sender: &RequesterXkey) -> Result<SecretString, SealedMaterialOpenError> {
        let opened = self
            .service
            .open(sealed, sender.key())
            .map_err(|_| SealedMaterialOpenError::Open)?;
        let opened = String::from_utf8(opened).map_err(|_| SealedMaterialOpenError::Encoding)?;
        SecretString::new(opened).map_err(|_| SealedMaterialOpenError::Empty)
    }
}

impl SealedAuthorizationCodeOpener for XkeySealedCodeOpener {
    type Error = SealedMaterialOpenError;

    async fn open(
        &self,
        caller: &AdmittedExchangeCaller,
        sealed_code: &[u8],
        sealed_state: &[u8],
    ) -> Result<OpenedAuthorizationCode, Self::Error> {
        Ok(OpenedAuthorizationCode {
            code: self.open_with(sealed_code, caller.sender_xkey())?,
            state: self.open_with(sealed_state, caller.sender_xkey())?,
        })
    }

    fn classify(&self, error: &Self::Error) -> OpenFailure {
        match error {
            SealedMaterialOpenError::Open | SealedMaterialOpenError::Encoding => OpenFailure::Denied,
            SealedMaterialOpenError::Empty => OpenFailure::Integrity,
        }
    }
}

/// Opens the capsule verifier sealed by the secrets service to the broker's
/// registered xkey.
pub struct XkeySealedVerifierOpener {
    broker: XKey,
    service_public: RequesterXkey,
}

impl XkeySealedVerifierOpener {
    pub fn from_seed(
        broker_seed: &SecretString,
        service_public: RequesterXkey,
    ) -> Result<Self, crate::XkeySealerError> {
        Ok(Self {
            broker: XKey::from_seed(broker_seed.as_str()).map_err(|_| crate::XkeySealerError::NotACurveSeed)?,
            service_public,
        })
    }

    #[cfg(feature = "connector-authority")]
    pub(crate) fn matches_recipient(&self, recipient: &RequesterXkey) -> bool {
        self.broker.public_key() == recipient.as_str()
    }
}

impl SealedVerifierOpener for XkeySealedVerifierOpener {
    type Error = SealedMaterialOpenError;

    async fn open(&self, sealed_verifier: &SealedValue) -> Result<SecretString, Self::Error> {
        let opened = self
            .broker
            .open(sealed_verifier.as_bytes(), self.service_public.key())
            .map_err(|_| SealedMaterialOpenError::Open)?;
        let opened = String::from_utf8(opened).map_err(|_| SealedMaterialOpenError::Encoding)?;
        SecretString::new(opened).map_err(|_| SealedMaterialOpenError::Empty)
    }

    fn classify(&self, error: &Self::Error) -> OpenFailure {
        match error {
            SealedMaterialOpenError::Open | SealedMaterialOpenError::Encoding | SealedMaterialOpenError::Empty => {
                OpenFailure::Integrity
            }
        }
    }
}
