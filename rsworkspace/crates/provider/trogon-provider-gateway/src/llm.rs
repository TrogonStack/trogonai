//! Standalone native Messages or streaming Responses. Operator policy selects a workload grant,
//! local identity and loopback port. The broker retains provider credentials.
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_nats::jetstream;
use axum::body::Bytes;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use trogon_connector_control::{connection_grants::ConnectionGrantReader, runtime::ConnectorRuntime};
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::{
    session_rpc::MessagesEndpoint,
    validation::session::oauth::{GatewayAccount, GatewaySelection},
};
use trogon_nats::NatsConfig;
use trogon_secrets_client::TenantAccount;
use trogon_std::env::SystemEnv;
use zeroize::Zeroizing;

use crate::operator::{connect_operator, load_policy};
use trogon_model_access::provider_connection::settings_rpc::{Caller, SettingsError};

#[path = "telemetry/inference.rs"]
pub mod telemetry;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    port: NonZeroU16,
    tenant_account: String,
    person: String,
    bearer_sha256: String,
    expires_unix_seconds: u64,
    confirmation_seed_file: PathBuf,
    account: GatewaySelection,
    history: History,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    grants_stream: String,
    grants_snapshots: String,
    grants_prefix: String,
    connections_stream: String,
    connections_snapshots: String,
    projections: String,
    catalog_prefix: String,
    app_prefix: String,
    connection_prefix: String,
}

impl History {
    async fn readers(
        self,
        js: jetstream::Context,
    ) -> Result<(Arc<ConnectorRuntime>, ConnectionGrantReader), SettingsError> {
        let grants = ConnectionGrantReader::new(
            js.clone(),
            js.get_stream(self.grants_stream)
                .await
                .map_err(|_| SettingsError::History)?,
            js.get_key_value(self.grants_snapshots)
                .await
                .map_err(|_| SettingsError::History)?,
            self.grants_prefix,
        )
        .map_err(|_| SettingsError::History)?;
        let connections = ConnectorRuntime::new(
            js.clone(),
            js.get_stream(self.connections_stream)
                .await
                .map_err(|_| SettingsError::History)?,
            js.get_key_value(self.connections_snapshots)
                .await
                .map_err(|_| SettingsError::History)?,
            js.get_key_value(self.projections)
                .await
                .map_err(|_| SettingsError::History)?,
            self.catalog_prefix,
            self.app_prefix,
            self.connection_prefix,
        )
        .map_err(|_| SettingsError::History)?;
        Ok((Arc::new(connections), grants))
    }
}

