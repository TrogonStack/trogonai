//! Deployment policy and process lifecycle for the settings workers.
use std::path::PathBuf;

use trogon_nats::NatsConfig;
use trogon_std::env::SystemEnv;

pub(crate) use trogon_model_access::provider_connection::settings_rpc::{
    Caller, Operation, SettingsError, command_id, fault, serve, serve_on, unavailable,
};
use trogon_provider_gateway::operator::connect_operator;
pub(crate) use trogon_provider_gateway::operator::load_policy;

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
