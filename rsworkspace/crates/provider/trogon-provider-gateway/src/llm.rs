//! Standalone native Messages. Operator policy selects a workload grant,
//! local identity and loopback port. The broker retains provider credentials.
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_nats::jetstream;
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
        .serve_standalone(account, trogon_std::signal::shutdown_signal())
        .await
}
