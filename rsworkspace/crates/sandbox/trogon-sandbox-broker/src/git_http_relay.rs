use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use reqwest::redirect::Policy;
use trogon_sandbox_contract::{CredentialIssueRequest, GitCredentialOperation};
use trogon_sandbox_credential_broker::{CredentialBroker, GitCredentialBinding};

use crate::core::BrokerCore;

mod response_stream;

/// How the pinned upstream receives the credential. The guest supplies neither field.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitHttpAuthentication {
    Bearer,
    Basic { username: String },
}

struct RelayState {
    core: Arc<BrokerCore>,
    credentials: Arc<CredentialBroker>,
    binding: GitCredentialBinding,
    request: CredentialIssueRequest,
    authentication: GitHttpAuthentication,
    upstream: reqwest::Client,
    base: String,
}

/// One smart HTTP route for a single repository operation.
///
/// The router belongs on the private host socket for the binding's worker attempt.
pub struct GitHttpRelay {
    state: RelayState,
}

impl GitHttpRelay {
    pub fn new(
        core: Arc<BrokerCore>,
        credentials: Arc<CredentialBroker>,
        binding: GitCredentialBinding,
        request: CredentialIssueRequest,
        authentication: GitHttpAuthentication,
    ) -> Result<Self, reqwest::Error> {
        Self::new_with_repository_ca(core, credentials, binding, request, authentication, None)
    }

    pub(crate) fn new_with_repository_ca(
        core: Arc<BrokerCore>,
        credentials: Arc<CredentialBroker>,
        binding: GitCredentialBinding,
        request: CredentialIssueRequest,
        authentication: GitHttpAuthentication,
        repository_ca: Option<reqwest::Certificate>,
    ) -> Result<Self, reqwest::Error> {
        let mut upstream = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10));
        if let Some(certificate) = repository_ca {
            upstream = upstream.add_root_certificate(certificate);
        }
        let upstream = upstream.build()?;
        Ok(Self {
            state: RelayState {
                base: binding.repository.as_str().to_owned(),
                core,
                credentials,
                binding,
                request,
                authentication,
                upstream,
            },
        })
    }

    pub fn router(self) -> Router {
        Router::new().fallback(handle_request).with_state(Arc::new(self.state))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn use_fixture_origin(mut self, address: std::net::SocketAddr) -> anyhow::Result<Self> {
        anyhow::ensure!(address.ip().is_loopback(), "Git fixture origin must be loopback");
        let repository = url::Url::parse(&self.state.base)?;
        self.state.base = format!("http://{address}{}", repository.path());
        self.state.upstream = reqwest::Client::builder().no_proxy().redirect(Policy::none()).build()?;
        Ok(self)
    }
}

struct RemoteRequest {
    suffix: &'static str,
    request_type: Option<&'static str>,
    response_type: &'static str,
}

impl RemoteRequest {
    fn from_guest(request: &Request<Body>, operation: GitCredentialOperation) -> Option<Self> {
        let (discovery, rpc_path, rpc_suffix, request_type, result, advertisement) = match operation {
            GitCredentialOperation::Fetch => (
                "info/refs?service=git-upload-pack",
                "/repository.git/git-upload-pack",
                "git-upload-pack",
                "application/x-git-upload-pack-request",
                "application/x-git-upload-pack-result",
                "application/x-git-upload-pack-advertisement",
            ),
            GitCredentialOperation::Push => (
                "info/refs?service=git-receive-pack",
                "/repository.git/git-receive-pack",
                "git-receive-pack",
                "application/x-git-receive-pack-request",
                "application/x-git-receive-pack-result",
                "application/x-git-receive-pack-advertisement",
            ),
        };
        let uri = request.uri();
        if uri.scheme().is_some() || uri.authority().is_some() {
            return None;
        }
        if request.method() == Method::GET
            && uri.path() == "/repository.git/info/refs"
            && discovery
                .split_once('?')
                .is_some_and(|(_, query)| uri.query() == Some(query))
        {
            return Some(Self {
                suffix: discovery,
                request_type: None,
                response_type: advertisement,
            });
        }
        if request.method() == Method::POST
            && uri.path() == rpc_path
            && uri.query().is_none()
            && request
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|value| value.as_bytes() == request_type.as_bytes())
        {
            return Some(Self {
                suffix: rpc_suffix,
                request_type: Some(request_type),
                response_type: result,
            });
        }
        None
    }
}

async fn handle_request(State(state): State<Arc<RelayState>>, request: Request<Body>) -> Response {
    let Some(remote) = RemoteRequest::from_guest(&request, state.binding.operation) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(credential) = state
        .core
        .issue_git_relay_credential(
            &state.credentials,
            &state.binding.tenant,
            &state.binding,
            state.request.clone(),
        )
        .await
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(remaining) = credential.expires_at.duration_since(SystemTime::now()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let token = credential.expose_secret();
    if token.is_empty() {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let (head, body) = request.into_parts();
    let mut upstream = state
        .upstream
        .request(head.method, format!("{}/{}", state.base, remote.suffix))
        .timeout(remaining)
        .header(header::ACCEPT, remote.response_type);
    if let Some(git_protocol) = head.headers.get("git-protocol") {
        upstream = upstream.header("git-protocol", git_protocol);
    }
    if let Some(request_type) = remote.request_type {
        upstream = upstream
            .header(header::CONTENT_TYPE, request_type)
            .body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let upstream = match &state.authentication {
        GitHttpAuthentication::Bearer => upstream.bearer_auth(token),
        GitHttpAuthentication::Basic { username } => upstream.basic_auth(username, Some(token)),
    };
    let Ok(upstream) = upstream.build() else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let Some(authorization) = upstream.headers().get(header::AUTHORIZATION) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let mut secrets = vec![token.as_bytes().to_vec()];
    if let Some(encoded) = authorization.as_bytes().strip_prefix(b"Basic ") {
        secrets.push(encoded.to_vec());
    }
    let Ok(response) = state.upstream.execute(upstream).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let valid_response = response.status() == StatusCode::OK
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes() == remote.response_type.as_bytes())
        && !response.headers().contains_key(header::CONTENT_ENCODING);
    if !valid_response {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, remote.response_type),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(response_stream::without_credentials(response.bytes_stream(), secrets)),
    )
        .into_response()
}

#[cfg(test)]
mod tests;
