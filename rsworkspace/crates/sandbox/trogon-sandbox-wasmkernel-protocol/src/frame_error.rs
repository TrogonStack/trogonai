use std::io;

/// The bytes on the stream are not a frame of this protocol. No variant quotes the bytes, which can hold secrets.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("the stream failed: {0}")]
    Io(#[from] io::Error),
    #[error("a message of {0} bytes is over the limit")]
    MessageTooLong(usize),
    #[error("a payload of {0} bytes is over the limit")]
    PayloadTooLong(usize),
    #[error("the stream ended inside a frame")]
    CutShort,
    #[error("this message takes no payload")]
    UnexpectedPayload,
    /// serde_json quotes the unknown name or bad value in its own text, so only the position is kept.
    #[error("the message is not valid at line {line} column {column}")]
    Message { line: usize, column: usize },
}

impl From<serde_json::Error> for FrameError {
    fn from(e: serde_json::Error) -> Self {
        Self::Message {
            line: e.line(),
            column: e.column(),
        }
    }
}
