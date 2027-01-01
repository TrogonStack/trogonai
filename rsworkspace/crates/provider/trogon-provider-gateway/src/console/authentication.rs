//! Authenticate once per request. A direct login stays revocable while an RPC
//! is in flight, and a proxy token must still be live when the reply returns.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    extract::{ConnectInfo, Request},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use trogon_dashboard_auth::{
    DashboardAuthentication,
    proxy::{ProxyIdentity, TrustedProxy},
};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_oidc::{AuthConfig, BrowserAuth, RequestCredential, TokenHeader, TrustedProxyNetworks};

use super::constants::SESSION_HEADER;
use super::{ConsoleError, ConsoleIdentity, same_origin};

pub(super) fn bearer_contract(auth: &AuthConfig, origin: &str) -> Result<DashboardAuthentication, ConsoleError> {
    // The relay verifies bearers of one audience, from a proxy or from API clients.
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
        (None | Some(BrowserAuth::DirectOidc(_)), Some(jwt)) => {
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

/// API bearer tokens accepted beside the Console's own browser sign-in.
#[derive(Clone)]
pub(super) struct ApiTokens {
    methods: Arc<AuthConfig>,
    verifier: TrustedProxy,
}

impl ApiTokens {
    pub(super) fn new(methods: AuthConfig, verifier: TrustedProxy) -> Self {
        Self {
            methods: Arc::new(methods),
            verifier,
        }
    }

    fn selects_session(&self, headers: &HeaderMap) -> bool {
        matches!(
            self.methods.request_credential(headers, None),
            Ok(RequestCredential::BrowserSession(_))
        )
    }

    /// The sign-in routes act for the cookie's owner, so a caller that names itself with a token is refused there.
    pub(super) fn guard_session_routes(self, routes: Router) -> Router {
        routes.layer(middleware::from_fn(move |request: Request, next: Next| {
            let admitted = self.selects_session(request.headers());
            async move {
                if !admitted {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                next.run(request).await
            }
        }))
    }
}

#[derive(Clone)]
pub(super) enum Authenticator {
    Direct(ConsoleIdentity),
    DirectWithTokens(ConsoleIdentity, ApiTokens),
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

fn session_person<'a>(
    sessions: &'a ConsoleIdentity,
    headers: &'a HeaderMap,
) -> Result<Authenticated<'a>, AuthenticationError> {
    Ok(Authenticated {
        person: sessions
            .authenticate(headers)
            .ok_or(AuthenticationError::Unauthorized)?,
        proof: Proof::Direct(sessions, headers),
    })
}

async fn token_person<'a>(
    verifier: &TrustedProxy,
    headers: &HeaderMap,
) -> Result<Authenticated<'a>, AuthenticationError> {
    // No page gets a session tag here, so one that arrives belongs to an earlier login.
    let (person, identity) = external_identity(verifier, headers).await?;
    Ok(Authenticated {
        person,
        proof: Proof::JwtOnly(Box::new(identity)),
    })
}

impl Authenticator {
    /// `Origin` protects the cookie a browser attaches on its own. No other site can make a browser attach a token,
    /// so an API client may leave `Origin` out.
    pub(super) fn admits_origin(&self, headers: &HeaderMap, origin: &HeaderValue) -> bool {
        match self {
            Self::DirectWithTokens(_, tokens) if !headers.contains_key(header::ORIGIN) => {
                !tokens.selects_session(headers)
            }
            _ => same_origin(headers, origin),
        }
    }

    pub(super) async fn authenticate<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> Result<Authenticated<'a>, AuthenticationError> {
        match self {
            Self::Direct(sessions) => session_person(sessions, headers),
            Self::DirectWithTokens(sessions, tokens) => match tokens.methods.request_credential(headers, None) {
                Ok(RequestCredential::BrowserSession(_)) => session_person(sessions, headers),
                Ok(RequestCredential::Bearer { .. }) => token_person(&tokens.verifier, headers).await,
                Ok(RequestCredential::TrustedProxy { .. }) | Err(_) => Err(AuthenticationError::Unauthorized),
            },
            Self::External(proxy) => {
                let (person, identity) = external_identity(proxy, headers).await?;
                Ok(Authenticated {
                    person,
                    proof: Proof::External(Box::new(identity)),
                })
            }
            Self::JwtOnly(proxy) => token_person(proxy, headers).await,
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
