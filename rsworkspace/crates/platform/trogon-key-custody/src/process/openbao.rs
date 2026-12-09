use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use tokio::sync::Mutex;
use trogon_std::ReadFile;
use trogonai_proto::platform::key_custody::v1alpha1 as pb;
use zeroize::Zeroizing;

use crate::openbao_binding_validation::{OpenBaoTokenScope, OpenBaoTokenSource};

const MAX_AUTH_RESPONSE_BYTES: usize = 64 * 1024;
const TOKEN_REFRESH_SKEW: Duration = Duration::from_secs(1);

/// A validation-scoped OpenBao authority backed by AppRole login and one
/// bounded child token role. The registration access record must name the
/// same endpoint and namespace before this source will return a token.
#[derive(Clone)]
pub struct AppRoleOpenBaoTokenSource {
    address: Url,
    namespace: Option<String>,
    namespace_header: Option<HeaderValue>,
    role_id: Arc<str>,
    secret_id_file: Arc<Path>,
    token_role: Arc<str>,
    token_policy: Arc<str>,
    http: reqwest::Client,
    fs: Arc<dyn ReadFile + Send + Sync>,
    max_lease: Duration,
    cache: Arc<Mutex<Option<CachedToken>>>,
}

struct CachedToken {
    token: Zeroizing<String>,
    refresh_at: Instant,
}

impl AppRoleOpenBaoTokenSource {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        address: Url,
        namespace: Option<String>,
        role_id: impl Into<String>,
        secret_id_file: impl AsRef<Path>,
        token_role: impl Into<String>,
        token_policy: impl Into<String>,
        http: reqwest::Client,
        fs: Arc<dyn ReadFile + Send + Sync>,
        max_lease: Duration,
    ) -> Result<Self, AppRoleOpenBaoTokenSourceError> {
        let role_id = role_id.into();
        let token_role = token_role.into();
        let token_policy = token_policy.into();
        if role_id.trim().is_empty() {
            return Err(AppRoleOpenBaoTokenSourceError::InvalidRoleId);
        }
        validate_name("token role", &token_role)?;
        validate_name("token policy", &token_policy)?;
        if max_lease.is_zero() {
            return Err(AppRoleOpenBaoTokenSourceError::InvalidLease);
        }
        let namespace_header = namespace
            .as_deref()
            .map(HeaderValue::from_str)
            .transpose()
            .map_err(|_| AppRoleOpenBaoTokenSourceError::InvalidNamespace)?;
        let source = Self {
            address,
            namespace,
            namespace_header,
            role_id: Arc::from(role_id),
            secret_id_file: Arc::from(secret_id_file.as_ref()),
            token_role: Arc::from(token_role),
            token_policy: Arc::from(token_policy),
            http,
            fs,
            max_lease,
            cache: Arc::new(Mutex::new(None)),
        };
        source.read_secret_id()?;
        Ok(source)
    }

    /// Proves the configured AppRole can mint its validation child token.
    pub async fn preflight(&self) -> Result<(), AppRoleOpenBaoTokenSourceError> {
        self.cached_token().await.map(|_| ())
    }

    fn read_secret_id(&self) -> Result<Zeroizing<String>, AppRoleOpenBaoTokenSourceError> {
        let contents = self.fs.read_to_string(&self.secret_id_file).map_err(|source| {
            AppRoleOpenBaoTokenSourceError::SecretIdUnreadable {
                path: self.secret_id_file.to_path_buf(),
                source,
            }
        })?;
        let secret = contents.trim_end_matches(['\r', '\n']);
        if secret.is_empty() {
            return Err(AppRoleOpenBaoTokenSourceError::SecretIdEmpty {
                path: self.secret_id_file.to_path_buf(),
            });
        }
        Ok(Zeroizing::new(secret.to_owned()))
    }

    fn ensure_access(&self, access: &pb::OpenBaoTransitAccess) -> Result<(), AppRoleOpenBaoTokenSourceError> {
        let endpoint = access
            .endpoint
            .as_option()
            .ok_or(AppRoleOpenBaoTokenSourceError::AccessMismatch)?;
        let actual = Url::parse(&endpoint.base_url).map_err(|_| AppRoleOpenBaoTokenSourceError::AccessMismatch)?;
        if !same_endpoint(&actual, &self.address) {
            return Err(AppRoleOpenBaoTokenSourceError::AccessMismatch);
        }
        let namespace = access
            .namespace
            .as_option()
            .map(|namespace| namespace.value.as_str())
            .filter(|namespace| !namespace.is_empty());
        if namespace != self.namespace.as_deref() {
            return Err(AppRoleOpenBaoTokenSourceError::NamespaceMismatch);
        }
        Ok(())
    }

    async fn cached_token(&self) -> Result<Zeroizing<String>, AppRoleOpenBaoTokenSourceError> {
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.as_ref()
            && Instant::now() < cached.refresh_at
        {
            return Ok(cached.token.clone());
        }
        let (token, lease) = self.mint_validation_token().await?;
        let refresh_at = Instant::now() + lease.saturating_sub(TOKEN_REFRESH_SKEW);
        *cache = Some(CachedToken {
            token: token.clone(),
            refresh_at,
        });
        Ok(token)
    }

    async fn mint_validation_token(&self) -> Result<(Zeroizing<String>, Duration), AppRoleOpenBaoTokenSourceError> {
        let login = self.login().await?;
        let url = api_url(&self.address, &["auth", "token", "create", self.token_role.as_ref()])?;
        let body = Zeroizing::new(
            serde_json::to_vec(&TokenCreateRequest {
                policies: [self.token_policy.as_ref()],
            })
            .map_err(|_| AppRoleOpenBaoTokenSourceError::Encode("token creation"))?,
        );
        let response = self
            .post_json(url, Some(login.as_str()), body, "token creation")
            .await?;
        let (token, lease) = parse_auth(response, "token creation")?;
        Ok((token, lease.min(self.max_lease)))
    }

    async fn login(&self) -> Result<Zeroizing<String>, AppRoleOpenBaoTokenSourceError> {
        let secret_id = self.read_secret_id()?;
        let url = api_url(&self.address, &["auth", "approle", "login"])?;
        let body = Zeroizing::new(
            serde_json::to_vec(&AppRoleLoginRequest {
                role_id: self.role_id.as_ref(),
                secret_id: secret_id.as_str(),
            })
            .map_err(|_| AppRoleOpenBaoTokenSourceError::Encode("AppRole login"))?,
        );
        let response = self.post_json(url, None, body, "AppRole login").await?;
        parse_auth(response, "AppRole login").map(|(token, _)| token)
    }

    async fn post_json(
        &self,
        url: Url,
        token: Option<&str>,
        body: Zeroizing<Vec<u8>>,
        operation: &'static str,
    ) -> Result<serde_json::Value, AppRoleOpenBaoTokenSourceError> {
        let mut request = self
            .http
            .post(url)
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/json")
            .body(Bytes::from_owner(body));
        if let Some(namespace) = &self.namespace_header {
            request = request.header("X-Vault-Namespace", namespace);
        }
        if let Some(token) = token {
            request = request.header("X-Vault-Token", token);
        }
        let response = request
            .send()
            .await
            .map_err(|source| AppRoleOpenBaoTokenSourceError::Request { operation, source })?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppRoleOpenBaoTokenSourceError::Rejected { operation, status });
        }
        let mut body = Zeroizing::new(Vec::new());
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|source| AppRoleOpenBaoTokenSourceError::ResponseBody { operation, source })?
        {
            if body.len().saturating_add(chunk.len()) > MAX_AUTH_RESPONSE_BYTES {
                return Err(AppRoleOpenBaoTokenSourceError::ResponseTooLarge { operation });
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body)
            .map_err(|source| AppRoleOpenBaoTokenSourceError::InvalidResponse { operation, source })
    }
}

