//! OpenBao JWT and certificate authentication for one registration.
//!
//! The login calls are deliberately small and transport-injected: the
//! caller supplies an [`ExecuteHttp`] that already enforces the
//! registration's TLS, egress, and redirect policy. The returned token is
//! leased and must be cached or renewed by the caller.

use std::convert::Infallible;
use std::time::Duration;

use reqwest::{Request, StatusCode, Url};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::{ClientIdentity, ExecuteHttp, transit_api_url};

const MAX_LOGIN_RESPONSE_BYTES: usize = 65_536;
const MAX_JWT_ASSERTION_BYTES: usize = 65_536;

#[derive(Clone)]
pub struct OpenBaoLoginToken {
    token: Zeroizing<String>,
    lease: Duration,
    renewable: bool,
}

impl OpenBaoLoginToken {
    pub fn token(&self) -> &str {
        self.token.as_str()
    }

    pub fn lease(&self) -> Duration {
        self.lease
    }

    pub fn renewable(&self) -> bool {
        self.renewable
    }

    pub fn into_token(self) -> Zeroizing<String> {
        self.token
    }
}

impl std::fmt::Debug for OpenBaoLoginToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenBaoLoginToken")
            .field("token", &"[REDACTED]")
            .field("lease", &self.lease)
            .field("renewable", &self.renewable)
            .finish()
    }
}

#[derive(Clone)]
pub struct OpenBaoLoginClient<H> {
    http: H,
    timeout: Duration,
    namespace: Option<reqwest::header::HeaderValue>,
}

impl<H: ExecuteHttp> OpenBaoLoginClient<H> {
    pub fn new(http: H, timeout: Duration) -> Self {
        Self {
            http,
            timeout,
            namespace: None,
        }
    }

    pub fn with_namespace(mut self, namespace: Option<reqwest::header::HeaderValue>) -> Self {
        self.namespace = namespace;
        self
    }

    pub async fn jwt_login(
        &self,
        base_url: &Url,
        role: &str,
        assertion: &str,
    ) -> Result<OpenBaoLoginToken, OpenBaoLoginError<H::Error>> {
        validate_role(role)?;
        if assertion.is_empty()
            || assertion.len() > MAX_JWT_ASSERTION_BYTES
            || !assertion.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(OpenBaoLoginError::InvalidAssertion);
        }
        let url = login_url(base_url, "jwt")?;
        let body = Zeroizing::new(
            serde_json::to_vec(&JwtLoginRequest { role, jwt: assertion }).map_err(|_| OpenBaoLoginError::Encode)?,
        );
        self.login(url, body).await
    }

    pub async fn certificate_login(
        &self,
        base_url: &Url,
        role: &str,
    ) -> Result<OpenBaoLoginToken, OpenBaoLoginError<H::Error>> {
        validate_role(role)?;
        let url = login_url(base_url, "cert")?;
        let body = Zeroizing::new(
            serde_json::to_vec(&CertificateLoginRequest { name: role }).map_err(|_| OpenBaoLoginError::Encode)?,
        );
        self.login(url, body).await
    }

    async fn login(
        &self,
        url: Url,
        body: Zeroizing<Vec<u8>>,
    ) -> Result<OpenBaoLoginToken, OpenBaoLoginError<H::Error>> {
        let mut request = Request::new(reqwest::Method::POST, url);
        if let Some(namespace) = &self.namespace {
            request.headers_mut().insert("X-Vault-Namespace", namespace.clone());
        }
        request.headers_mut().insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        request.headers_mut().insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        *request.timeout_mut() = Some(self.timeout);
        *request.body_mut() = Some(bytes::Bytes::from_owner(body).into());

        let mut response = self.http.execute(request).await.map_err(OpenBaoLoginError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(OpenBaoLoginError::Rejected(status));
        }
        let mut body = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(OpenBaoLoginError::Body)? {
            if body.len() + chunk.len() > MAX_LOGIN_RESPONSE_BYTES {
                return Err(OpenBaoLoginError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let response: LoginResponse = serde_json::from_slice(&body).map_err(|_| OpenBaoLoginError::InvalidResponse)?;
        let auth = response.auth.ok_or(OpenBaoLoginError::InvalidResponse)?;
        let token = auth
            .client_token
            .filter(|token| !token.is_empty())
            .ok_or(OpenBaoLoginError::MissingToken)?;
        let lease = auth.lease_duration.ok_or(OpenBaoLoginError::InvalidResponse)?;
        Ok(OpenBaoLoginToken {
            token: Zeroizing::new(token),
            lease: Duration::from_secs(lease),
            renewable: auth.renewable,
        })
    }
}

fn login_url<E: std::error::Error + 'static>(base_url: &Url, method: &str) -> Result<Url, OpenBaoLoginError<E>> {
    transit_api_url(base_url, &["auth", method, "login"]).map_err(|_| OpenBaoLoginError::InvalidEndpoint)
}

fn validate_role<E: std::error::Error + 'static>(role: &str) -> Result<(), OpenBaoLoginError<E>> {
    if role.is_empty() || role.len() > 255 || role.chars().any(char::is_control) {
        return Err(OpenBaoLoginError::InvalidRole);
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct JwtLoginRequest<'a> {
    role: &'a str,
    jwt: &'a str,
}

#[derive(serde::Serialize)]
struct CertificateLoginRequest<'a> {
    name: &'a str,
}

