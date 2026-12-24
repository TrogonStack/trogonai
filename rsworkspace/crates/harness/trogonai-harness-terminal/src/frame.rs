//! The bytes one message is carried in.

use crate::lifecycle::Action;
use crate::limits::MAX_HOST_FRAME_BYTES;
use crate::message::{
    CorrelationId, HostMessage, InvalidMessageEnvelopeError, MessageEnvelope, MessageKind, MessageKindMismatchError,
    MessagePayload,
};
use crate::protocol::{CURRENT_PROTOCOL_REVISION, PREVIOUS_PROTOCOL_REVISION, ProtocolCapabilities};
use crate::result::{ActionOutcome, StructuredErrorCode};

pub use crate::constants::HEADER_LEN;
use crate::constants::{ACTIONS, MAGIC};

/// Bytes that are not the head of a frame this build can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidFrameHeaderError {
    /// Fewer bytes than a header is.
    #[error("a frame begins with a {HEADER_LEN} byte header")]
    TruncatedFrame,
    /// Not this protocol at all.
    #[error("a frame begins with the four bytes that name this protocol")]
    InvalidFrameMagic,
    /// A kind byte naming nothing.
    #[error("a frame is a greeting, a request, a response or a cancellation")]
    InvalidFrameKind,
    /// A subject byte naming nothing the announced kind can be about.
    #[error("a frame's subject is an action of the kind it announces")]
    InvalidFrameSubject,
    /// A greeting claiming an exchange.
    #[error("a greeting precedes every exchange, so it belongs to none")]
    UnexpectedCorrelationId,
    /// Anything else claiming none.
    #[error("a request, a response and a cancellation each belong to an exchange")]
    MissingCorrelationId,
    /// A header this build cannot take the frame of.
    #[error(transparent)]
    Envelope(#[from] InvalidMessageEnvelopeError),
}

/// The name [`InvalidFrameHeaderError`] had before every error type ended in `Error`.
pub type InvalidFrameHeader = InvalidFrameHeaderError;

/// A payload that is not the one its header announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidFramePayloadError {
    /// Not as many bytes as the header said were coming.
    #[error("a frame carries the payload whose length its header announced")]
    InvalidHostFrame,
    /// A payload the header's own envelope will not have.
    #[error(transparent)]
    Envelope(#[from] InvalidMessageEnvelopeError),
}

/// The name [`InvalidFramePayloadError`] had before every error type ended in `Error`.
pub type InvalidFramePayload = InvalidFramePayloadError;

/// What a frame says about itself before its payload arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameHeader {
    revision: u16,
    kind: MessageKind,
    required_capabilities: ProtocolCapabilities,
    payload_len: u32,
}

impl FrameHeader {
    /// The header that announces the frame this envelope belongs to.
    #[must_use]
    pub const fn of(envelope: MessageEnvelope) -> Self {
        Self {
            revision: envelope.revision(),
            kind: envelope.kind(),
            required_capabilities: envelope.required_capabilities(),
            payload_len: envelope.payload_len(),
        }
    }

    /// What a frame's first [`HEADER_LEN`] bytes say.
    ///
    /// # Errors
    ///
    /// [`InvalidFrameHeaderError`] when the bytes are too few, do not name this
    /// protocol, name a kind or subject that is nothing, place a correlation id
    /// where the kind allows none or leave one out where the kind needs one, or
    /// describe a frame this build cannot take in.
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidFrameHeaderError> {
        let head: &[u8; HEADER_LEN] = bytes
            .get(..HEADER_LEN)
            .and_then(|head| head.try_into().ok())
            .ok_or(InvalidFrameHeaderError::TruncatedFrame)?;
        if head[..MAGIC.len()] != MAGIC {
            return Err(InvalidFrameHeaderError::InvalidFrameMagic);
        }

        let revision = u16::from_le_bytes([head[4], head[5]]);
        let correlation = u64::from_le_bytes(read_eight(head, 16));
        let kind = read_kind(head[6], head[7], correlation)?;
        let required_capabilities = ProtocolCapabilities::from_bits(u64::from_le_bytes(read_eight(head, 8)));
        let payload_len = u32::from_le_bytes([head[24], head[25], head[26], head[27]]);

        if revision < kind.oldest_revision() || revision > CURRENT_PROTOCOL_REVISION {
            return Err(InvalidMessageEnvelopeError::UnsupportedProtocolRevision(revision).into());
        }
        if !ProtocolCapabilities::KNOWN.holds(required_capabilities) {
            return Err(InvalidMessageEnvelopeError::UnknownRequiredCapability.into());
        }
        if payload_len as usize > MAX_HOST_FRAME_BYTES {
            return Err(InvalidMessageEnvelopeError::HostFrameTooLarge.into());
        }

        Ok(Self {
            revision,
            kind,
            required_capabilities,
            payload_len,
        })
    }

