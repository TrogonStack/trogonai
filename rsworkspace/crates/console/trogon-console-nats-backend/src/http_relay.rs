//! Console-owned browser relay for the read-only NATS inventory.
//!
//! The provider Console relay remains the authentication boundary. This service
//! owns the browser RPC route, starts the scoped NATS worker, and forwards only
//! the admitted inventory request to that worker.
use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::http::{HeaderMap, HeaderValue};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message;
use connectrpc::{ConnectError, ErrorCode, Limits, RequestContext, Response, Router, ServiceResult, handler_fn};
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use serde::Deserialize;
use tokio::net::TcpListener;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::nats_administration::administration::v1alpha1::{
    GetEnvironmentInventoryRequest as InventoryQuery, GetEnvironmentInventoryResponse as InventoryView,
};
use url::Url;

use crate::{nats_administration, operator::connect_operator};

const NATS_ADMINISTRATION_RPC: &str = "trogonai.nats.administration.v1alpha1.NatsAdministrationService";
const NATS_ADMINISTRATION_METHOD: &str = "GetEnvironmentInventory";
const NATS_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid Console origin or tenant")]
    Configuration,
    #[error("Console NATS administration requires authenticated TLS to NATS")]
    Connection,
    #[error("Console NATS administration backend could not serve requests")]
    Serve,
}

struct BrowserRelay {
    origin: HeaderValue,
    tenant: TenantAccount,
    nats: NatsConfig,
    relay_port: u16,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct BoardCredential {
    token: String,
}

#[derive(Deserialize)]
struct ExternalSession {
    subject: String,
}

fn unavailable() -> ConnectError {
    ConnectError::new(ErrorCode::Unavailable, "NATS administration unavailable")
}

fn unauthenticated() -> ConnectError {
    ConnectError::new(ErrorCode::Unauthenticated, "sign in required")
}

fn fault(error: ReplyError) -> ConnectError {
    let ReplyError::Service(status) = error else {
        return unavailable();
    };
    let code = u32::try_from(status.code().to_i32())
        .ok()
        .and_then(ErrorCode::from_grpc_code)
        .unwrap_or(ErrorCode::Unknown);
    ConnectError::new(code, "NATS administration request failed")
}

fn same_origin(headers: &HeaderMap, origin: &HeaderValue) -> bool {
    let mut origins = headers.get_all("origin").iter();
    origins.next() == Some(origin) && origins.next().is_none()
}

fn person_from_id_token(token: &str) -> Result<SubjectPrincipal, ConnectError> {
    let payload = token
        .split('.')
        .nth(1)
        .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .ok_or_else(unavailable)?;
    let subject = payload
        .get("sub")
        .and_then(|value| value.as_str())
        .ok_or_else(unavailable)?;
    SubjectPrincipal::from_tokens("person", subject).map_err(|_| unavailable())
}

impl BrowserRelay {
    async fn direct_person(&self, headers: &HeaderMap) -> Result<SubjectPrincipal, ConnectError> {
        let cookie = headers
            .get("cookie")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(unauthenticated)?;
        let origin = self.origin.to_str().map_err(|_| unavailable())?;
        let reply = self
            .http
            .post(format!(
                "http://127.0.0.1:{}/internal/board-credential",
                self.relay_port
            ))
            .header("origin", origin)
            .header("cookie", cookie)
            .timeout(NATS_TIMEOUT)
            .send()
            .await
            .map_err(|_| unavailable())?;
        let status = reply.status().as_u16();
        if status == 401 || status == 403 {
            return Err(unauthenticated());
        }
        if !reply.status().is_success() {
            return Err(unavailable());
        }
        let credential: BoardCredential = reply.json().await.map_err(|_| unavailable())?;
        person_from_id_token(&credential.token)
    }

    async fn external_person(&self, headers: &HeaderMap) -> Result<SubjectPrincipal, ConnectError> {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(unauthenticated)?;
        let session = headers.get("trogonai-session").and_then(|value| value.to_str().ok());
        let mut request = self
            .http
            .get(format!("http://127.0.0.1:{}/auth/session", self.relay_port))
            .header("authorization", authorization)
            .timeout(NATS_TIMEOUT);
        if let Some(session) = session {
            request = request.header("trogonai-session", session);
        }
        let reply = request.send().await.map_err(|_| unavailable())?;
        let status = reply.status().as_u16();
        if status == 401 || status == 403 {
            return Err(unauthenticated());
        }
        if status == 409 {
            return Err(ConnectError::new(ErrorCode::Aborted, "dashboard session changed"));
        }
        if !reply.status().is_success() {
            return Err(unavailable());
        }
        let session: ExternalSession = reply.json().await.map_err(|_| unavailable())?;
        SubjectPrincipal::from_tokens("person", &session.subject).map_err(|_| unavailable())
    }