#[derive(Debug, Deserialize)]
struct LoginResponse {
    auth: Option<LoginAuth>,
}

#[derive(Debug, Deserialize)]
struct LoginAuth {
    client_token: Option<String>,
    lease_duration: Option<u64>,
    #[serde(default)]
    renewable: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoLoginError<E: std::error::Error + 'static> {
    #[error("OpenBao login endpoint is invalid")]
    InvalidEndpoint,
    #[error("OpenBao authentication role is invalid")]
    InvalidRole,
    #[error("OpenBao JWT assertion is invalid")]
    InvalidAssertion,
    #[error("OpenBao login request encoding failed")]
    Encode,
    #[error("OpenBao login transport failed: {0}")]
    Transport(#[source] E),
    #[error("OpenBao login response body failed: {0}")]
    Body(#[source] reqwest::Error),
    #[error("OpenBao login response is too large")]
    ResponseTooLarge,
    #[error("OpenBao login returned an invalid response")]
    InvalidResponse,
    #[error("OpenBao rejected the login with status {0}")]
    Rejected(StatusCode),
    #[error("OpenBao login returned no client token")]
    MissingToken,
}

/// Supplies the workload's short-lived JWT assertion for one login. The
/// deployment implements this from its attested identity source (for example
/// a JWT-SVID from `trogon-workload-identity`), never from static
/// configuration.
pub trait JwtAssertionSource: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn assertion(&self) -> impl Future<Output = Result<Zeroizing<String>, Self::Error>> + Send;
}

/// Supplies the workload's short-lived client certificate and key for one
/// certificate login. The deployment implements this from its attested
/// identity source and must keep the private key out of configuration and
/// logs.
pub trait ClientIdentitySource: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn identity(&self) -> impl Future<Output = Result<ClientIdentity, Self::Error>> + Send;
}

#[derive(Clone)]
pub struct StaticJwtAssertion {
    assertion: Zeroizing<String>,
}

impl StaticJwtAssertion {
    pub fn new(assertion: impl Into<String>) -> Self {
        Self {
            assertion: Zeroizing::new(assertion.into()),
        }
    }
}

impl std::fmt::Debug for StaticJwtAssertion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StaticJwtAssertion([REDACTED])")
    }
}

impl JwtAssertionSource for StaticJwtAssertion {
    type Error = Infallible;

    async fn assertion(&self) -> Result<Zeroizing<String>, Self::Error> {
        Ok(self.assertion.clone())
    }
}

#[derive(Clone)]
pub struct StaticClientIdentity {
    identity: ClientIdentity,
}

impl StaticClientIdentity {
    pub fn new(identity: ClientIdentity) -> Self {
        Self { identity }
    }
}

impl std::fmt::Debug for StaticClientIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StaticClientIdentity([REDACTED])")
    }
}

impl ClientIdentitySource for StaticClientIdentity {
    type Error = Infallible;

    async fn identity(&self) -> Result<ClientIdentity, Self::Error> {
        Ok(self.identity.clone())
    }
}

#[cfg(test)]
mod tests;
