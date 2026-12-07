mod auth;
mod data;
mod management;
mod model;
#[cfg(test)]
mod tests;

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};

use self::auth::ManagementAuthentication;
pub use self::model::{CreateRequest, ExecOutput, ExecRequest, Sandbox, SandboxId, SandboxIdentity, SandboxStatus};

const CLOUD_MANAGEMENT_BASE: &str = "https://connect.docker.com/sandboxes";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const CONTROL_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("invalid Docker Sandboxes API origin")]
    InvalidOrigin,
    #[error("invalid Docker Sandboxes API credential")]
    InvalidCredential,
    #[error("invalid Docker Sandboxes API request")]
    InvalidRequest,
    #[error("invalid Docker Sandboxes resource ID")]
    InvalidId,
    #[error("Docker Sandboxes resource was absent")]
    NotFound,
    #[error("Docker Sandboxes guest file was absent")]
    GuestFileNotFound,
    #[error("Docker Sandboxes resource is not ready")]
    NotReady,
    #[error("Docker Sandboxes endpoint does not support the operation")]
    Unsupported,
    #[error("Docker Sandboxes endpoint failed trust or sandbox binding checks")]
    UnsafeEndpoint,
    #[error("Docker Sandboxes endpoint credential failed sandbox, audience, or permission binding")]
    CredentialBinding,
    #[error("Docker Sandboxes responded for a different sandbox or ownership identity")]
    IdentityMismatch,
    #[error("Docker Sandboxes returned multiple resources with the same ownership identity")]
    AmbiguousOwnership,
    #[error("Docker Sandboxes response did not match the API contract")]
    InvalidResponse,
    #[error("Docker Sandboxes response exceeded the byte limit")]
    ResponseTooLarge,
    #[error("Docker Hub access-token exchange transport failed")]
    TokenExchangeTransport,
    #[error("Docker Hub access-token exchange returned HTTP {0}")]
    TokenExchangeHttp(StatusCode),
    #[error("Docker Hub access-token exchange returned an invalid or expired credential")]
    TokenExchangeResponse,
    #[error("Docker Sandboxes HTTP transport failed")]
    Transport,
    #[error("Docker Sandboxes request timed out")]
    Timeout,
    #[error("Docker Sandboxes exec timed out after possible submission")]
    ExecTimeout,
    #[error("Docker Sandboxes exec outcome could not be confirmed after possible submission")]
    ExecUncertain,
    #[error("Docker Sandboxes returned HTTP {0}")]
    Http(StatusCode),
}

impl ApiError {
    pub fn create_may_have_succeeded(&self) -> bool {
        !matches!(
            self,
            Self::InvalidRequest
                | Self::InvalidOrigin
                | Self::TokenExchangeTransport
                | Self::TokenExchangeHttp(_)
                | Self::TokenExchangeResponse
                | Self::NotFound
                | Self::Unsupported
                | Self::Http(
                    StatusCode::BAD_REQUEST
                        | StatusCode::UNAUTHORIZED
                        | StatusCode::FORBIDDEN
                        | StatusCode::METHOD_NOT_ALLOWED
                        | StatusCode::PAYLOAD_TOO_LARGE
                        | StatusCode::UNSUPPORTED_MEDIA_TYPE
                        | StatusCode::UNPROCESSABLE_ENTITY
                )
        )
    }
}

impl From<reqwest::Error> for ApiError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport
        }
    }
}

#[derive(Clone)]
pub struct CloudApi {
    http: Client,
    base: Url,
    management_authentication: ManagementAuthentication,
    owner_fingerprint: String,
    endpoint_trust: EndpointTrust,
}

#[derive(Clone)]
enum EndpointTrust {
    Exact(Url),
    Subdomains(Url),
}

impl CloudApi {
    pub fn with_docker_pat(docker_id: &str, pat: &str, endpoint_origin: Url) -> Result<Self, ApiError> {
        Self::configured(docker_id, pat, EndpointTrust::Exact(endpoint_origin))
    }

    pub fn with_docker_pat_endpoint_subdomains(
        docker_id: &str,
        pat: &str,
        endpoint_domain: Url,
    ) -> Result<Self, ApiError> {
        Self::configured(docker_id, pat, EndpointTrust::Subdomains(endpoint_domain))
    }