    async fn person(&self, headers: &HeaderMap) -> Result<SubjectPrincipal, ConnectError> {
        if headers.contains_key("authorization") {
            self.external_person(headers).await
        } else {
            self.direct_person(headers).await
        }
    }

    async fn inventory(&self, ctx: RequestContext, query: InventoryQuery) -> ServiceResult<InventoryView> {
        if !same_origin(ctx.headers(), &self.origin) {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "same origin required"));
        }
        if !nats_administration::validate_environment_id(&query.environment_id) {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "invalid NATS inventory request",
            ));
        }
        let person = self.person(ctx.headers()).await?;
        let inbox = DottedNatsToken::new(format!("_INBOX.{}.{}", self.tenant, person)).map_err(|_| unavailable())?;
        let client = connect_once_with_inbox_prefix(&self.nats, self.nats.auth.clone(), NATS_TIMEOUT, &inbox)
            .await
            .map_err(|_| unavailable())?;
        let subject = format!(
            "{}.nats.v1.{}.NatsAdministrationService.GetEnvironmentInventory",
            self.tenant, person
        );
        let request = async_nats::Request::new()
            .payload(query.encode_to_vec().into())
            .timeout(Some(NATS_TIMEOUT));
        let reply = client.send_request(subject, request).await.map_err(|_| unavailable())?;
        let view: InventoryView =
            decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).map_err(fault)?;
        if !nats_administration::matches_inventory(&query, &view) {
            return Err(ConnectError::new(ErrorCode::DataLoss, "unexpected NATS inventory"));
        }
        Response::ok(view)
    }

    fn service(self) -> Router {
        let browser = Arc::new(self);
        let inventory = handler_fn(move |ctx: RequestContext, query: InventoryQuery| {
            let browser = browser.clone();
            async move { browser.inventory(ctx, query).await }
        });
        let limits = Limits::default()
            .with_max_request_body_size(MAX_REQUEST_BYTES)
            .with_max_message_size(MAX_REQUEST_BYTES);
        Router::new()
            .route(NATS_ADMINISTRATION_RPC, NATS_ADMINISTRATION_METHOD, inventory)
            .with_route_limits(
                &format!("{NATS_ADMINISTRATION_RPC}/{NATS_ADMINISTRATION_METHOD}"),
                limits,
            )
    }
}

pub async fn run(
    origin: &str,
    tenant: &str,
    relay_port: u16,
    port: u16,
    access: std::path::PathBuf,
) -> Result<(), Error> {
    let public = Url::parse(origin)
        .ok()
        .filter(|url| url.scheme() == "https" && url.origin().ascii_serialization() == origin)
        .and_then(|_| HeaderValue::from_str(origin).ok())
        .ok_or(Error::Configuration)?;
    let tenant = TenantAccount::parse(tenant).map_err(|_| Error::Configuration)?;
    let nats = NatsConfig::from_env(&trogon_std::env::SystemEnv);
    let client = connect_operator(&nats).await.map_err(|_| Error::Connection)?;
    let service = nats_administration::serve(&client, access)
        .await
        .map_err(|_| Error::Serve)?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(NATS_TIMEOUT)
        .build()
        .map_err(|_| Error::Serve)?;
    let connect = BrowserRelay {
        origin: public,
        tenant,
        nats,
        relay_port,
        http,
    }
    .service()
    .into_axum_service();
    let router = axum::Router::new().fallback_service(connect);
    let listener = TcpListener::bind(SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)))
        .await
        .map_err(|_| Error::Serve)?;
    let serving = axum::serve(listener, router).with_graceful_shutdown(trogon_std::signal::shutdown_signal());
    let result = serving.await;
    service.stop().await.map_err(|_| Error::Serve)?;
    result.map_err(|_| Error::Serve)
}
