use agent_client_protocol::v1::schema::{
    ArchiveSessionRequest, ArchiveSessionResponse, AuthStatusRequest, AuthStatusResponse, AuthenticateRequest,
    AuthenticateResponse, CancelNotification, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, DisableProviderRequest, DisableProviderResponse, ExtNotification, ExtRequest, ExtResponse,
    ForkSessionRequest, ForkSessionResponse, InitializeRequest, InitializeResponse, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    LogoutRequest, LogoutResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    QuotaStatusRequest, QuotaStatusResponse, ResumeSessionRequest, ResumeSessionResponse, SessionOptionsRequest,
    SessionOptionsResponse, SessionStatusRequest, SessionStatusResponse, SetProviderRequest, SetProviderResponse,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse,
    SetSessionTitleRequest, SetSessionTitleResponse, UnarchiveSessionRequest, UnarchiveSessionResponse,
};
use agent_client_protocol::{Error, Result};

handler_trait! {
    /// Bridge-owned replacement for the SDK's removed `Agent` trait.
    ///
    /// See ADR#0020 for why this trait exists instead of implementing an SDK trait directly.
    AgentHandler {
        async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse>;

        /// `initialize` with the client's params exactly as sent. The typed
        /// request keeps only the members the schema names, so a member a vendor
        /// adds (such as `clientCapabilities.libtrogonai`, where trogonai-agent looks for the
        /// host tools a client offers) is lost in it. A handler that relays the
        /// handshake to another agent overrides this to pass the params on whole;
        /// the default reads them as an [`InitializeRequest`].
        async fn initialize_raw(&self, params: serde_json::Value) -> Result<InitializeResponse> {
            let args = serde_json::from_value(params).map_err(|e| Error::invalid_params().data(e.to_string()))?;
            self.initialize(args).await
        }

        async fn authenticate(&self, args: AuthenticateRequest) -> Result<AuthenticateResponse>;

        async fn new_session(&self, args: NewSessionRequest) -> Result<NewSessionResponse>;

        async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse>;

        async fn cancel(&self, args: CancelNotification) -> Result<()>;
    }
    unsupported {
        auth_status(AuthStatusRequest) -> AuthStatusResponse;
        quota_status(QuotaStatusRequest) -> QuotaStatusResponse;
        archive_session(ArchiveSessionRequest) -> ArchiveSessionResponse;
        unarchive_session(UnarchiveSessionRequest) -> UnarchiveSessionResponse;
        session_status(SessionStatusRequest) -> SessionStatusResponse;
        session_options(SessionOptionsRequest) -> SessionOptionsResponse;
        set_session_title(SetSessionTitleRequest) -> SetSessionTitleResponse;
        logout(LogoutRequest) -> LogoutResponse;
        load_session(LoadSessionRequest) -> LoadSessionResponse;
        set_session_mode(SetSessionModeRequest) -> SetSessionModeResponse;
        set_session_config_option(SetSessionConfigOptionRequest) -> SetSessionConfigOptionResponse;
        fork_session(ForkSessionRequest) -> ForkSessionResponse;
        resume_session(ResumeSessionRequest) -> ResumeSessionResponse;
        close_session(CloseSessionRequest) -> CloseSessionResponse;
        delete_session(DeleteSessionRequest) -> DeleteSessionResponse;
        list_sessions(ListSessionsRequest) -> ListSessionsResponse;
        ext_method(ExtRequest) -> ExtResponse;
        ext_notification(ExtNotification) -> ();
        list_providers(ListProvidersRequest) -> ListProvidersResponse;
        set_provider(SetProviderRequest) -> SetProviderResponse;
        disable_provider(DisableProviderRequest) -> DisableProviderResponse;
    }
}

#[cfg(test)]
mod tests;
