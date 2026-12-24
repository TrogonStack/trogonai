//! Shared deployment policy and authenticated NATS access for the gateway binaries.
mod constants;

use constants::MAX_ACCESS_BYTES;
use serde::de::DeserializeOwned;
use std::path::Path;
use tokio::io::AsyncReadExt;
use trogon_model_access::provider_connection::settings_rpc::{NATS_TIMEOUT, SettingsError};
use trogon_nats::{NatsAuth, NatsConfig, NatsTls};

#[derive(Debug, thiserror::Error)]
pub enum OperatorError {
    #[error("provider operations require authenticated NATS over TLS")]
    NatsSecurity,
    #[error("could not connect to the configured NATS server")]
    NatsConnect,
}

pub async fn load_policy<T: DeserializeOwned>(path: &Path) -> Result<T, SettingsError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| SettingsError::Policy)?
        .take(MAX_ACCESS_BYTES + 1);
    let mut text = String::new();
    if file
        .read_to_string(&mut text)
        .await
        .map_err(|_| SettingsError::Policy)?
        > MAX_ACCESS_BYTES as usize
    {
        return Err(SettingsError::Policy);
    }
    toml::from_str(&text).map_err(|_| SettingsError::Policy)
}

pub async fn connect_operator(nats: &NatsConfig) -> Result<async_nats::Client, OperatorError> {
    validate_nats_security(nats)?;
    trogon_nats::connect_once(nats, nats.auth.clone(), NATS_TIMEOUT)
        .await
        .map_err(|_| OperatorError::NatsConnect)
}

pub fn validate_nats_security(settings: &NatsConfig) -> Result<(), OperatorError> {
    let Ok(NatsTls::Enabled { client_cert, .. }) = &settings.tls else {
        return Err(OperatorError::NatsSecurity);
    };
    if matches!(settings.auth, NatsAuth::None) && client_cert.is_none() {
        return Err(OperatorError::NatsSecurity);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
