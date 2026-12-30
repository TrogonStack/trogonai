#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Claude(#[from] crate::claude::ClaudeError),
    #[error(transparent)]
    Llm(#[from] trogon_provider_gateway::llm::ServeError),
    #[error(transparent)]
    Console(#[from] crate::console::ConsoleError),
    #[error(transparent)]
    SettingsRpc(#[from] crate::settings_rpc::SettingsError),
    #[error(transparent)]
    ModelRequest(#[from] crate::model_request::ModelRequestError),
    #[error(transparent)]
    ProviderConnection(#[from] crate::provider_connection_cli::ProviderConnectionCliError),
    #[error(transparent)]
    SessionApproval(#[from] crate::session_approval::SessionApprovalError),
    #[error(transparent)]
    SessionApprovalConfig(#[from] crate::session_approval_config::SessionApprovalConfigError),
    #[cfg(feature = "trusted-acp-peer")]
    #[error(transparent)]
    HandoffJournalCheck(#[from] crate::handoff_journal_check::HandoffJournalCheckError),
    #[cfg(feature = "trusted-acp-peer")]
    #[error(transparent)]
    HandoffJournalExport(#[from] crate::handoff_journal_export::ExportError),
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    #[error(transparent)]
    Server(#[from] crate::server::ServerError),
    #[error(transparent)]
    TelemetryShutdown(#[from] trogon_telemetry::TelemetryShutdownError),
}
