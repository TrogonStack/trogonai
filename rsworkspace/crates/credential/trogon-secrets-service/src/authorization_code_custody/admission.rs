use std::future::Future;
use std::time::SystemTime;

use trogon_credential_domain::RuntimeServiceId;
use trogon_std::EpochClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptRef, CanonicalResourceUri, ConnectorReleaseRef, ProviderAppRef,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{AuthorizationAttemptPhase, AuthorizationRequest};
use trogonai_connections_proto::catalog::v1alpha1::{PkceRequirement, ScopeOmission};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1::ExchangeAuthorizationCodeRequest;

use crate::broker::admission::UnavailableFacts;
use crate::capsule::{CapsuleRegistryError, CapsuleServiceRegistry};
use crate::provider_grants::{ClientAuthentication, OAuthResponseSpec, TokenEndpoint};
use crate::{ReleaseCaller, RequesterXkey, TenantAccount};

/// The authenticated caller of `SecretExchangeService.ExchangeAuthorizationCode`,
/// read from the subject it arrived on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExchangeCaller {
    tenant: TenantAccount,
    service: RuntimeServiceId,
}

impl ExchangeCaller {
    /// Reads
    /// `{tenant}.secrets.v1.service.{id}.SecretExchangeService.ExchangeAuthorizationCode`.
    pub fn from_subject(subject: &str) -> Result<Self, ExchangeCallerError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [
            tenant,
            "secrets",
            "v1",
            kind,
            id,
            "SecretExchangeService",
            "ExchangeAuthorizationCode",
        ] = tokens[..]
        else {
            return Err(ExchangeCallerError::OutsideEndpoint);
        };
        let caller = ReleaseCaller::from_route_tokens(tenant, kind, id).map_err(ExchangeCallerError::Caller)?;
        Ok(Self {
            tenant: caller.tenant().clone(),
            service: caller.runtime_service().clone(),
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExchangeCallerError {
    #[error("subject does not name the authorization-code exchange endpoint")]
    OutsideEndpoint,
    #[error("subject does not name a service caller")]
    Caller(#[from] crate::ReleaseCallerError),
}

/// The registered connections-service caller and the xkey it seals callback
/// material with. The xkey comes from registration, never from the request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmittedExchangeCaller {
    caller: ExchangeCaller,
    sender_xkey: RequesterXkey,
}

impl AdmittedExchangeCaller {
    pub fn new(caller: ExchangeCaller, sender_xkey: RequesterXkey) -> Self {
        Self { caller, sender_xkey }
    }

    pub fn caller(&self) -> &ExchangeCaller {
        &self.caller
    }

    pub fn tenant(&self) -> &TenantAccount {
        self.caller.tenant()
    }

    pub fn service(&self) -> &RuntimeServiceId {
        self.caller.service()
    }

    pub fn sender_xkey(&self) -> &RequesterXkey {
        &self.sender_xkey
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CallerAdmissionError {
    #[error("the exchange caller is not the registered connections service")]
    Denied,
    #[error("the caller registry is unavailable")]
    Unavailable,
}

/// Resolves the registered connections-service caller for one tenant.
pub trait ExchangeCallerRegistry: Send + Sync {
    fn admit(
        &self,
        caller: &ExchangeCaller,
    ) -> impl Future<Output = Result<AdmittedExchangeCaller, CallerAdmissionError>> + Send;
}

/// Admits the registered connections service and supplies its callback sender
/// key from the same registration read.
pub struct RegisteredExchangeCallers<R> {
    registry: R,
}

impl<R> RegisteredExchangeCallers<R> {
    pub fn new(registry: R) -> Self {
        Self { registry }
    }
}

impl<R: CapsuleServiceRegistry> ExchangeCallerRegistry for RegisteredExchangeCallers<R> {
    async fn admit(&self, caller: &ExchangeCaller) -> Result<AdmittedExchangeCaller, CallerAdmissionError> {
        let registration = self
            .registry
            .connections_service(caller.tenant())
            .await
            .map_err(|error| match error {
                CapsuleRegistryError::NotFound => CallerAdmissionError::Denied,
                CapsuleRegistryError::Unavailable => CallerAdmissionError::Unavailable,
            })?;
        if registration.service() != caller.service() {
            return Err(CallerAdmissionError::Denied);
        }
        let xkey = registration
            .callback_sender_xkey()
            .ok_or(CallerAdmissionError::Unavailable)?;
        Ok(AdmittedExchangeCaller::new(caller.clone(), xkey.clone()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AttemptSourceError {
    #[error("the authorization attempt history is unavailable")]
    Unavailable,
}

/// Reads the authoritative attempt fold. The implementation must scope the
/// read to `tenant`; an attempt outside it is indistinguishable from unknown.
pub trait AuthorizationAttemptSource: Send + Sync {
    fn load(
        &self,
        tenant: &TenantAccount,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<Option<AuthorizationAttempt>, AttemptSourceError>> + Send;
}

/// The reviewed token-endpoint facts for one code exchange, resolved from the
/// pinned ConnectorRelease and ProviderApp. None of it is caller-selected.
#[derive(Clone, Debug)]
pub struct ReviewedCodeExchangeProfile {
    pub connector_release: ConnectorReleaseRef,
    pub provider_app: ProviderAppRef,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub response: OAuthResponseSpec,
    pub fixed_parameters: Vec<(String, String)>,
    pub issuer: String,
    pub scope_omission: ScopeOmission,
    pub pkce: PkceRequirement,
    pub refresh_optional: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProfileSourceError {
    #[error("the reviewed code-exchange profile is unavailable")]
    Unavailable,
    #[error("the pinned release and app do not admit an authorization-code exchange")]
    Invalid,
}

/// Resolves the reviewed provider profile for the exact pinned release, app
/// and attempt request.
pub trait CodeExchangeProfileSource: Send + Sync {
    fn profile(
        &self,
        tenant: &TenantAccount,
        connector_release: &ConnectorReleaseRef,
        provider_app: &ProviderAppRef,
        request: &AuthorizationRequest,
    ) -> impl Future<Output = Result<ReviewedCodeExchangeProfile, ProfileSourceError>> + Send;
}

impl ExchangeCallerRegistry for UnavailableFacts {
    async fn admit(&self, _caller: &ExchangeCaller) -> Result<AdmittedExchangeCaller, CallerAdmissionError> {
        Err(CallerAdmissionError::Unavailable)
    }
}

impl AuthorizationAttemptSource for UnavailableFacts {
    async fn load(
        &self,
        _tenant: &TenantAccount,
        _attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<AuthorizationAttempt>, AttemptSourceError> {
        Err(AttemptSourceError::Unavailable)
    }
}

impl CodeExchangeProfileSource for UnavailableFacts {
    async fn profile(
        &self,
        _tenant: &TenantAccount,
        _connector_release: &ConnectorReleaseRef,
        _provider_app: &ProviderAppRef,
        _request: &AuthorizationRequest,
    ) -> Result<ReviewedCodeExchangeProfile, ProfileSourceError> {
        Err(ProfileSourceError::Unavailable)
    }
}

/// The exact authority one exchange may use.
#[derive(Clone, Debug)]
pub struct AdmittedAuthorizationCodeExchange {
    caller: AdmittedExchangeCaller,
    attempt: AuthorizationAttempt,
    profile: ReviewedCodeExchangeProfile,
}

impl AdmittedAuthorizationCodeExchange {
    pub fn new(
        caller: AdmittedExchangeCaller,
        attempt: AuthorizationAttempt,
        profile: ReviewedCodeExchangeProfile,
    ) -> Self {
        Self {
            caller,
            attempt,
            profile,
        }
    }

    pub fn caller(&self) -> &AdmittedExchangeCaller {
        &self.caller
    }

    pub fn attempt(&self) -> &AuthorizationAttempt {
        &self.attempt
    }

    pub fn profile(&self) -> &ReviewedCodeExchangeProfile {
        &self.profile
    }

    pub fn attempt_ref(&self) -> AuthorizationAttemptRef {
        AuthorizationAttemptRef {
            attempt_id: self.attempt.attempt_id.clone(),
            resource_parent: self.attempt.resource_parent.clone(),
        }
    }

    pub fn capsule_ref(&self) -> Option<&SecretRef> {
        self.attempt.capsule_ref.as_option()
    }

    pub fn redirect_uri(&self) -> Option<&str> {
        self.attempt
            .request
            .as_option()
            .and_then(|request| request.redirect_uri.as_option())
            .map(|redirect_uri| redirect_uri.value.as_str())
    }

    pub fn resource(&self) -> Option<&CanonicalResourceUri> {
        self.attempt
            .request
            .as_option()
            .and_then(|request| request.resource.as_option())
    }

    pub fn requested_scopes(&self) -> Vec<String> {
        self.attempt
            .request
            .as_option()
            .and_then(|request| request.authority.as_option())
            .map(|authority| {
                authority
                    .required_scopes
                    .iter()
                    .chain(authority.optional_scopes.iter())
                    .map(|scope| scope.value.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn required_scopes(&self) -> Vec<String> {
        self.attempt
            .request
            .as_option()
            .and_then(|request| request.authority.as_option())
            .map(|authority| {
                authority
                    .required_scopes
                    .iter()
                    .map(|scope| scope.value.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionDenial {
    Denied,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AuthorizationCodeAdmissionError {
    #[error("the exchange caller is not admitted")]
    CallerDenied,
    #[error("an authoritative exchange source is unavailable")]
    Unavailable,
    #[error("the attempt, request, or reviewed profile does not bind this exchange")]
    Denied,
}

/// Verifies the exact attempt, request, app and reviewed profile for one
/// exchange. Every authority comes from an owning source; request fields only
/// select the facts and must equal them.
pub struct AuthorizationCodeAdmissionVerifier<R, A, P, C> {
    callers: R,
    attempts: A,
    profiles: P,
    clock: C,
}

impl<R, A, P, C> AuthorizationCodeAdmissionVerifier<R, A, P, C> {
    pub fn new(callers: R, attempts: A, profiles: P, clock: C) -> Self {
        Self {
            callers,
            attempts,
            profiles,
            clock,
        }
    }
}

impl<R, A, P, C> AuthorizationCodeAdmissionVerifier<R, A, P, C>
where
    R: ExchangeCallerRegistry,
    A: AuthorizationAttemptSource,
    P: CodeExchangeProfileSource,
    C: EpochClock,
{
    pub async fn admit(
        &self,
        caller: &ExchangeCaller,
        request: &ExchangeAuthorizationCodeRequest,
    ) -> Result<AdmittedAuthorizationCodeExchange, AuthorizationCodeAdmissionError> {
        let caller = self.callers.admit(caller).await.map_err(|error| match error {
            CallerAdmissionError::Denied => AuthorizationCodeAdmissionError::CallerDenied,
            CallerAdmissionError::Unavailable => AuthorizationCodeAdmissionError::Unavailable,
        })?;
        let attempt_ref = request
            .attempt_ref
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let attempt = self
            .attempts
            .load(caller.tenant(), attempt_ref)
            .await
            .map_err(|_| AuthorizationCodeAdmissionError::Unavailable)?
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        self.verify(request, &attempt)?;
        let target = attempt
            .target
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let attempt_request = attempt
            .request
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let connector_release = target
            .connector_release
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let provider_app = target
            .provider_app
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let profile = self
            .profiles
            .profile(caller.tenant(), connector_release, provider_app, attempt_request)
            .await
            .map_err(|error| match error {
                ProfileSourceError::Unavailable => AuthorizationCodeAdmissionError::Unavailable,
                ProfileSourceError::Invalid => AuthorizationCodeAdmissionError::Denied,
            })?;
        if &profile.connector_release != connector_release || &profile.provider_app != provider_app {
            return Err(AuthorizationCodeAdmissionError::Denied);
        }
        if profile.pkce != PkceRequirement::S256 {
            return Err(AuthorizationCodeAdmissionError::Denied);
        }
        let origin = attempt
            .exchange_origin
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let port = profile
            .token_endpoint
            .as_url()
            .port_or_known_default()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        if profile.token_endpoint.host() != origin.host || u32::from(port) != origin.port || origin.port == 0 {
            return Err(AuthorizationCodeAdmissionError::Denied);
        }
        Ok(AdmittedAuthorizationCodeExchange::new(caller, attempt, profile))
    }

    fn verify(
        &self,
        request: &ExchangeAuthorizationCodeRequest,
        attempt: &AuthorizationAttempt,
    ) -> Result<(), AuthorizationCodeAdmissionError> {
        let attempt_ref = request
            .attempt_ref
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        if attempt.attempt_id.as_option() != attempt_ref.attempt_id.as_option()
            || attempt.resource_parent.as_option() != attempt_ref.resource_parent.as_option()
            || attempt.phase.as_known() != Some(AuthorizationAttemptPhase::Exchanging)
        {
            return Err(AuthorizationCodeAdmissionError::Denied);
        }
        let expires_at = attempt
            .expires_at
            .as_option()
            .cloned()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let expires_at = SystemTime::try_from(expires_at).map_err(|_| AuthorizationCodeAdmissionError::Denied)?;
        if expires_at <= self.clock.system_time() {
            return Err(AuthorizationCodeAdmissionError::Denied);
        }
        let target = attempt
            .target
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        let attempt_request = attempt
            .request
            .as_option()
            .ok_or(AuthorizationCodeAdmissionError::Denied)?;
        if target.connector_release.as_option() != request.connector_release.as_option()
            || target.provider_app.as_option() != request.provider_app.as_option()
            || target.resource_parent.as_option() != attempt.resource_parent.as_option()
            || attempt.capsule_ref.as_option() != request.capsule_ref.as_option()
            || attempt_request.redirect_uri.as_option().map(|uri| &uri.value) != Some(&request.redirect_uri)
            || request.redirect_uri.is_empty()
            || attempt_request.resource.as_option() != request.resource.as_option()
            || attempt_request
                .discovery
                .as_option()
                .and_then(|discovery| discovery.authorization_server_metadata_digest.as_option())
                != request.authorization_server_metadata_digest.as_option()
            || request.xkey_sealed_code.is_empty()
            || request.xkey_sealed_state.is_empty()
        {
            return Err(AuthorizationCodeAdmissionError::Denied);
        }
        Ok(())
    }
}

/// The production-facing admission port. A caller that cannot answer fails
/// closed.
pub trait AuthorizationCodeAdmission: Send + Sync {
    fn admit(
        &self,
        caller: &ExchangeCaller,
        request: &ExchangeAuthorizationCodeRequest,
    ) -> impl Future<Output = Result<AdmittedAuthorizationCodeExchange, AdmissionDenial>> + Send;
}

impl<R, A, P, C> AuthorizationCodeAdmission for AuthorizationCodeAdmissionVerifier<R, A, P, C>
where
    R: ExchangeCallerRegistry,
    A: AuthorizationAttemptSource,
    P: CodeExchangeProfileSource,
    C: EpochClock,
{
    async fn admit(
        &self,
        caller: &ExchangeCaller,
        request: &ExchangeAuthorizationCodeRequest,
    ) -> Result<AdmittedAuthorizationCodeExchange, AdmissionDenial> {
        AuthorizationCodeAdmissionVerifier::admit(self, caller, request)
            .await
            .map_err(|error| match error {
                AuthorizationCodeAdmissionError::Unavailable => AdmissionDenial::Unavailable,
                AuthorizationCodeAdmissionError::CallerDenied | AuthorizationCodeAdmissionError::Denied => {
                    AdmissionDenial::Denied
                }
            })
    }
}
