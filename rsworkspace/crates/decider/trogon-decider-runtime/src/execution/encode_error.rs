/// Why a proposed event could not be encoded for append.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError<EventTypeError, PayloadEncodeError> {
    /// A decided event could not provide its stored event type.
    #[error("command event type failed: {0}")]
    EventType(#[source] EventTypeError),
    /// A decided event could not encode its payload.
    #[error("command event encoding failed: {0}")]
    Payload(#[source] PayloadEncodeError),
}
