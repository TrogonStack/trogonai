//! Per-registration OpenBao credentials.
//!
//! The registration names a JWT or certificate authentication profile. This
//! module resolves a short-lived token through the deployment's trusted
//! identity source, caches it within its lease, and keeps validation and
//! data-plane credentials in distinct scopes. The transport factory is
//! separate so the same login logic can run over the constrained production
//! transport or a hermetic local fixture.
//!
//! The registration contract names no auth mount, so login uses the
//! conventional `auth/jwt` and `auth/cert` mounts. It also carries no
//! request/correlation id or audit sink; transport must attach those outside
//! this module.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use trogon_key_management_openbao::{
    ClientIdentity, ClientIdentitySource, DnsResolver, EgressPolicy, ExecuteHttp, JwtAssertionSource, OpenBaoEndpoint,
    OpenBaoHttpClient, OpenBaoLoginClient, OpenBaoLoginError, OpenBaoLoginToken, OpenBaoTransportError, TrustRoots,
};
use trogonai_proto::platform::key_custody::v1alpha1 as pb;
use zeroize::Zeroizing;

use super::{OpenBaoTokenScope, OpenBaoTokenSource};

pub const DEFAULT_OPENBAO_TOKEN_LEASE: Duration = Duration::from_secs(15 * 60);

type TokenWithIdentity = (Zeroizing<String>, Option<ClientIdentity>);
type TokenError<P, F> = OpenBaoRegistrationTokenError<
    <P as OpenBaoCredentialProvider>::Error,
    <F as OpenBaoAuthTransport>::Error,
    <<F as OpenBaoAuthTransport>::Http as ExecuteHttp>::Error,
>;

#[derive(Clone)]
pub enum OpenBaoRegistrationCredential {
    Jwt(Zeroizing<String>),
    Certificate(ClientIdentity),
}

impl std::fmt::Debug for OpenBaoRegistrationCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Jwt(_) => formatter.write_str("OpenBaoRegistrationCredential::Jwt([REDACTED])"),
            Self::Certificate(_) => formatter.write_str("OpenBaoRegistrationCredential::Certificate([REDACTED])"),
        }
    }
}

/// Resolves the credential for one registration's authentication profile.
/// The production implementation is
/// [`WorkloadIdentityCredentialProvider`], backed by the deployment's
/// attested workload identity.
pub trait OpenBaoCredentialProvider: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn credential(
        &self,
        access: &pb::OpenBaoTransitAccess,
    ) -> impl Future<Output = Result<OpenBaoRegistrationCredential, Self::Error>> + Send;
}

pub trait OpenBaoAuthTransport: Send + Sync {
    type Http: ExecuteHttp + Clone + Send + Sync + 'static;
    type Error: std::error::Error + Send + Sync + 'static;

    fn transport(
        &self,
        access: &pb::OpenBaoTransitAccess,
        identity: Option<ClientIdentity>,
    ) -> impl Future<Output = Result<Self::Http, Self::Error>> + Send;
}

impl<H> OpenBaoAuthTransport for H
where
    H: ExecuteHttp + Clone + Send + Sync + 'static,
{
    type Http = H;
    type Error = Infallible;

    async fn transport(
        &self,
        _access: &pb::OpenBaoTransitAccess,
        _identity: Option<ClientIdentity>,
    ) -> Result<Self::Http, Self::Error> {
        Ok(self.clone())
    }
}

/// Builds the constrained HTTPS transport for a registration's endpoint,
/// trust roots, egress policy, and DNS resolver.
#[derive(Clone)]
pub struct OpenBaoRegistrationTransport<R> {
    resolver: R,
    egress: Arc<dyn EgressPolicy>,
    timeout: Duration,
}

impl<R> OpenBaoRegistrationTransport<R> {
    pub fn new(resolver: R, egress: impl EgressPolicy + 'static, timeout: Duration) -> Self {
        Self {
            resolver,
            egress: Arc::new(egress),
            timeout,
        }
    }
}

impl<R> OpenBaoAuthTransport for OpenBaoRegistrationTransport<R>
where
    R: DnsResolver + Clone + Send + Sync + 'static,
{
    type Http = OpenBaoHttpClient;
    type Error = OpenBaoRegistrationTransportError;

    async fn transport(
        &self,
        access: &pb::OpenBaoTransitAccess,
        identity: Option<ClientIdentity>,
    ) -> Result<Self::Http, Self::Error> {
        let endpoint = access
            .endpoint
            .as_option()
            .ok_or(OpenBaoRegistrationTransportError::MissingEndpoint)?;
        let endpoint =
            OpenBaoEndpoint::parse(&endpoint.base_url).map_err(OpenBaoRegistrationTransportError::Endpoint)?;
        let trust_roots =
            TrustRoots::from_certificates(access.trust_roots.iter().map(|root| root.certificate.as_slice()))
                .map_err(OpenBaoRegistrationTransportError::TrustRoots)?;
        OpenBaoHttpClient::connect(
            &endpoint,
            trust_roots,
            self.egress.clone(),
            self.resolver.clone(),
            identity,
            self.timeout,
        )
        .await
        .map_err(OpenBaoRegistrationTransportError::Transport)
    }
}

