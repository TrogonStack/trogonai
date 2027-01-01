//! Provider protocol effects for the native Connector Credential Broker.
//!
//! The broker's custody workflows decide *whether* a provider call may happen
//! and write the intent before any byte leaves the process. This module owns
//! the typed HTTP effects those workflows dispatch: OAuth authorization-code
//! redemption and refresh, client credentials, delegated token exchange, and
//! app-installation minting. It never reads a secret, selects a `SecretRef`, or chooses an
//! endpoint: custody hands in the material and the pinned release values.
//!
//! Every effect runs at most once. A timeout, a lost response, or a malformed
//! success after the request may have left the process is reported as an
//! uncertain outcome and is never replayed here. The caller settles it from
//! the write-ahead intent, as ADR#0095 Decision 3 requires.

use std::time::Duration;
mod app_installation;
mod authorization_code;
mod client_credentials;
mod egress;
mod oauth_wire;
mod refresh;
mod token_exchange;

#[cfg(test)]
pub(crate) mod test_support_tests;
#[cfg(test)]
mod tests;

pub use app_installation::{
    AppInstallationRequest, AppInstallationToken, InstallationMintProfile, installation_mint_profile_from_release,
};
pub use authorization_code::AuthorizationCodeRequest;
pub use client_credentials::ClientCredentialsRequest;
pub use egress::{
    EgressError, EgressPolicy, ProviderAuthorization, ProviderHttp, ProviderHttpError, ProviderHttpRequest,
    ProviderHttpResponse, ProviderRequestBody, ReqwestProviderHttp, TokenEndpoint,
};
pub(crate) use oauth_wire::TOKEN_REQUEST_TIMEOUT;
pub use oauth_wire::{
    AccessExpiryPolicy, BearerTypeSource, LifetimeEncoding, LifetimeField, OAuthResponseMapping, OAuthResponseSpec,
    RequestBuildError, ScopeEncoding, ScopeField, ScopeNormalization, ScopeSeparator,
};
pub use refresh::RefreshRequest;
pub use token_exchange::{ActorToken, ExchangeAssertionKind, JwtBearerRequest, TokenExchangeRequest};

use std::time::SystemTime;

use trogon_std::SecretString;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AccessExpiry;
use trogonai_secrets_credentials_proto::v1alpha1::TokenEndpointError;

/// The provider operation a write-ahead intent authorizes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderOperation {
    AuthorizationCode,
    Refresh,
    ClientCredentials,
    TokenExchange,
    JwtBearer,
    AppInstallation,
}

/// Proof that custody verified and durably recorded the operation before the
/// provider effect. Only custody constructs this, after its write-ahead
/// append; an effect also checks the operation kind, so a refresh intent
/// cannot be spent on an exchange.
#[derive(Debug, Eq, PartialEq)]
pub struct VerifiedWriteAheadIntent {
    operation_id: String,
    operation: ProviderOperation,
}

impl VerifiedWriteAheadIntent {
    #[allow(dead_code)]
    pub(crate) fn from_custody(operation_id: impl Into<String>, operation: ProviderOperation) -> Self {
        Self {
            operation_id: operation_id.into(),
            operation,
        }
    }

    #[must_use]
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    #[must_use]
    pub fn operation(&self) -> ProviderOperation {
        self.operation
    }

    fn require(&self, expected: ProviderOperation) -> Result<(), ProviderGrantError> {
        if self.operation == expected {
            Ok(())
        } else {
            Err(ProviderGrantError::IntentMismatch {
                expected,
                actual: self.operation,
            })
        }
    }
}

/// How the client authenticates at the token endpoint. Secret material is
/// supplied by custody for this one call and is never retained.
#[derive(Clone, Debug)]
pub enum ClientAuthentication {
    None {
        client_id: Option<String>,
    },
    ClientSecretBasic {
        client_id: String,
        client_secret: SecretString,
    },
    ClientSecretPost {
        client_id: String,
        client_secret: SecretString,
    },
    PrivateKeyJwt {
        client_id: String,
        assertion: SecretString,
    },
}

impl ClientAuthentication {
    pub(crate) fn validate(&self) -> Result<(), oauth_wire::RequestBuildError> {
        let valid = match self {
            Self::None { client_id } => client_id.as_ref().is_none_or(|client_id| !client_id.is_empty()),
            Self::ClientSecretBasic { client_id, .. }
            | Self::ClientSecretPost { client_id, .. }
            | Self::PrivateKeyJwt { client_id, .. } => !client_id.is_empty(),
        };
        if valid {
            Ok(())
        } else {
            Err(oauth_wire::RequestBuildError::InvalidFixedParameter(
                "client_id".to_owned(),
            ))
        }
    }
}

