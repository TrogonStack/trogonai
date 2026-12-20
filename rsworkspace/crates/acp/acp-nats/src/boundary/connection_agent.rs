use crate::agent_handler::AgentHandler;
use crate::ext_method_name::ext_protocol_method;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AGENT_METHOD_NAMES, ArchiveSessionRequest, ArchiveSessionResponse, AuthStatusRequest, AuthStatusResponse,
    AuthenticateRequest, AuthenticateResponse, CancelNotification, CloseSessionRequest, CloseSessionResponse,
    DeleteSessionRequest, DeleteSessionResponse, DisableProviderRequest, DisableProviderResponse, ExtNotification,
    ExtRequest, ExtResponse, ForkSessionRequest, ForkSessionResponse, InitializeRequest, InitializeResponse,
    ListProvidersRequest, ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LoadSessionResponse, LogoutRequest, LogoutResponse, NewSessionRequest, NewSessionResponse, PromptRequest,
    PromptResponse, QuotaStatusRequest, QuotaStatusResponse, ResumeSessionRequest, ResumeSessionResponse,
    SessionOptionsRequest, SessionOptionsResponse, SessionStatusRequest, SessionStatusResponse, SetProviderRequest,
    SetProviderResponse, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse, SetSessionTitleRequest, SetSessionTitleResponse, UnarchiveSessionRequest,
    UnarchiveSessionResponse,
};
use agent_client_protocol::{Agent, Error, Result, UntypedMessage};

/// Adapts a connection to an agent peer to the bridge-owned [`AgentHandler`] trait.
///
/// The mirror of [`ConnectionClient`](super::ConnectionClient): where that type
/// lets the bridge call *into* a client it is connected to, this one lets a host
/// call *into* an agent it spawned. Every method is a zero-cost passthrough to
/// the connection's outbound request/notification calls (ADR#0020).
#[derive(Clone)]
pub struct ConnectionAgent {
    cx: ConnectionTo<Agent>,
}

impl ConnectionAgent {
    pub fn new(cx: ConnectionTo<Agent>) -> Self {
        Self { cx }
    }
}

passthrough! {
    AgentHandler for ConnectionAgent;
    requests {
        auth_status(AuthStatusRequest) -> AuthStatusResponse;
        quota_status(QuotaStatusRequest) -> QuotaStatusResponse;
        archive_session(ArchiveSessionRequest) -> ArchiveSessionResponse;
        unarchive_session(UnarchiveSessionRequest) -> UnarchiveSessionResponse;
        session_options(SessionOptionsRequest) -> SessionOptionsResponse;
        session_status(SessionStatusRequest) -> SessionStatusResponse;
        set_session_title(SetSessionTitleRequest) -> SetSessionTitleResponse;
        initialize(InitializeRequest) -> InitializeResponse;
        authenticate(AuthenticateRequest) -> AuthenticateResponse;
        logout(LogoutRequest) -> LogoutResponse;
        new_session(NewSessionRequest) -> NewSessionResponse;
        load_session(LoadSessionRequest) -> LoadSessionResponse;
        prompt(PromptRequest) -> PromptResponse;
        set_session_mode(SetSessionModeRequest) -> SetSessionModeResponse;
        set_session_config_option(SetSessionConfigOptionRequest) -> SetSessionConfigOptionResponse;
        fork_session(ForkSessionRequest) -> ForkSessionResponse;
        resume_session(ResumeSessionRequest) -> ResumeSessionResponse;
        close_session(CloseSessionRequest) -> CloseSessionResponse;
        delete_session(DeleteSessionRequest) -> DeleteSessionResponse;
        list_sessions(ListSessionsRequest) -> ListSessionsResponse;
        list_providers(ListProvidersRequest) -> ListProvidersResponse;
        set_provider(SetProviderRequest) -> SetProviderResponse;
        disable_provider(DisableProviderRequest) -> DisableProviderResponse;
    }
    notifications {
        cancel(CancelNotification);
    }

    async fn initialize_raw(&self, params: serde_json::Value) -> Result<InitializeResponse> {
        let request = UntypedMessage {
            method: AGENT_METHOD_NAMES.initialize.to_string(),
            params,
        };
        let value = self.cx.send_request(request).block_task().await?;
        serde_json::from_value(value).map_err(Error::into_internal_error)
    }
}

#[cfg(test)]
mod tests;