#[derive(Clone)]
pub struct OpenBaoRegistrationTokenSource<P, F> {
    credentials: P,
    transport: F,
    timeout: Duration,
    max_lease: Duration,
    scope: OpenBaoTokenScope,
    cache: Arc<Mutex<HashMap<String, CachedToken>>>,
}

#[derive(Clone)]
struct CachedToken {
    token: Zeroizing<String>,
    identity: Option<ClientIdentity>,
    expires_at: Instant,
}

impl<P, F> OpenBaoRegistrationTokenSource<P, F> {
    pub fn validation(credentials: P, transport: F, timeout: Duration) -> Self {
        Self::scoped(credentials, transport, timeout, OpenBaoTokenScope::Validation)
    }

    pub fn data_plane(credentials: P, transport: F, timeout: Duration) -> Self {
        Self::scoped(credentials, transport, timeout, OpenBaoTokenScope::DataPlane)
    }

    fn scoped(credentials: P, transport: F, timeout: Duration, scope: OpenBaoTokenScope) -> Self {
        Self {
            credentials,
            transport,
            timeout,
            max_lease: DEFAULT_OPENBAO_TOKEN_LEASE,
            scope,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_max_lease(mut self, max_lease: Duration) -> Self {
        self.max_lease = max_lease;
        self
    }
}

impl<P, F> OpenBaoRegistrationTokenSource<P, F>
where
    P: OpenBaoCredentialProvider,
    F: OpenBaoAuthTransport,
{
    async fn token_for(&self, access: &pb::OpenBaoTransitAccess) -> Result<TokenWithIdentity, TokenError<P, F>> {
        let authentication = access
            .authentication
            .as_option()
            .ok_or(OpenBaoRegistrationTokenError::InvalidAccess)?;
        let method = authentication
            .method
            .as_ref()
            .ok_or(OpenBaoRegistrationTokenError::InvalidAccess)?;
        let cache_key = self.cache_key(access);
        if let Some(token) = self.cached(&cache_key)? {
            return Ok(token);
        }

        let credential = self
            .credentials
            .credential(access)
            .await
            .map_err(OpenBaoRegistrationTokenError::Credential)?;
        let endpoint = access
            .endpoint
            .as_option()
            .ok_or(OpenBaoRegistrationTokenError::InvalidAccess)?;
        let base_url = Url::parse(&endpoint.base_url).map_err(|_| OpenBaoRegistrationTokenError::InvalidAccess)?;

        let (identity, login) = match (method, credential) {
            (pb::open_bao_authentication::Method::Jwt(jwt), OpenBaoRegistrationCredential::Jwt(assertion)) => {
                let role = jwt
                    .role
                    .as_option()
                    .map(|role| role.value.clone())
                    .filter(|role| !role.is_empty())
                    .ok_or(OpenBaoRegistrationTokenError::InvalidAccess)?;
                (None, Login::Jwt { role, assertion })
            }
            (
                pb::open_bao_authentication::Method::Certificate(certificate),
                OpenBaoRegistrationCredential::Certificate(identity),
            ) => {
                let role = certificate
                    .role
                    .as_option()
                    .map(|role| role.value.clone())
                    .filter(|role| !role.is_empty())
                    .ok_or(OpenBaoRegistrationTokenError::InvalidAccess)?;
                (Some(identity), Login::Certificate { role })
            }
            _ => return Err(OpenBaoRegistrationTokenError::WrongCredentialKind),
        };

        let http = self
            .transport
            .transport(access, identity.clone())
            .await
            .map_err(OpenBaoRegistrationTokenError::Transport)?;
        let namespace = access
            .namespace
            .as_option()
            .map(|namespace| {
                reqwest::header::HeaderValue::from_str(&namespace.value)
                    .map_err(|_| OpenBaoRegistrationTokenError::InvalidAccess)
            })
            .transpose()?;
        let client = OpenBaoLoginClient::new(http, self.timeout).with_namespace(namespace);
        let token = match login {
            Login::Jwt { role, assertion } => client
                .jwt_login(&base_url, &role, assertion.as_str())
                .await
                .map_err(OpenBaoRegistrationTokenError::Login)?,
            Login::Certificate { role } => client
                .certificate_login(&base_url, &role)
                .await
                .map_err(OpenBaoRegistrationTokenError::Login)?,
        };
        self.admit(&token)?;
        let lease = token.lease();
        let token = token.into_token();
        self.store(cache_key, token.clone(), identity.clone(), lease)?;
        Ok((token, identity))
    }

    fn admit(&self, token: &OpenBaoLoginToken) -> Result<(), TokenError<P, F>> {
        let lease = token.lease();
        if lease.is_zero() {
            return Err(OpenBaoRegistrationTokenError::InvalidLease);
        }
        if lease > self.max_lease {
            return Err(OpenBaoRegistrationTokenError::LeaseTooLong {
                lease,
                max: self.max_lease,
            });
        }
        Ok(())
    }

    fn cache_key(&self, access: &pb::OpenBaoTransitAccess) -> String {
        let mut key = String::new();
        key.push_str(match self.scope {
            OpenBaoTokenScope::Unspecified => "unspecified",
            OpenBaoTokenScope::Validation => "validation",
            OpenBaoTokenScope::DataPlane => "data-plane",
        });
        if let Some(endpoint) = access.endpoint.as_option() {
            key.push('|');
            key.push_str(&endpoint.base_url);
        }
        if let Some(namespace) = access.namespace.as_option() {
            key.push('|');
            key.push_str(&namespace.value);
        }
        if let Some(authentication) = access.authentication.as_option()
            && let Some(method) = authentication.method.as_ref()
        {
            match method {
                pb::open_bao_authentication::Method::Jwt(jwt) => {
                    key.push_str("|jwt|");
                    if let Some(role) = jwt.role.as_option() {
                        key.push_str(&role.value);
                    }
                }
                pb::open_bao_authentication::Method::Certificate(certificate) => {
                    key.push_str("|certificate|");
                    if let Some(role) = certificate.role.as_option() {
                        key.push_str(&role.value);
                    }
                }
            }
        }
        for root in &access.trust_roots {
            key.push('|');
            key.push_str(&URL_SAFE_NO_PAD.encode(&root.certificate));
        }
        key
    }

    fn cached(&self, key: &str) -> Result<Option<TokenWithIdentity>, TokenError<P, F>> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| OpenBaoRegistrationTokenError::CachePoisoned)?;
        match cache.get(key) {
            Some(cached) if cached.expires_at > Instant::now() => {
                Ok(Some((cached.token.clone(), cached.identity.clone())))
            }
            Some(_) => {
                cache.remove(key);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    fn store(
        &self,
        key: String,
        token: Zeroizing<String>,
        identity: Option<ClientIdentity>,
        lease: Duration,
    ) -> Result<(), TokenError<P, F>> {
        let refresh_skew = std::cmp::min(Duration::from_secs(30), lease / 10);
        let usable_for = lease.saturating_sub(refresh_skew);
        let expires_at = Instant::now()
            .checked_add(usable_for)
            .ok_or(OpenBaoRegistrationTokenError::InvalidLease)?;
        self.cache
            .lock()
            .map_err(|_| OpenBaoRegistrationTokenError::CachePoisoned)?
            .insert(
                key,
                CachedToken {
                    token,
                    identity,
                    expires_at,
                },
            );
        Ok(())
    }
}

enum Login {
    Jwt { role: String, assertion: Zeroizing<String> },
    Certificate { role: String },
}

impl<P, F> OpenBaoTokenSource for OpenBaoRegistrationTokenSource<P, F>
where
    P: OpenBaoCredentialProvider,
    F: OpenBaoAuthTransport,
{
    type Error = TokenError<P, F>;

    fn scope(&self) -> OpenBaoTokenScope {
        self.scope
    }

    async fn token(&self, access: &pb::OpenBaoTransitAccess) -> Result<Zeroizing<String>, Self::Error> {
        self.token_for(access).await.map(|(token, _)| token)
    }

    async fn token_and_identity(&self, access: &pb::OpenBaoTransitAccess) -> Result<TokenWithIdentity, Self::Error> {
        self.token_for(access).await
    }
}

#[derive(Clone)]
pub struct WorkloadIdentityCredentialProvider<J, C> {
    jwt: J,
    certificate: C,
}

impl<J, C> WorkloadIdentityCredentialProvider<J, C> {
    pub fn new(jwt: J, certificate: C) -> Self {
        Self { jwt, certificate }
    }
}

impl<J, C> OpenBaoCredentialProvider for WorkloadIdentityCredentialProvider<J, C>
where
    J: JwtAssertionSource,
    C: ClientIdentitySource,
{
    type Error = WorkloadIdentityCredentialProviderError<J::Error, C::Error>;

    async fn credential(
        &self,
        access: &pb::OpenBaoTransitAccess,
    ) -> Result<OpenBaoRegistrationCredential, Self::Error> {
        let method = access
            .authentication
            .as_option()
            .and_then(|authentication| authentication.method.as_ref())
            .ok_or(WorkloadIdentityCredentialProviderError::InvalidAccess)?;
        match method {
            pb::open_bao_authentication::Method::Jwt(_) => self
                .jwt
                .assertion()
                .await
                .map(OpenBaoRegistrationCredential::Jwt)
                .map_err(WorkloadIdentityCredentialProviderError::Jwt),
            pb::open_bao_authentication::Method::Certificate(_) => self
                .certificate
                .identity()
                .await
                .map(OpenBaoRegistrationCredential::Certificate)
                .map_err(WorkloadIdentityCredentialProviderError::Certificate),
        }
    }
}

#[derive(Clone)]
pub struct StaticJwtCredential {
    assertion: Zeroizing<String>,
}

impl StaticJwtCredential {
    pub fn new(assertion: impl Into<String>) -> Self {
        Self {
            assertion: Zeroizing::new(assertion.into()),
        }
    }
}

impl std::fmt::Debug for StaticJwtCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StaticJwtCredential([REDACTED])")
    }
}

impl OpenBaoCredentialProvider for StaticJwtCredential {
    type Error = Infallible;