    /// The bytes this header is sent as.
    #[must_use]
    pub fn render(self) -> [u8; HEADER_LEN] {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[..MAGIC.len()].copy_from_slice(&MAGIC);
        bytes[4..6].copy_from_slice(&self.revision.to_le_bytes());
        let (kind, subject) = write_kind(self.kind);
        bytes[6] = kind;
        bytes[7] = subject;
        bytes[8..16].copy_from_slice(&self.required_capabilities.bits().to_le_bytes());
        let correlation = self.kind.correlation_id().map_or(0, CorrelationId::value);
        bytes[16..24].copy_from_slice(&correlation.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.payload_len.to_le_bytes());
        bytes
    }

    /// The envelope for the payload this header announced, if those are its
    /// bytes.
    ///
    /// # Errors
    ///
    /// [`InvalidFramePayloadError`] when the payload is not the length the header
    /// announced.
    pub fn envelope(self, payload: &[u8]) -> Result<MessageEnvelope, InvalidFramePayloadError> {
        if payload.len() != self.payload_len as usize {
            return Err(InvalidFramePayloadError::InvalidHostFrame);
        }
        Ok(MessageEnvelope::new(
            self.revision,
            self.kind,
            self.required_capabilities,
            payload,
        )?)
    }

    /// Which revision the frame is written in.
    #[must_use]
    pub const fn revision(self) -> u16 {
        self.revision
    }

    /// What the frame is.
    #[must_use]
    pub const fn kind(self) -> MessageKind {
        self.kind
    }

    /// What the far side must be able to do to read it.
    #[must_use]
    pub const fn required_capabilities(self) -> ProtocolCapabilities {
        self.required_capabilities
    }

    /// How many bytes follow the header.
    #[must_use]
    pub const fn payload_len(self) -> u32 {
        self.payload_len
    }
}

/// The eight bytes at `offset`, which the header layout guarantees are there.
const fn read_eight(head: &[u8; HEADER_LEN], offset: usize) -> [u8; 8] {
    [
        head[offset],
        head[offset + 1],
        head[offset + 2],
        head[offset + 3],
        head[offset + 4],
        head[offset + 5],
        head[offset + 6],
        head[offset + 7],
    ]
}

/// The kind and subject bytes a message is announced by.
const fn write_kind(kind: MessageKind) -> (u8, u8) {
    match kind {
        MessageKind::Hello => (0, 0),
        MessageKind::Request { action, .. } => (1, write_action(action)),
        MessageKind::Response { action, .. } => (2, write_action(action)),
        MessageKind::Cancel { .. } => (4, 0),
    }
}

/// The byte an action is announced by.
const fn write_action(action: Action) -> u8 {
    match action {
        Action::Start => 0,
        Action::Read => 1,
        Action::Screen => 2,
        Action::Write => 3,
        Action::Wait => 4,
        Action::Inspect => 5,
        Action::List => 6,
        Action::Resize => 7,
        Action::Signal => 8,
        Action::Close => 9,
    }
}