impl std::fmt::Debug for AppRoleOpenBaoTokenSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AppRoleOpenBaoTokenSource")
            .field("address", &self.address)
            .field("namespace", &self.namespace)
            .field("role_id", &self.role_id)
            .field("secret_id_file", &self.secret_id_file)
            .field("token_role", &self.token_role)
            .field("token_policy", &self.token_policy)
            .field("scope", &OpenBaoTokenScope::Validation)
            .finish_non_exhaustive()
    }
}

impl OpenBaoTokenSource for AppRoleOpenBaoTokenSource {
    type Error = AppRoleOpenBaoTokenSourceError;

    fn scope(&self) -> OpenBaoTokenScope {
        OpenBaoTokenScope::Validation
    }

    async fn token(&self, access: &pb::OpenBaoTransitAccess) -> Result<Zeroizing<String>, Self::Error> {
        self.ensure_access(access)?;
        self.cached_token().await
    }
}

#[derive(serde::Serialize)]
struct AppRoleLoginRequest<'a> {
    role_id: &'a str,
    secret_id: &'a str,
}

#[derive(serde::Serialize)]
struct TokenCreateRequest<'a> {
    policies: [&'a str; 1],
}

#[derive(Deserialize)]
struct AuthResponse {
    auth: Option<AuthBody>,
}

#[derive(Deserialize)]
struct AuthBody {
    client_token: Option<String>,
    lease_duration: Option<u64>,
}

fn parse_auth(
    value: serde_json::Value,
    operation: &'static str,
) -> Result<(Zeroizing<String>, Duration), AppRoleOpenBaoTokenSourceError> {
    let response: AuthResponse = serde_json::from_value(value)
        .map_err(|source| AppRoleOpenBaoTokenSourceError::InvalidResponse { operation, source })?;
    let auth = response
        .auth
        .ok_or(AppRoleOpenBaoTokenSourceError::MissingAuth { operation })?;
    let token = auth
        .client_token
        .filter(|token| !token.is_empty())
        .ok_or(AppRoleOpenBaoTokenSourceError::MissingToken { operation })?;
    let lease = auth
        .lease_duration
        .filter(|lease| *lease > 0)
        .ok_or(AppRoleOpenBaoTokenSourceError::InvalidLease)?;
    Ok((Zeroizing::new(token), Duration::from_secs(lease)))
}

