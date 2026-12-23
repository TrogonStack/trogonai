//! Authenticate once per request. A direct login stays revocable while an RPC
//! is in flight, and a proxy token must still be live when the reply returns.
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use trogon_dashboard_auth::proxy::{ProxyIdentity, TrustedProxy};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};

use super::ConsoleIdentity;
use super::constants::SESSION_HEADER;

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
    let identity = proxy_identity(proxy, headers).await?;
    if !identity.matches_session(headers, SESSION_HEADER) {
        return Err(AuthenticationError::SessionChanged);
    }
    let person = identity
        .credential()
        .claims()
        .subject_principal()
        .map_err(|_| AuthenticationError::Unauthorized)?;
    Ok((person, identity))
}

async fn proxy_identity(proxy: &TrustedProxy, headers: &HeaderMap) -> Result<ProxyIdentity, AuthenticationError> {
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
    Ok(identity)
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
                let identity = proxy_identity(proxy, headers).await?;
                let person = identity
                    .credential()
                    .claims()
                    .subject_principal()
                    .map_err(|_| AuthenticationError::Unauthorized)?;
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
