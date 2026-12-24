use crate::client_handler::ClientHandler;
use crate::ext_method_name::ext_protocol_method;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CompleteElicitationNotification, CreateElicitationRequest, CreateElicitationResponse, CreateTerminalRequest,
    CreateTerminalResponse, ExtNotification, ExtRequest, ExtResponse, KillTerminalRequest, KillTerminalResponse,
    ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest, ReleaseTerminalResponse,
    RequestPermissionRequest, RequestPermissionResponse, SessionNotification, TerminalOutputRequest,
    TerminalOutputResponse, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest,
    WriteTextFileResponse,
};
use agent_client_protocol::{Client, Error, Result, UntypedMessage};

/// Adapts a connection handle to the bridge-owned [`ClientHandler`] trait.
///
/// See ADR#0020: this is the SDK-connection-aware boundary shared by
/// `acp-nats-server` and `acp-nats-stdio`. Every method is a zero-cost
/// passthrough to the connection's outbound request/notification calls.
#[derive(Clone)]
pub struct ConnectionClient {
    cx: ConnectionTo<Client>,
}

impl ConnectionClient {
    pub fn new(cx: ConnectionTo<Client>) -> Self {
        Self { cx }
    }
}

passthrough! {
    ClientHandler for ConnectionClient;
    requests {
        request_permission(RequestPermissionRequest) -> RequestPermissionResponse;
        read_text_file(ReadTextFileRequest) -> ReadTextFileResponse;
        write_text_file(WriteTextFileRequest) -> WriteTextFileResponse;
        create_terminal(CreateTerminalRequest) -> CreateTerminalResponse;
        terminal_output(TerminalOutputRequest) -> TerminalOutputResponse;
        release_terminal(ReleaseTerminalRequest) -> ReleaseTerminalResponse;
        wait_for_terminal_exit(WaitForTerminalExitRequest) -> WaitForTerminalExitResponse;
        kill_terminal(KillTerminalRequest) -> KillTerminalResponse;
        elicitation_create(CreateElicitationRequest) -> CreateElicitationResponse;
    }
    notifications {
        session_notification(SessionNotification);
        elicitation_complete(CompleteElicitationNotification);
    }
}
