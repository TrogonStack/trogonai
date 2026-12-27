//! Board behind an ingress that owns the browser session (ADR 0018). The ingress turns its cookie into a verified
//! bearer, so every request it forwards is an ambient browser credential and never a workload.

mod constants;

#[cfg(test)]
mod tests;

use std::env::VarError;

use axum::{
    Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use http::{HeaderMap, Method, StatusCode, header::ORIGIN};
use trogon_dashboard_auth::DashboardAuthentication;
use trogon_std::env::ReadEnv;

pub(crate) use constants::SESSION_TAG_HEADER;
use constants::{AUDIENCE, AUTH_MODE, ISSUER, PUBLIC_URL, TRUSTED_PROXY};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthModeError {
    #[error("{AUTH_MODE} must be {TRUSTED_PROXY} or unset")]
    AuthMode,
    #[error("{AUTH_MODE}={TRUSTED_PROXY} requires {0}")]
    Missing(&'static str),
    #[error("invalid trusted-proxy settings: {0}")]
    Contract(#[from] trogon_dashboard_auth::ValidationError),
}

/// How Board's HTTP API authenticates a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMode {
    /// Each client sends its own bearer.
    Bearer,
    /// An ingress owns the browser session and sends its verified bearer.
    TrustedProxy(DashboardAuthentication),
}

impl AuthMode {
    pub fn from_env(env: &impl ReadEnv) -> Result<Self, AuthModeError> {
        match env.var(AUTH_MODE) {
            Err(VarError::NotPresent) => return Ok(Self::Bearer),
            Ok(mode) if mode == TRUSTED_PROXY => (),
            _ => return Err(AuthModeError::AuthMode),
        }
        let required = |setting: &'static str| env.var(setting).map_err(|_| AuthModeError::Missing(setting));
        Ok(Self::TrustedProxy(DashboardAuthentication::trusted_proxy(
            "board",
            TRUSTED_PROXY,
            required(ISSUER)?,
            required(AUDIENCE)?,
            required(PUBLIC_URL)?,
        )?))
    }

    /// Refuses cross-origin writes when the credential is ambient. In bearer mode no credential is.
    pub fn guard(&self, router: Router) -> Router {
        match self {
            Self::Bearer => router,
            Self::TrustedProxy(config) => router.route_layer(middleware::from_fn_with_state(
                PublicOrigin(config.spec.public_origin.clone()),
                refuse_cross_origin_writes,
            )),
        }
    }
}

/// The validated origin browsers use to reach Board, as they send it in the `Origin` header.
#[derive(Clone)]
struct PublicOrigin(String);

impl PublicOrigin {
    fn sent_by(&self, headers: &HeaderMap) -> bool {
        let mut origins = headers.get_all(ORIGIN).iter();
        matches!((origins.next(), origins.next()), (Some(origin), None) if origin.as_bytes() == self.0.as_bytes())
    }
}

/// The ingress adds the bearer to any request that carries its cookie, so a bearer does not exempt a write.
async fn refuse_cross_origin_writes(State(origin): State<PublicOrigin>, request: Request, next: Next) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS) && !origin.sent_by(request.headers())
    {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    next.run(request).await
}