/// What a kind byte, a subject byte and a correlation word together say.
///
/// Here a [`MessageKind`] cannot hold the wrong one, so they are read together and the
/// disagreement is what is refused.
fn read_kind(kind: u8, subject: u8, correlation: u64) -> Result<MessageKind, InvalidFrameHeaderError> {
    let exchange = || {
        std::num::NonZeroU64::new(correlation)
            .map(CorrelationId::new)
            .ok_or(InvalidFrameHeaderError::MissingCorrelationId)
    };
    let action = || {
        ACTIONS
            .get(subject as usize)
            .copied()
            .ok_or(InvalidFrameHeaderError::InvalidFrameSubject)
    };
    match kind {
        0 if subject != 0 => Err(InvalidFrameHeaderError::InvalidFrameSubject),
        0 if correlation != 0 => Err(InvalidFrameHeaderError::UnexpectedCorrelationId),
        0 => Ok(MessageKind::Hello),
        1 => Ok(MessageKind::Request {
            correlation_id: exchange()?,
            action: action()?,
        }),
        2 => Ok(MessageKind::Response {
            correlation_id: exchange()?,
            action: action()?,
        }),
        4 if subject != 0 => Err(InvalidFrameHeaderError::InvalidFrameSubject),
        4 => Ok(MessageKind::Cancel {
            correlation_id: exchange()?,
        }),
        _ => Err(InvalidFrameHeaderError::InvalidFrameKind),
    }
}

/// A message that will not go on the wire.
///
/// Here the envelope is derived from the payload, so the two cannot disagree and there is
/// nothing of that to refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum UnsendableFrameError {
    /// A greeting claiming an exchange.
    #[error("a greeting precedes every exchange, so it belongs to none")]
    UnexpectedCorrelationId,
    /// Anything else claiming none.
    #[error("a request, a response and a cancellation each belong to an exchange")]
    MissingCorrelationId,
    /// A payload that would not write down.
    #[error("a payload is written down as JSON")]
    UnwritablePayload,
    /// A frame this build will not send.
    #[error(transparent)]
    Envelope(#[from] InvalidMessageEnvelopeError),
}

/// The name [`UnsendableFrameError`] had before every error type ended in `Error`.
pub type UnsendableFrame = UnsendableFrameError;