fn api_url(base: &Url, segments: &[&str]) -> Result<Url, AppRoleOpenBaoTokenSourceError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| AppRoleOpenBaoTokenSourceError::InvalidEndpoint)?
        .pop_if_empty()
        .push("v1")
        .extend(segments);
    Ok(url)
}

fn same_endpoint(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left
            .host_str()
            .zip(right.host_str())
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
        && left.port_or_known_default() == right.port_or_known_default()
        && left.path().trim_end_matches('/') == right.path().trim_end_matches('/')
}

fn validate_name(kind: &'static str, value: &str) -> Result<(), AppRoleOpenBaoTokenSourceError> {
    if value.is_empty() || matches!(value, "." | "..") {
        return Err(AppRoleOpenBaoTokenSourceError::InvalidName(kind));
    }
    if let Some(character) = value
        .chars()
        .find(|character| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')))
    {
        return Err(AppRoleOpenBaoTokenSourceError::InvalidNameCharacter { kind, character });
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum AppRoleOpenBaoTokenSourceError {
    #[error("the OpenBao validation role id must not be empty")]
    InvalidRoleId,
    #[error("the OpenBao validation {0} is invalid")]
    InvalidName(&'static str),
    #[error("the OpenBao validation {kind} contains invalid character '{character}'")]
    InvalidNameCharacter { kind: &'static str, character: char },
    #[error("the OpenBao validation namespace is invalid")]
    InvalidNamespace,
    #[error("the OpenBao validation endpoint is invalid")]
    InvalidEndpoint,
    #[error("the OpenBao validation token lease must be positive")]
    InvalidLease,
    #[error("failed to read the OpenBao validation secret id from {}: {source}", path.display())]
    SecretIdUnreadable { path: PathBuf, source: io::Error },
    #[error("the OpenBao validation secret id file {} is empty", path.display())]
    SecretIdEmpty { path: PathBuf },
    #[error("failed to encode the OpenBao validation {0} request")]
    Encode(&'static str),
    #[error("the OpenBao validation {operation} request failed: {source}")]
    Request {
        operation: &'static str,
        source: reqwest::Error,
    },
    #[error("the OpenBao validation {operation} was rejected with status {status}")]
    Rejected {
        operation: &'static str,
        status: StatusCode,
    },
    #[error("failed to read the OpenBao validation {operation} response: {source}")]
    ResponseBody {
        operation: &'static str,
        source: reqwest::Error,
    },
    #[error("the OpenBao validation {operation} response was too large")]
    ResponseTooLarge { operation: &'static str },
    #[error("the OpenBao validation {operation} response was invalid: {source}")]
    InvalidResponse {
        operation: &'static str,
        source: serde_json::Error,
    },
    #[error("the OpenBao validation {operation} response carried no auth object")]
    MissingAuth { operation: &'static str },
    #[error("the OpenBao validation {operation} response carried no client token")]
    MissingToken { operation: &'static str },
    #[error("the registration endpoint does not match the configured OpenBao validation authority")]
    AccessMismatch,
    #[error("the registration namespace does not match the configured OpenBao validation authority")]
    NamespaceMismatch,
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn access(base_url: &str, namespace: Option<&str>) -> pb::OpenBaoTransitAccess {
        pb::OpenBaoTransitAccess {
            endpoint: buffa::MessageField::some(pb::OpenBaoEndpoint {
                base_url: base_url.to_owned(),
            }),
            namespace: namespace.map_or_else(Default::default, |namespace| {
                buffa::MessageField::some(pb::OpenBaoNamespace {
                    value: namespace.to_owned(),
                })
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn validation_tokens_are_scoped_and_bound_to_the_configured_authority() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/approle/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "auth": {"client_token": "login-token", "lease_duration": 300}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/auth/token/create/kms-validation"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "auth": {"client_token": "validation-token", "lease_duration": 300}
            })))
            .mount(&server)
            .await;

        let directory = tempfile::tempdir().expect("tempdir");
        let secret_id = directory.path().join("secret-id");
        std::fs::write(&secret_id, "secret").expect("secret id");
        let source = AppRoleOpenBaoTokenSource::new(
            Url::parse(&server.uri()).expect("authority URL"),
            Some("tenant-a".to_owned()),
            "kms-role",
            &secret_id,
            "kms-validation",
            "kms-validation-policy",
            reqwest::Client::new(),
            Arc::new(trogon_std::fs::SystemFs),
            Duration::from_secs(60),
        )
        .expect("token source");

        assert_eq!(source.scope(), OpenBaoTokenScope::Validation);
        let token = source
            .token(&access(&server.uri(), Some("tenant-a")))
            .await
            .expect("validation token");
        assert_eq!(token.as_str(), "validation-token");
        assert!(matches!(
            source.token(&access("https://other.example", Some("tenant-a"))).await,
            Err(AppRoleOpenBaoTokenSourceError::AccessMismatch)
        ));
        assert!(matches!(
            source.token(&access(&server.uri(), Some("tenant-b"))).await,
            Err(AppRoleOpenBaoTokenSourceError::NamespaceMismatch)
        ));
    }
}
