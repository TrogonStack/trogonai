use agent_client_protocol::v1::schema::{
    CompleteElicitationNotification, CreateElicitationRequest, CreateElicitationResponse, CreateTerminalRequest,
    CreateTerminalResponse, ExtNotification, ExtRequest, ExtResponse, KillTerminalRequest, KillTerminalResponse,
    ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest, ReleaseTerminalResponse,
    RequestPermissionRequest, RequestPermissionResponse, SessionNotification, TerminalOutputRequest,
    TerminalOutputResponse, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest,
    WriteTextFileResponse,
};
use agent_client_protocol::{Error, Result};

handler_trait! {
    /// Bridge-owned replacement for the SDK's removed `Client` trait.
    ///
    /// See ADR#0020 for why this trait exists instead of implementing an SDK trait directly.
    ///
    /// The client proxy calls the notification methods (`session_notification`,
    /// `ext_notification`, `elicitation_complete`) one at a time, in arrival order, on
    /// its intake loop. They must hand the message off without waiting on the client,
    /// or they stall every later message.
    ClientHandler {
        /// The stored update consumer has established its starting position.
        /// Called on each connection. Return immediately to allow delivery.
        fn update_feed_ready(&self) {}

        async fn request_permission(&self, args: RequestPermissionRequest) -> Result<RequestPermissionResponse>;

        async fn session_notification(&self, args: SessionNotification) -> Result<()>;
    }
    unsupported {
        read_text_file(ReadTextFileRequest) -> ReadTextFileResponse;
        write_text_file(WriteTextFileRequest) -> WriteTextFileResponse;
        create_terminal(CreateTerminalRequest) -> CreateTerminalResponse;
        terminal_output(TerminalOutputRequest) -> TerminalOutputResponse;
        release_terminal(ReleaseTerminalRequest) -> ReleaseTerminalResponse;
        wait_for_terminal_exit(WaitForTerminalExitRequest) -> WaitForTerminalExitResponse;
        kill_terminal(KillTerminalRequest) -> KillTerminalResponse;
        ext_method(ExtRequest) -> ExtResponse;
        ext_notification(ExtNotification) -> ();
        elicitation_create(CreateElicitationRequest) -> CreateElicitationResponse;
        elicitation_complete(CompleteElicitationNotification) -> ();
    }
}

#[cfg(test)]
mod tests;
