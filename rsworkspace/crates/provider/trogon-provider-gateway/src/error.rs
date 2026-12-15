#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Console(#[from] crate::console::ConsoleError),
    #[error(transparent)]
    SettingsReader(#[from] crate::settings_reader::ReaderError),
    #[error(transparent)]
    ModelRequest(#[from] crate::model_request::ModelRequestError),
    #[error(transparent)]
    ProviderConnection(#[from] crate::provider_connection_cli::ProviderConnectionCliError),
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    #[error(transparent)]
    Server(#[from] crate::server::ServerError),
    #[error(transparent)]
    TelemetryShutdown(#[from] trogon_telemetry::TelemetryShutdownError),
}