    async fn credential(
        &self,
        _access: &pb::OpenBaoTransitAccess,
    ) -> Result<OpenBaoRegistrationCredential, Self::Error> {
        Ok(OpenBaoRegistrationCredential::Jwt(self.assertion.clone()))
    }
}

#[derive(Clone)]
pub struct StaticCertificateCredential {
    identity: ClientIdentity,
}

impl StaticCertificateCredential {
    pub fn new(identity: ClientIdentity) -> Self {
        Self { identity }
    }
}

impl std::fmt::Debug for StaticCertificateCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StaticCertificateCredential([REDACTED])")
    }
}

impl OpenBaoCredentialProvider for StaticCertificateCredential {
    type Error = Infallible;

    async fn credential(
        &self,
        _access: &pb::OpenBaoTransitAccess,
    ) -> Result<OpenBaoRegistrationCredential, Self::Error> {
        Ok(OpenBaoRegistrationCredential::Certificate(self.identity.clone()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoRegistrationTransportError {
    #[error("registration is missing its OpenBao endpoint")]
    MissingEndpoint,
    #[error("invalid OpenBao endpoint: {0}")]
    Endpoint(#[source] OpenBaoTransportError),
    #[error("invalid OpenBao trust roots: {0}")]
    TrustRoots(#[source] OpenBaoTransportError),
    #[error("OpenBao transport construction failed: {0}")]
    Transport(#[source] OpenBaoTransportError),
}

#[derive(Debug, thiserror::Error)]
pub enum WorkloadIdentityCredentialProviderError<JwtError, CertificateError>
where
    JwtError: std::error::Error + 'static,
    CertificateError: std::error::Error + 'static,
{
    #[error("OpenBao access has no authentication method")]
    InvalidAccess,
    #[error("JWT identity source failed: {0}")]
    Jwt(#[source] JwtError),
    #[error("certificate identity source failed: {0}")]
    Certificate(#[source] CertificateError),
}

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoRegistrationTokenError<CredentialError, TransportError, HttpError>
where
    CredentialError: std::error::Error + 'static,
    TransportError: std::error::Error + 'static,
    HttpError: std::error::Error + 'static,
{
    #[error("OpenBao access configuration is incomplete")]
    InvalidAccess,
    #[error("OpenBao credential resolution failed: {0}")]
    Credential(#[source] CredentialError),
    #[error("OpenBao authentication transport failed: {0}")]
    Transport(#[source] TransportError),
    #[error("OpenBao login failed: {0}")]
    Login(#[source] OpenBaoLoginError<HttpError>),
    #[error("OpenBao credential kind does not match the registration authentication method")]
    WrongCredentialKind,
    #[error("OpenBao issued a token without a usable lease")]
    InvalidLease,
    #[error("OpenBao token lease {lease:?} exceeds the configured maximum {max:?}")]
    LeaseTooLong { lease: Duration, max: Duration },
    #[error("OpenBao token cache lock is poisoned")]
    CachePoisoned,
}