/// Bytes that are not one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum UnreadableFrameError {
    /// A head this build cannot act on.
    #[error(transparent)]
    Header(#[from] InvalidFrameHeaderError),
    /// Fewer bytes than the header said were coming.
    #[error("a frame carries the payload whose length its header announced")]
    TruncatedFrame,
    /// A payload the header will not have.
    #[error(transparent)]
    Payload(#[from] InvalidFramePayloadError),
    /// Bytes that are not the JSON of a payload.
    #[error("a frame's payload is the JSON of one message")]
    InvalidPayload,
    /// A payload that is not the one the header announced.
    #[error(transparent)]
    Mismatch(#[from] MessageKindMismatchError),
}

/// The name [`UnreadableFrameError`] had before every error type ended in `Error`.
pub type UnreadableFrame = UnreadableFrameError;

/// A frame that could not be taken off a reader.
#[derive(Debug, thiserror::Error)]
pub enum FrameReadError {
    /// The bytes arrived and were not one message.
    #[error(transparent)]
    Unreadable(#[from] UnreadableFrameError),
    /// The bytes did not arrive.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The bytes one message is sent as.
///
/// # Errors
///
/// [`UnsendableFrameError`] when a greeting is given an exchange or anything else is
/// not, when the payload will not write down, or when what it writes down to is
/// longer than a frame carries.
pub fn encode_frame(
    revision: u16,
    required_capabilities: ProtocolCapabilities,
    correlation_id: Option<CorrelationId>,
    payload: &MessagePayload,
) -> Result<Vec<u8>, UnsendableFrameError> {
    let kind = kind_for(payload, correlation_id)?;
    let written = write_payload(revision, payload)?;
    let envelope = MessageEnvelope::new(revision, kind, required_capabilities, &written)?;
    let mut bytes = Vec::with_capacity(HEADER_LEN + written.len());
    bytes.extend_from_slice(&FrameHeader::of(envelope).render());
    bytes.extend_from_slice(&written);
    Ok(bytes)
}

/// The message a frame's bytes are.
///
/// # Errors
///
/// [`UnreadableFrameError`] when the head is not one this build can act on, when
/// fewer or more bytes follow it than it announced, when those bytes are not
/// the JSON of a payload, or when the payload is not the one it announced.
pub fn decode_frame(bytes: &[u8]) -> Result<HostMessage, UnreadableFrameError> {
    let header = FrameHeader::decode(bytes)?;
    let payload_bytes = &bytes[HEADER_LEN..];
    if payload_bytes.len() < header.payload_len() as usize {
        return Err(UnreadableFrameError::TruncatedFrame);
    }
    let envelope = header.envelope(payload_bytes)?;
    let payload =
        serde_json::from_slice::<MessagePayload>(payload_bytes).map_err(|_| UnreadableFrameError::InvalidPayload)?;
    Ok(HostMessage::new(envelope, payload)?)
}

/// The next message on a reader.
///
/// # Errors
///
/// [`FrameReadError`] when the reader ends or fails, or when what it gave is
/// not one message.
pub fn read_frame<R: std::io::Read>(reader: &mut R) -> Result<HostMessage, FrameReadError> {
    let mut bytes = vec![0; HEADER_LEN];
    fill(reader, &mut bytes)?;
    let header = FrameHeader::decode(&bytes).map_err(UnreadableFrameError::from)?;
    bytes.resize(HEADER_LEN + header.payload_len() as usize, 0);
    fill(reader, &mut bytes[HEADER_LEN..])?;
    Ok(decode_frame(&bytes)?)
}

/// One message onto a writer, and out.
///
/// # Errors
///
/// Whatever the writer says.
pub fn write_frame<W: std::io::Write>(writer: &mut W, frame: &[u8]) -> std::io::Result<()> {
    writer.write_all(frame)?;
    writer.flush()
}

/// The answer a peer of `capabilities` can read.
///
/// A path outside the workspace is refused by its own error only to a peer that
/// knows that error; to any other it is a request that was not one.
#[must_use]
pub fn project_result_for_capabilities(outcome: ActionOutcome, capabilities: ProtocolCapabilities) -> ActionOutcome {
    let ActionOutcome::Failure(failure) = &outcome else {
        return outcome;
    };
    if failure.code != StructuredErrorCode::PathOutsideWorkspace
        || capabilities.holds(ProtocolCapabilities::PATH_OUTSIDE_WORKSPACE_ERROR)
    {
        return outcome;
    }
    let mut compatible = failure.clone();
    compatible.code = StructuredErrorCode::InvalidRequest;
    ActionOutcome::Failure(compatible)
}

/// A reader's next `into.len()` bytes.
fn fill<R: std::io::Read>(reader: &mut R, into: &mut [u8]) -> Result<(), FrameReadError> {
    reader.read_exact(into).map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            UnreadableFrameError::TruncatedFrame.into()
        } else {
            FrameReadError::Io(error)
        }
    })
}

/// What a payload is announced as, given the exchange it was sent in.
fn kind_for(
    payload: &MessagePayload,
    correlation_id: Option<CorrelationId>,
) -> Result<MessageKind, UnsendableFrameError> {
    let exchange = || correlation_id.ok_or(UnsendableFrameError::MissingCorrelationId);
    Ok(match payload {
        MessagePayload::Hello(_) if correlation_id.is_some() => {
            return Err(UnsendableFrameError::UnexpectedCorrelationId);
        }
        MessagePayload::Hello(_) => MessageKind::Hello,
        MessagePayload::Request(request) => MessageKind::Request {
            correlation_id: exchange()?,
            action: request.action(),
        },
        MessagePayload::Response(outcome) => MessageKind::Response {
            correlation_id: exchange()?,
            action: outcome.action(),
        },
        MessagePayload::Cancel => MessageKind::Cancel {
            correlation_id: exchange()?,
        },
    })
}

/// A payload written down for a peer reading `revision`.
fn write_payload(revision: u16, payload: &MessagePayload) -> Result<Vec<u8>, UnsendableFrameError> {
    let written = if revision == PREVIOUS_PROTOCOL_REVISION {
        serde_json::to_vec(&project_payload_v4(payload.clone()))
    } else {
        serde_json::to_vec(payload)
    };
    written.map_err(|_| UnsendableFrameError::UnwritablePayload)
}

/// A payload as a peer one revision back can read it.
fn project_payload_v4(payload: MessagePayload) -> MessagePayload {
    match payload {
        MessagePayload::Response(outcome) => MessagePayload::Response(Box::new(project_result_v4(*outcome))),
        other => other,
    }
}

/// An answer as a peer one revision back can read it.
///
/// Inspect no longer carries monitor summaries on the contracts wire, so there
/// is nothing a v4 peer lacks a name for on that path.
fn project_result_v4(outcome: ActionOutcome) -> ActionOutcome {
    outcome
}

#[cfg(test)]
mod tests;