/// The non-secret result of a successful token endpoint call.
#[derive(Clone, Debug)]
pub struct ProviderTokens {
    pub access_token: SecretString,
    pub refresh_token: Option<SecretString>,
    pub access_expiry: AccessExpiry,
    pub refresh_token_expires_at: Option<SystemTime>,
    pub earliest_refresh_at: Option<SystemTime>,
    /// `None` means the provider omitted scope; custody applies the release's
    /// omission rule. It never means "no scope".
    pub granted_scope: Option<Vec<String>>,
    /// RFC 8693 `issued_token_type`, when the profile requires it.
    pub issued_token_type: Option<String>,
}

/// A definite provider refusal. No usable credential was issued, and the
/// request must not be retried as-is unless the variant says so.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProviderRefusalError {
    #[error("the provider rejected the grant as invalid or expired")]
    InvalidGrant,
    #[error("the provider rejected the client authentication")]
    ClientAuthentication,
    #[error("the provider rate limited the request")]
    RateLimited { retry_after: Option<Duration> },
    #[error("the provider rejected the token request: {error:?}")]
    Rejected { error: TokenEndpointError },
    #[error("the provider response could not be accepted")]
    InvalidResponse,
}

pub use ProviderRefusalError as ProviderRefusal;

/// Why a provider call has no definite result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UncertaintyReason {
    /// No response arrived, or it arrived incomplete.
    NoResponse,
    /// The provider returned a server error after receiving the request.
    ServerError(u16),
    /// The response status does not establish settlement for this request.
    UnexpectedStatus(u16),
    /// A success body was malformed after the provider may have acted.
    MalformedSuccess,
    /// The response exceeded the bounded control-response size.
    ResponseTooLarge,
}

/// The request may have reached the provider. `replay_safe` is true only for
/// operations whose provider contract permits repeating the same request
/// (client credentials and app-installation minting). It is never true for a
/// rotating refresh token or a consumptive exchange assertion.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("provider outcome is unknown ({reason:?}, replay_safe={replay_safe})")]
pub struct ProviderUncertaintyError {
    pub reason: UncertaintyReason,
    pub replay_safe: bool,
}

pub use ProviderUncertaintyError as ProviderUncertainty;

#[derive(Debug, thiserror::Error)]
pub enum ProviderGrantError {
    #[error("the write-ahead intent authorizes {actual:?}, not {expected:?}")]
    IntentMismatch {
        expected: ProviderOperation,
        actual: ProviderOperation,
    },
    #[error("the provider endpoint is not an approved HTTPS endpoint")]
    Endpoint(#[source] egress::EgressError),
    #[error("the provider request is invalid: {0}")]
    InvalidRequest(#[source] oauth_wire::RequestBuildError),
    #[error("the provider could not be reached before the request was sent")]
    Unreachable(#[source] egress::ProviderHttpError),
    #[error("the provider refused the request")]
    Refused(#[source] ProviderRefusal),
    #[error("the provider outcome is unknown")]
    OutcomeUnknown(#[source] ProviderUncertainty),
    #[error("unsupported provider method: {0}")]
    UnsupportedMethod(&'static str),
}

impl From<oauth_wire::RequestBuildError> for ProviderGrantError {
    fn from(value: oauth_wire::RequestBuildError) -> Self {
        Self::InvalidRequest(value)
    }
}

/// The provider effects custody dispatches after its write-ahead commit.
#[derive(Clone)]
pub struct ProviderGrantEffects<H> {
    http: H,
    clock: std::sync::Arc<dyn Fn() -> SystemTime + Send + Sync>,
}

impl<H: ProviderHttp> ProviderGrantEffects<H> {
    #[must_use]
    pub fn new(http: H, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        Self {
            http,
            clock: std::sync::Arc::new(clock),
        }
    }

    #[must_use]
    pub fn with_epoch_clock(http: H, clock: impl trogon_std::time::EpochClock) -> Self {
        let clock = std::sync::Arc::new(clock);
        Self {
            http,
            clock: std::sync::Arc::new(move || clock.system_time()),
        }
    }

    fn now(&self) -> SystemTime {
        (self.clock)()
    }
}
