//! Redacted ACP turn failures. Never include Peer text, prompt bodies, or
//! agent error payloads that could carry untrusted content.

/// Safe, stable failure classes for [`super::AcpTurn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AcpTurnError {
    #[error("invalid_acp_prefix")]
    InvalidPrefix,
    #[error("invalid_acp_session")]
    InvalidSession,
    #[error("invalid_message_id")]
    InvalidMessageId,
    #[error("acp_turn_busy")]
    Busy,
    #[error("acp_turn_timed_out")]
    TimedOut,
    #[error("acp_turn_cancelled")]
    Cancelled,
    #[error("acp_turn_refused")]
    Refused,
    #[error("acp_turn_failed")]
    Failed,
    #[error("acp_turn_empty_reply")]
    EmptyReply,
    #[error("acp_client_stopped")]
    ClientStopped,
}

/// Map a bridge/agent failure onto a redacted class. Agent messages and data
/// payloads are discarded: they may contain Peer assignment text.
pub(super) fn redact_agent_error(error: &agent_client_protocol::Error) -> AcpTurnError {
    let message = error.message.to_ascii_lowercase();
    if message.contains("timed out") || message.contains("timeout") {
        return AcpTurnError::TimedOut;
    }
    AcpTurnError::Failed
}
