//! Single-tenant Console relay. The directory and approved enrollment run on separate workloads.
mod authentication;
mod constants;
#[cfg(test)]
mod listener_tests;
mod oauth;
#[cfg(test)]
#[path = "console/oidc/tests.rs"]
mod oidc_tests;
mod relay;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use trogon_dashboard_auth::{
    AUTHENTICATION_CONFIG_PATH, DashboardAuthentication, PublicDashboardAuthentication, WELL_KNOWN_AUTHENTICATION_PATH,
    proxy::{ExternalSession, TrustedProxy},
};
use trogon_nats::NatsConfig;
use trogon_secrets_client::TenantAccount;
use trogon_std::env::SystemEnv;
use url::Url;

use self::{authentication::Authenticator, relay::Relay};
use crate::cli::ConsoleAuthMode;
use crate::server;
use trogon_provider_gateway::console_identity::{ConsoleIdentity, OidcError};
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

struct ProviderConsole {
    origin: HeaderValue,
    auth: Authenticator,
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

async fn authentication_config(
    State(config): State<PublicDashboardAuthentication>,
) -> Json<PublicDashboardAuthentication> {
    Json(config)
}

async fn external_session(
    State(proxy): State<TrustedProxy>,
    headers: HeaderMap,
) -> Result<Json<ExternalSession>, authentication::AuthenticationError> {
    let (_, identity) = authentication::external_identity(&proxy, &headers).await?;
    Ok(Json(identity.session().clone()))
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

#[derive(serde::Serialize)]
struct BoardCredential<'a> {
    token: &'a str,
}

/// Hands the Console server the signed-in person's ID token so it can call Board for them. The browser never reaches
/// this path: the Console server does not forward it, and the same-origin check refuses a browser page that tries.
async fn board_credential(State(app): State<Arc<Console>>, headers: HeaderMap) -> Response {
    if !same_origin(&headers, &app.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.sessions.credential(&headers) {
        Some(credential) => Json(BoardCredential {
            token: credential.expose(),
        })
        .into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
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

async fn provider_ready(State(app): State<Arc<ProviderConsole>>, headers: HeaderMap) -> StatusCode {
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

fn router(mut app: Console, relay: Relay) -> Router {
    let providers = ProviderConsole {
        origin: app.origin.clone(),
        auth: Authenticator::Direct(app.sessions.clone()),
        oauth: app.oauth.take(),
    };
    let config = app.sessions.authentication().clone();
    let routes = Router::new()
        .route("/auth/login", post(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
        .route("/auth/session", post(session))
        .route("/internal/board-credential", post(board_credential))
        .with_state(Arc::new(app));
    provider_router(routes, config, providers, relay)
}

fn proxy_router(
    origin: HeaderValue,
    config: PublicDashboardAuthentication,
    proxy: TrustedProxy,
    oauth: Option<oauth::Personal>,
    relay: Relay,
    mode: ConsoleAuthMode,
) -> Router {
    let routes = Router::new();
    let routes = if mode == ConsoleAuthMode::TrustedProxy {
        routes
            .route("/auth/session", get(external_session))
            .with_state(proxy.clone())
    } else {
        routes.with_state(proxy.clone())
    };
    let providers = ProviderConsole {
        origin,
        auth: match mode {
            ConsoleAuthMode::TrustedProxy => Authenticator::External(proxy),
            ConsoleAuthMode::JwtOnly => Authenticator::JwtOnly(proxy),
            ConsoleAuthMode::DirectOidc => unreachable!("direct OIDC uses router"),
        },
        oauth,
    };
    provider_router(routes, config, providers, relay)
}

fn provider_router(
    routes: Router,
    config: PublicDashboardAuthentication,
    app: ProviderConsole,
    relay: Relay,
) -> Router {
    let rpc = relay.service(app.origin.clone(), app.auth.clone());
    Router::new()
        .route(WELL_KNOWN_AUTHENTICATION_PATH, get(authentication_config))
        .route(AUTHENTICATION_CONFIG_PATH, get(authentication_config))
        .with_state(config)
        .route("/internal/provider-ready", post(provider_ready))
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
        .merge(routes)
        .fallback_service(rpc.into_axum_service())
        .layer(middleware::from_fn(private_response))
}

pub(crate) async fn run(
    origin: &str,
    issuer: &str,
    auth_mode: ConsoleAuthMode,
    client_id: Option<&str>,
    proxy_audience: Option<&str>,
    tenant: &str,
    port: u16,
    provider_oauth: Option<&std::path::Path>,
) -> Result<(), ConsoleError> {
    let public = public_origin(origin)?;
    let tenant = TenantAccount::parse(tenant).map_err(|_| ConsoleError::Configuration)?;
    let nats = NatsConfig::from_env(&SystemEnv);
    validate_nats_security(&nats).map_err(|_| ConsoleError::Connection)?;
    let relay = Relay { tenant, nats };
    let socket = server::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?;
    serve_console(
        socket,
        initialize(
            origin,
            issuer,
            auth_mode,
            client_id,
            proxy_audience,
            provider_oauth,
            public,
            relay,
        ),
        trogon_std::signal::shutdown_signal(),
    )
    .await
}

async fn serve_console(
    socket: tokio::net::TcpListener,
    routes: impl Future<Output = Result<Router, ConsoleError>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ConsoleError> {
    let address = socket.local_addr().map_err(server::ServerError::LocalAddress)?;
    tracing::info!(%address, "provider Console relay listening");
    let listener = trogon_std::http::RpcListener::default();
    let serving = listener.clone().serve(socket, shutdown);
    tokio::pin!(serving);
    let result = tokio::select! {
        biased;
        result = &mut serving => result,
        routes = routes => {
            let telemetry = crate::telemetry::HttpTelemetry::new(trogon_telemetry::meter("trogon-provider-gateway"));
            listener.publish(telemetry.instrument(routes?));
            serving.await
        }
    };
    result.map_err(server::ServerError::Serve)?;
    Ok(())
}

async fn initialize(
    origin: &str,
    issuer: &str,
    auth_mode: ConsoleAuthMode,
    client_id: Option<&str>,
    proxy_audience: Option<&str>,
    provider_oauth: Option<&std::path::Path>,
    public: HeaderValue,
    relay: Relay,
) -> Result<Router, ConsoleError> {
    let load_oauth = async || match provider_oauth {
        Some(path) => oauth::Personal::load(path, origin, &relay.tenant, &relay.nats)
            .await
            .map(Some),
        None => Ok(None),
    };
    let routes = match (auth_mode, client_id, proxy_audience) {
        (ConsoleAuthMode::DirectOidc, Some(client_id), None) => {
            let sessions = ConsoleIdentity::discover_for_tenant(issuer, client_id, origin, &relay.tenant, None)
                .await
                .map_err(|error| match error {
                    OidcError::Configuration => ConsoleError::Configuration,
                    _ => ConsoleError::Discovery,
                })?;
            router(
                Console {
                    origin: public,
                    oauth: load_oauth().await?,
                    sessions,
                },
                relay,
            )
        }
        (ConsoleAuthMode::TrustedProxy, None, Some(audience)) => {
            let config = DashboardAuthentication::trusted_proxy("console", "proxy", issuer, audience, origin)
                .map_err(|_| ConsoleError::Configuration)?;
            let proxy = TrustedProxy::discover(&config, relay.tenant.as_str())
                .await
                .map_err(|_| ConsoleError::Discovery)?;
            proxy_router(
                public,
                config.public_view(),
                proxy,
                load_oauth().await?,
                relay,
                auth_mode,
            )
        }
        (ConsoleAuthMode::JwtOnly, None, Some(audience)) => {
            let config = DashboardAuthentication::jwt_only("console", "jwt", issuer, audience, origin)
                .map_err(|_| ConsoleError::Configuration)?;
            let proxy = TrustedProxy::discover(&config, relay.tenant.as_str())
                .await
                .map_err(|_| ConsoleError::Discovery)?;
            proxy_router(
                public,
                config.public_view(),
                proxy,
                load_oauth().await?,
                relay,
                auth_mode,
            )
        }
        _ => return Err(ConsoleError::Configuration),
    };
    Ok(routes)
}
