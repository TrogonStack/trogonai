//! Single-tenant Console relay. The directory and approved enrollment run on separate workloads.
mod constants;
mod oauth;
#[cfg(test)]
#[path = "console/oidc/tests.rs"]
mod oidc_tests;
mod relay;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::{
    Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use trogon_nats::NatsConfig;
use trogon_secrets_client::TenantAccount;
use trogon_std::env::SystemEnv;
use url::Url;

use self::relay::Relay;
use crate::server;
use trogon_provider_gateway::console_identity::ConsoleIdentity;
use trogon_provider_gateway::operator::validate_nats_security;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ConsoleError {
    #[error("invalid Console origin or tenant")]
    Configuration,
    #[error("Console requires authenticated TLS to NATS")]
    Connection,
    #[error("Console OIDC initialization failed")]
    Discovery,
    #[error(transparent)]
    Server(#[from] server::ServerError),
}

struct Console {
    origin: HeaderValue,
    sessions: ConsoleIdentity,
    oauth: Option<oauth::Personal>,
}

fn public_origin(value: &str) -> Result<HeaderValue, ConsoleError> {
    let url = Url::parse(value).map_err(|_| ConsoleError::Configuration)?;
    if url.scheme() != "https" || url.origin().ascii_serialization() != value {
        return Err(ConsoleError::Configuration);
    }
    HeaderValue::from_str(value).map_err(|_| ConsoleError::Configuration)
}

fn same_origin(headers: &HeaderMap, origin: &HeaderValue) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    origins.next() == Some(origin) && origins.next().is_none()
}

async fn login(State(app): State<Arc<Console>>, headers: HeaderMap) -> Response {
    if !same_origin(&headers, &app.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some((cookie, url)) = app.sessions.begin(&headers) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ([(header::SET_COOKIE, cookie)], Redirect::to(url.as_str())).into_response()
}

#[derive(Deserialize)]
struct Callback {
    code: String,
    state: String,
    error: Option<String>,
}

async fn callback(
    State(app): State<Arc<Console>>,
    headers: HeaderMap,
    query: Result<Query<Callback>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let code = if query.error.is_some() { "" } else { &query.code };
    let Ok(cookie) = app.sessions.finish(&headers, code, &query.state).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    ([(header::SET_COOKIE, cookie)], Redirect::to("/provider-settings")).into_response()
}

async fn session(State(app): State<Arc<Console>>, headers: HeaderMap) -> Response {
    if !same_origin(&headers, &app.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(seconds) = app
        .sessions
        .remaining(&headers)
        .map(|ttl| ttl.as_secs())
        .filter(|ttl| *ttl > 0)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    (
        StatusCode::NO_CONTENT,
        [("x-trogonai-session-seconds", seconds.to_string())],
    )
        .into_response()
}

async fn logout(State(app): State<Arc<Console>>, headers: HeaderMap) -> Response {
    if !same_origin(&headers, &app.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, app.sessions.logout(&headers))],
    )
        .into_response()
}

async fn provider_ready(State(app): State<Arc<Console>>, headers: HeaderMap) -> StatusCode {
    if !same_origin(&headers, &app.origin) || headers.contains_key(header::COOKIE) {
        return StatusCode::FORBIDDEN;
    }
    if app.oauth.is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn private_response(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

fn router(app: Console, relay: Relay) -> Router {
    let rpc = relay.service(app.origin.clone(), app.sessions.clone());
    Router::new()
        .route("/internal/provider-ready", post(provider_ready))
        .route("/auth/login", post(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
        .route("/auth/session", post(session))
        .route("/auth/provider/status", post(oauth::status))
        .route("/auth/provider/connect", post(oauth::connect))
        .route("/auth/provider/test", post(oauth::test_prompt))
        .route("/auth/provider/reconnect", post(oauth::reconnect))
        .route("/auth/provider/disconnect", post(oauth::disconnect))
        .route(
            "/auth/provider/callback",
            get(oauth::callback).post(oauth::manual_callback),
        )
        .with_state(Arc::new(app))
        .fallback_service(rpc.into_axum_service())
        .layer(middleware::from_fn(private_response))
}

pub(crate) async fn run(
    origin: &str,
    issuer: &str,
    client_id: &str,
    tenant: &str,
    port: u16,
    provider_oauth: Option<&std::path::Path>,
) -> Result<(), ConsoleError> {
    let public = public_origin(origin)?;
    let tenant = TenantAccount::parse(tenant).map_err(|_| ConsoleError::Configuration)?;
    let nats = NatsConfig::from_env(&SystemEnv);
    validate_nats_security(&nats).map_err(|_| ConsoleError::Connection)?;
    let sessions = ConsoleIdentity::discover_for_tenant(issuer, client_id, origin, &tenant, None)
        .await
        .map_err(|_| ConsoleError::Discovery)?;
    let app = Console {
        oauth: match provider_oauth {
            Some(path) => Some(oauth::Personal::load(path, origin, &tenant, &nats).await?),
            None => None,
        },
        origin: public,
        sessions,
    };
    let listener = server::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?;
    server::serve(
        listener,
        router(app, Relay { tenant, nats }),
        trogon_provider_gateway::Health::default(),
        trogon_std::signal::shutdown_signal(),
    )
    .await?;
    Ok(())
}