async fn confirmation_seed(path: &Path) -> Result<Zeroizing<[u8; 32]>, SettingsError> {
    if !path.is_absolute() {
        return Err(SettingsError::Policy);
    }
    let mut file = tokio::fs::File::open(path).await.map_err(|_| SettingsError::Policy)?;
    let metadata = file.metadata().await.map_err(|_| SettingsError::Policy)?;
    if !metadata.is_file() || metadata.len() != 32 {
        return Err(SettingsError::Policy);
    }
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o077 != 0 {
        return Err(SettingsError::Policy);
    }
    let mut seed = Zeroizing::new([0; 32]);
    file.read_exact(seed.as_mut())
        .await
        .map_err(|_| SettingsError::Policy)?;
    if *seed == [0; 32] {
        return Err(SettingsError::Policy);
    }
    Ok(seed)
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Telemetry(#[from] trogon_telemetry::TelemetryShutdownError),
}

pub async fn serve(path: &Path) -> Result<(), ServeError> {
    trogon_std::tls::install_default_crypto_provider();
    trogon_telemetry::init_logger(
        trogon_telemetry::ServiceName::TrogonAiLlmGateway,
        [],
        &SystemEnv,
        &trogon_std::fs::SystemFs,
    );
    let result = run(path).await;
    let shutdown = trogon_telemetry::shutdown_otel();
    result?;
    shutdown?;
    Ok(())
}

async fn run(path: &Path) -> Result<(), SettingsError> {
    let settings: Settings = load_policy(path).await?;
    let caller = Caller {
        tenant: TenantAccount::parse(&settings.tenant_account).map_err(|_| SettingsError::Policy)?,
        person: SubjectPrincipal::from_tokens("person", &settings.person).map_err(|_| SettingsError::Policy)?,
    };
    let mut digest = [0; 32];
    hex::decode_to_slice(&settings.bearer_sha256, &mut digest).map_err(|_| SettingsError::Policy)?;
    if digest == [0; 32] {
        return Err(SettingsError::Policy);
    }
    let now = Instant::now();
    let remaining = UNIX_EPOCH
        .checked_add(Duration::from_secs(settings.expires_unix_seconds))
        .and_then(|expiry| expiry.duration_since(SystemTime::now()).ok())
        .ok_or(SettingsError::Policy)?;
    let expires = now.checked_add(remaining).ok_or(SettingsError::Policy)?;
    let seed = confirmation_seed(&settings.confirmation_seed_file).await?;
    let client = connect_operator(&NatsConfig::from_env(&SystemEnv))
        .await
        .map_err(|_| SettingsError::Connection)?;
    let (connections, grants) = settings.history.readers(jetstream::new(client)).await?;
    let account = GatewayAccount::open(settings.account, &caller, seed, connections, grants)
        .await
        .map_err(|_| SettingsError::Policy)?;
    let address = (Ipv4Addr::LOCALHOST, settings.port.get());
    let listener = TcpListener::bind(address).await.map_err(|_| SettingsError::Endpoint)?;
    let endpoint = MessagesEndpoint::new(listener, caller, digest, expires)?;
    tracing::info!(port = address.1, "managed LLM gateway listening on loopback");
    endpoint
        .serve_standalone_instrumented(account, trogon_std::signal::shutdown_signal(), |router| {
            telemetry::Ingress::Standalone.instrument(router)
        })
        .await
}

/// The embedded host observes the entire operation at its outer socket,
/// including credential recovery and the final transfer to the caller.
pub async fn serve_bound(
    listener: TcpListener,
    caller: Caller,
    digest: [u8; 32],
    expires: Instant,
    account: GatewayAccount,
    shutdown: impl Future<Output = ()>,
) -> Result<(), SettingsError> {
    let address = listener.local_addr().map_err(|_| SettingsError::Endpoint)?;
    let endpoint = MessagesEndpoint::new(listener, caller, digest, expires)?;
    tracing::info!(port = address.port(), "managed LLM gateway listening on loopback");
    endpoint.serve_standalone(account, shutdown).await
}

/// Compose the Console's text prompt once, at the client boundary.
pub fn test_prompt_body(model: &str, prompt: &str) -> Bytes {
    serde_json::json!({
        "model": model, "stream": true, "store": false,
        "input": [{"role":"user", "content":[{"type":"input_text","text":prompt}]}]
    })
    .to_string()
    .into()
}

pub async fn send_test_prompt(
    port: NonZeroU16,
    bearer: &str,
    pin: &str,
    id: uuid::Uuid,
    model: &str,
    prompt: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    send_native_responses(port, bearer, pin, id, test_prompt_body(model, prompt)).await
}

/// Send one native Responses request unchanged to the pinned loopback listener.
pub async fn send_native_responses(
    port: NonZeroU16,
    bearer: &str,
    pin: &str,
    id: uuid::Uuid,
    body: Bytes,
) -> Result<reqwest::Response, reqwest::Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(70))
        .build()?
        .post(format!("http://127.0.0.1:{port}/v1/responses"))
        .bearer_auth(bearer)
        .header("x-trogonai-connection-sha256", pin)
        .header("idempotency-key", id.to_string())
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::HeaderMap, routing::post};
    use uuid::Uuid;

    #[tokio::test]
    async fn native_sender_preserves_wire_bytes_and_invocation_identity() {
        trogon_std::tls::install_default_crypto_provider();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
        let key = Uuid::new_v4();
        let bearer = Uuid::new_v4().to_string();
        let pin = "a".repeat(64);
        let body =
            Bytes::from_static(br#" { "model":"gpt-6", "stream":true, "input":"\u0061", "tools":[], "future":1.00 } "#);
        let expected_pin = pin.clone();
        let expected_auth = format!("Bearer {bearer}");
        let app = Router::new().route(
            "/v1/responses",
            post(move |headers: HeaderMap, bytes: Bytes| async move {
                let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
                if value("idempotency-key") != Some(key.to_string().as_str())
                    || value("content-type") != Some("application/json")
                    || value("accept") != Some("text/event-stream")
                    || value("x-trogonai-connection-sha256") != Some(expected_pin.as_str())
                    || value("authorization") != Some(expected_auth.as_str())
                {
                    return Err(axum::http::StatusCode::BAD_REQUEST);
                }
                Ok(bytes)
            }),
        );
        tokio::select! {
            result = axum::serve(listener, app) => panic!("unexpected listener termination: {result:?}"),
            result = async {
                let reply = send_native_responses(port, &bearer, &pin, key, body.clone()).await.unwrap();
                (reply.status(), reply.bytes().await.unwrap())
            } => {
                assert_eq!(result.0, reqwest::StatusCode::OK);
                assert_eq!(result.1, body);
            }
        }
    }
}
