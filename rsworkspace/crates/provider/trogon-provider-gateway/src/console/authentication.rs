//! Authenticate once per request. A direct login stays revocable while an RPC
//! is in flight, and a proxy token must still be live when the reply returns.
use std::net::SocketAddr;

use axum::{
    Router,
    extract::{ConnectInfo, Request},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use trogon_dashboard_auth::{
    DashboardAuthentication,
    proxy::{ProxyIdentity, TrustedProxy},
};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_oidc::{AuthConfig, BrowserAuth, TokenHeader, TrustedProxyNetworks};

use super::constants::SESSION_HEADER;
use super::{ConsoleError, ConsoleIdentity};

pub(super) fn bearer_contract(auth: &AuthConfig, origin: &str) -> Result<DashboardAuthentication, ConsoleError> {
    // One relay serves one authentication mode and accepts one audience.
    match (auth.browser(), auth.bearer()) {
        (Some(BrowserAuth::TrustedProxy(proxy)), None) if proxy.token_header == TokenHeader::Authorization => {
            DashboardAuthentication::trusted_proxy(
                "console",
                "proxy",
                proxy.issuer.as_str(),
                proxy.audience.as_str(),
                origin,
            )
        }
        (None, Some(jwt)) => {
            let [audience] = jwt.audiences.as_slice() else {
                return Err(ConsoleError::Configuration);
            };
            DashboardAuthentication::jwt_only("console", "jwt", jwt.issuer.as_str(), audience.as_str(), origin)
        }
        _ => return Err(ConsoleError::Configuration),
    }
    .map_err(|_| ConsoleError::Configuration)
}

pub(super) fn restrict_proxy_peers(router: Router, networks: TrustedProxyNetworks) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let trusted = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|peer| networks.contains(peer.0.ip()));
        async move {
            if !trusted {
                return StatusCode::FORBIDDEN.into_response();
            }
            next.run(request).await
        }
    }))
}

#[derive(Clone)]
pub(super) enum Authenticator {
    Direct(ConsoleIdentity),
    External(TrustedProxy),
    JwtOnly(TrustedProxy),
}

pub(super) fn mismatch_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(SESSION_HEADER, HeaderValue::from_static("mismatch"));
    headers
}

pub(super) enum AuthenticationError {
    Unauthorized,
    SessionChanged,
}

impl AuthenticationError {
    pub(super) fn callback_response(self) -> Response {
        match self {
            Self::Unauthorized => StatusCode::BAD_REQUEST.into_response(),
            Self::SessionChanged => self.into_response(),
        }
    }
}

impl IntoResponse for AuthenticationError {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => StatusCode::UNAUTHORIZED.into_response(),
            Self::SessionChanged => (StatusCode::CONFLICT, mismatch_headers()).into_response(),
        }
    }
}

pub(super) struct Authenticated<'a> {
    pub(super) person: SubjectPrincipal,
    proof: Proof<'a>,
}

enum Proof<'a> {
    Direct(&'a ConsoleIdentity, &'a HeaderMap),
    External(Box<ProxyIdentity>),
    JwtOnly(Box<ProxyIdentity>),
}

pub(super) async fn external_identity(
    proxy: &TrustedProxy,
    headers: &HeaderMap,
) -> Result<(SubjectPrincipal, ProxyIdentity), AuthenticationError> {
    let identity = proxy
        .authenticate(headers)
        .await
        .map_err(|_| AuthenticationError::Unauthorized)?;
    let person = identity
        .credential()
        .claims()
        .subject_principal()
        .map_err(|_| AuthenticationError::Unauthorized)?;
    if person.kind() != PrincipalKind::Person || !identity.is_live() {
        return Err(AuthenticationError::Unauthorized);
    }
    if !identity.matches_session(headers, SESSION_HEADER) {
        return Err(AuthenticationError::SessionChanged);
    }
    Ok((person, identity))
}

impl Authenticator {
    pub(super) async fn authenticate<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> Result<Authenticated<'a>, AuthenticationError> {
        match self {
            Self::Direct(sessions) => Ok(Authenticated {
                person: sessions
                    .authenticate(headers)
                    .ok_or(AuthenticationError::Unauthorized)?,
                proof: Proof::Direct(sessions, headers),
            }),
            Self::External(proxy) => {
                let (person, identity) = external_identity(proxy, headers).await?;
                Ok(Authenticated {
                    person,
                    proof: Proof::External(Box::new(identity)),
                })
            }
            Self::JwtOnly(proxy) => {
                // No page gets a session tag here, so one that arrives belongs to an earlier login.
                let (person, identity) = external_identity(proxy, headers).await?;
                Ok(Authenticated {
                    person,
                    proof: Proof::JwtOnly(Box::new(identity)),
                })
            }
        }
    }
}

impl Authenticated<'_> {
    pub(super) fn is_live(&self) -> bool {
        match &self.proof {
            Proof::Direct(sessions, headers) => sessions.authenticate(headers).as_ref() == Some(&self.person),
            Proof::External(identity) => identity.is_live(),
            Proof::JwtOnly(identity) => identity.is_live(),
        }
    }

    pub(super) fn external_tag(&self) -> Option<&str> {
        match &self.proof {
            Proof::Direct(..) => None,
            Proof::External(identity) => Some(&identity.session().session_tag),
            Proof::JwtOnly(..) => None,
        }
    }

    pub(super) fn binding(&self) -> Option<[u8; 32]> {
        match &self.proof {
            Proof::Direct(sessions, headers) => sessions.binding(headers),
            Proof::External(identity) => identity.is_live().then(|| identity.binding()),
            Proof::JwtOnly(identity) => identity.is_live().then(|| identity.binding()),
        }
    }
}
