//! Deployment policy and process lifecycle for the settings workers.
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt;
use trogon_nats::NatsConfig;
use trogon_std::env::SystemEnv;

use crate::constants::MAX_ACCESS_BYTES;
use crate::model_request::connect_operator;
pub(crate) use trogon_model_access::provider_connection::settings_rpc::{
    Caller, Operation, SettingsError, command_id, fault, serve, unavailable,
};

pub(crate) async fn load_policy<T: DeserializeOwned>(path: &Path) -> Result<T, SettingsError> {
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

pub(crate) async fn run(
    access: PathBuf,
    start: impl AsyncFnOnce(&async_nats::Client, PathBuf) -> Result<async_nats::service::Service, SettingsError>,
) -> Result<(), SettingsError> {
    let client = connect_operator(&NatsConfig::from_env(&SystemEnv))
        .await
        .map_err(|_| SettingsError::Connection)?;
    let service = start(&client, access).await?;
    trogon_std::signal::shutdown_signal().await;
    service.stop().await.map_err(|_| SettingsError::Serve)
}