    fn configured(docker_id: &str, pat: &str, endpoint_trust: EndpointTrust) -> Result<Self, ApiError> {
        let base = Url::parse(CLOUD_MANAGEMENT_BASE).map_err(|_| ApiError::InvalidOrigin)?;
        let management_authentication = ManagementAuthentication::docker_pat(docker_id, pat)?;
        let url = endpoint_trust.url();
        validate_https(url)?;
        if url.path() != "/" {
            return Err(ApiError::InvalidOrigin);
        }
        if matches!(endpoint_trust, EndpointTrust::Subdomains(_)) && !url.domain().is_some_and(valid_dns_suffix) {
            return Err(ApiError::InvalidOrigin);
        }
        Ok(Self {
            http: make_client()?,
            base,
            management_authentication,
            owner_fingerprint: owner_fingerprint(docker_id),
            endpoint_trust,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_fixture(base: Url, endpoint_origin: Url) -> Result<Self, ApiError> {
        Ok(Self {
            http: make_client()?,
            base,
            management_authentication: ManagementAuthentication::Fixture(bearer("mock-management")?),
            owner_fingerprint: owner_fingerprint("fixture-user"),
            endpoint_trust: EndpointTrust::Exact(endpoint_origin),
        })
    }

    pub(crate) fn owner_fingerprint(&self) -> &str {
        &self.owner_fingerprint
    }

    fn management(&self, method: Method, segments: &[&str]) -> Result<RequestBuilder, ApiError> {
        Ok(self
            .http
            .request(method, append_segments(&self.base, segments)?)
            .timeout(CONTROL_TIMEOUT))
    }

    async fn send_management(&self, request: RequestBuilder) -> Result<Response, ApiError> {
        let token = self.management_authentication.access_token(&self.http).await?;
        let response = request.header(AUTHORIZATION, token.clone()).send().await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.management_authentication.invalidate(&token).await;
        }
        Ok(response)
    }
}

impl EndpointTrust {
    fn url(&self) -> &Url {
        match self {
            Self::Exact(url) | Self::Subdomains(url) => url,
        }
    }

    fn permits(&self, endpoint: &Url) -> bool {
        let trusted = self.url();
        match self {
            Self::Exact(_) => trusted.origin() == endpoint.origin(),
            Self::Subdomains(_) => {
                trusted.scheme() == endpoint.scheme()
                    && trusted.port_or_known_default() == endpoint.port_or_known_default()
                    && trusted.domain().zip(endpoint.domain()).is_some_and(|(suffix, domain)| {
                        valid_dns_suffix(domain)
                            && (domain == suffix
                                || domain.strip_suffix(suffix).is_some_and(|prefix| prefix.ends_with('.')))
                    })
            }
        }
    }
}

fn owner_fingerprint(docker_id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"trogon-docker-cloud-owner-v1\0");
    hash.update(CLOUD_MANAGEMENT_BASE);
    hash.update(b"\0");
    hash.update(docker_id);
    hex::encode(hash.finalize())
}

fn valid_dns_suffix(domain: &str) -> bool {
    domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn make_client() -> Result<Client, ApiError> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .build()?)
}

fn validate_https(url: &Url) -> Result<(), ApiError> {
    if url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
    {
        Ok(())
    } else {
        Err(ApiError::InvalidOrigin)
    }
}

fn bearer(token: &str) -> Result<HeaderValue, ApiError> {
    if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(ApiError::InvalidCredential);
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| ApiError::InvalidCredential)?;
    value.set_sensitive(true);
    Ok(value)
}

fn append_segments(base: &Url, segments: &[&str]) -> Result<Url, ApiError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| ApiError::InvalidOrigin)?
        .pop_if_empty()
        .extend(segments.iter().copied());
    Ok(url)
}

fn require_success(response: Response) -> Result<Response, ApiError> {
    let status = response.status();
    match status {
        StatusCode::NOT_FOUND => Err(ApiError::NotFound),
        StatusCode::NOT_IMPLEMENTED => Err(ApiError::Unsupported),
        status if status.is_success() => Ok(response),
        status => Err(ApiError::Http(status)),
    }
}

async fn response_bytes(mut response: Response, limit: usize) -> Result<bytes::Bytes, ApiError> {
    if response.content_length().is_some_and(|len| len > limit as u64) {
        return Err(ApiError::ResponseTooLarge);
    }
    let mut bytes = bytes::BytesMut::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(ApiError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes.freeze())
}

async fn json<T: DeserializeOwned>(response: Response, limit: usize) -> Result<T, ApiError> {
    let bytes = response_bytes(response, limit).await?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::InvalidResponse)
}
