use crate::PeerMcpErrorCode;

#[derive(thiserror::Error)]
pub enum PeerMcpError {
    #[error("Peer request was cancelled; remote outcome is uncertain. Retry with the same identifiers.")]
    RequestCancelled,
    #[error("Peer enrollment is unconfirmed; lease expiry remains the fallback.")]
    EnrollmentUncertain,
    #[error("Peer connector is detached; start a new connector runtime.")]
    Detached,
    #[error("Peer detach was not confirmed; lease expiry remains the fallback.")]
    Detach(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Peer detach was not confirmed; lease expiry remains the fallback.")]
    DetachDeadline,
    #[error("Peer hook deadline elapsed; retry the same prompt identity. Remote outcome is uncertain.")]
    PromptDeadline,
    #[error("Peer connector has not enrolled a native session.")]
    Unbound,
    #[error("This connector belongs to another native session; reconnect it for this session.")]
    NativeSessionChanged,
    #[error("Peer tool arguments are invalid.")]
    InvalidArguments(#[source] serde_json::Error),
    #[error("Peer service returned an invalid delivery assignment.")]
    InvalidBatch(#[source] trogon_peer_context::PeerContextError),
    #[error("Peer connector configuration is invalid.")]
    InvalidConfig(#[source] trogon_peer::PeerValueError),
    #[error("Peer tool arguments are invalid.")]
    InvalidHostIdentity(#[source] trogon_peer::PeerValueError),
    #[error("{0}")]
    InvalidToolArguments(crate::ToolArgumentError),
    #[error("{0}")]
    InvalidModelInput(crate::ToolArgumentError),
    #[error(
        "recipient_peer_id {} is your own peerId; a message to yourself never reaches another peer. To answer a \
         delivered message, use its sender_peer_id. {recipients}",
        .own.as_str()
    )]
    OwnRecipient {
        own: trogon_peer::PeerId,
        recipients: crate::RecipientList,
    },
    #[error(
        "No peer you can message has recipient_peer_id {}; check that all 64 characters were copied exactly. \
         {recipients}",
        .recipient.as_str()
    )]
    UnknownRecipient {
        recipient: trogon_peer::PeerId,
        recipients: crate::RecipientList,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error(
        "No delivered peer messages have batch_id {}; do not retry it. {}",
        crate::model_text::quoted(.requested.as_str()),
        crate::waiting_batch::WaitingBatch(.waiting.as_ref())
    )]
    UnknownBatch {
        requested: trogon_peer::BatchId,
        waiting: Option<trogon_peer::BatchId>,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("Peer service returned invalid operation metadata.")]
    InvalidMetadata,
    #[error("Peer service returned invalid operation metadata.")]
    MetadataEncoding(#[source] serde_json::Error),
    #[error("Peer service returned an invalid enrollment.")]
    InvalidEnrollment,
    #[error("Peer service returned an invalid enrollment.")]
    InvalidEnrollmentIdentity(#[source] trogon_peer::PeerValueError),
    #[error("Peer operation is not available in this adapter layer.")]
    UnsupportedTool,
    #[error("Peer batch retry content is unavailable; its original preparation record is retained.")]
    RetryContentUnavailable,
    #[error("Peer hook output could not be encoded.")]
    Encode(#[source] serde_json::Error),
    #[error("Peer service is unavailable; pending delivery remains queued.")]
    Enroll(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Peer service is unavailable; pending delivery remains queued.")]
    Prepare(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Peer application acknowledgment was not confirmed; retry the same batch.")]
    Acknowledge(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Peer metadata is unavailable.")]
    Roster(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Peer send outcome was not confirmed; retry with the same idempotency key.")]
    Send(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Peer metadata is unavailable.")]
    Status(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Team channel operation was not confirmed; retry with the same identifiers.")]
    TeamChannel(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Team work operation was not confirmed; retry with the same identifiers.")]
    TeamWork(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Team job operation was not confirmed; retry with the same identifiers.")]
    TeamJob(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl std::fmt::Debug for PeerMcpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

impl PeerMcpError {
    pub const fn code(&self) -> crate::PeerMcpErrorCode {
        match self {
            Self::RequestCancelled => PeerMcpErrorCode::RequestCancelled,
            Self::EnrollmentUncertain => PeerMcpErrorCode::EnrollmentUncertain,
            Self::Detached => PeerMcpErrorCode::Detached,
            Self::Detach(_) => PeerMcpErrorCode::Detach,
            Self::DetachDeadline => PeerMcpErrorCode::DetachDeadline,
            Self::PromptDeadline => PeerMcpErrorCode::PromptDeadline,
            Self::Unbound => PeerMcpErrorCode::Unbound,
            Self::NativeSessionChanged => PeerMcpErrorCode::NativeSessionChanged,
            Self::InvalidArguments(_) => PeerMcpErrorCode::InvalidArguments,
            Self::InvalidBatch(_) => PeerMcpErrorCode::InvalidBatch,
            Self::InvalidConfig(_) => PeerMcpErrorCode::InvalidConfig,
            Self::InvalidHostIdentity(_) => PeerMcpErrorCode::InvalidHostIdentity,
            Self::InvalidToolArguments(_) => PeerMcpErrorCode::InvalidArguments,
            Self::InvalidModelInput(_) => PeerMcpErrorCode::InvalidModelInput,
            Self::OwnRecipient { .. } => PeerMcpErrorCode::OwnRecipient,
            Self::UnknownRecipient { .. } => PeerMcpErrorCode::UnknownRecipient,
            Self::UnknownBatch { .. } => PeerMcpErrorCode::UnknownBatch,
            Self::InvalidMetadata => PeerMcpErrorCode::InvalidMetadata,
            Self::MetadataEncoding(_) => PeerMcpErrorCode::MetadataEncoding,
            Self::InvalidEnrollment => PeerMcpErrorCode::InvalidEnrollment,
            Self::InvalidEnrollmentIdentity(_) => PeerMcpErrorCode::InvalidEnrollmentIdentity,
            Self::UnsupportedTool => PeerMcpErrorCode::UnsupportedTool,
            Self::RetryContentUnavailable => PeerMcpErrorCode::RetryContentUnavailable,
            Self::Encode(_) => PeerMcpErrorCode::Encode,
            Self::Enroll(_) => PeerMcpErrorCode::Enroll,
            Self::Prepare(_) => PeerMcpErrorCode::Prepare,
            Self::Acknowledge(_) => PeerMcpErrorCode::Acknowledge,
            Self::Roster(_) => PeerMcpErrorCode::Roster,
            Self::Send(_) => PeerMcpErrorCode::Send,
            Self::Status(_) => PeerMcpErrorCode::Status,
            Self::TeamChannel(_) => PeerMcpErrorCode::TeamChannel,
            Self::TeamWork(_) => PeerMcpErrorCode::TeamWork,
            Self::TeamJob(_) => PeerMcpErrorCode::TeamJob,
        }
    }
}
