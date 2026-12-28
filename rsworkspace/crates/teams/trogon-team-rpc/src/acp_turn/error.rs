//! Redacted ACP turn failures. Never include Peer text, prompt bodies, or
//! agent error payloads that could carry untrusted content.

use std::fmt;

/// Safe, stable failure classes for [`super::AcpTurn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTurnError {
    InvalidPrefix,
    InvalidSession,
    InvalidMessageId,
    Busy,
    TimedOut,
    Cancelled,
    Refused,
    Failed,
    EmptyReply,
    ClientStopped,
}

impl AcpTurnError {
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::InvalidPrefix => "invalid_acp_prefix",
            Self::InvalidSession => "invalid_acp_session",
            Self::InvalidMessageId => "invalid_message_id",
            Self::Busy => "acp_turn_busy",
            Self::TimedOut => "acp_turn_timed_out",
            Self::Cancelled => "acp_turn_cancelled",
            Self::Refused => "acp_turn_refused",
            Self::Failed => "acp_turn_failed",
            Self::EmptyReply => "acp_turn_empty_reply",
            Self::ClientStopped => "acp_client_stopped",
        }
    }
}

impl fmt::Display for AcpTurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for AcpTurnError {}

/// Map a bridge/agent failure onto a redacted class. Agent messages and data
/// payloads are discarded: they may contain Peer assignment text.
pub(super) fn redact_agent_error(error: &agent_client_protocol::Error) -> AcpTurnError {
    let message = error.message.to_ascii_lowercase();
    if message.contains("timed out") || message.contains("timeout") {
        return AcpTurnError::TimedOut;
    }
    AcpTurnError::Failed
}
