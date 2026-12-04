//! What the two sides of the terminal protocol say to each other.
//!
//! What a frame off the wire says is another matter, since bytes say whatever
//! they say. `MissingCorrelationId`, `UnexpectedCorrelationId` and
//! `InvalidHostFrame` are therefore refused in [`crate::frame`], where bytes
//! become a kind and a payload becomes an envelope.
//!
//! What is left is the one thing two separately built values can still disagree
//! about: whether the payload is the payload the envelope announced. That is
//! [`MessageKindMismatchError`], and it is checked where the two are put together.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::lifecycle::Action;
use crate::limits::MAX_HOST_FRAME_BYTES;
use crate::protocol::{
    CURRENT_PROTOCOL_REVISION, OLDEST_HELLO_REVISION, PREVIOUS_PROTOCOL_REVISION, ProtocolCapabilities, ProtocolHello,
};
use crate::request::ActionRequest;
use crate::result::ActionOutcome;

/// Which exchange a message belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CorrelationId(NonZeroU64);

impl CorrelationId {
    /// The id of one exchange.
    #[must_use]
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    /// The number to send.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0.get()
    }
}

/// Something a host says without being asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostEvent {
    /// A session changed state.
    Lifecycle,
    /// A session wrote something.
    Output,
    /// What can be done about a screen changed.
    ScreenRecovery,
    /// A grant was taken back.
    AuthorityRevoked,
}

impl HostEvent {
    /// The name this event is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lifecycle => "lifecycle",
            Self::Output => "output",
            Self::ScreenRecovery => "screen_recovery",
            Self::AuthorityRevoked => "authority_revoked",
        }
    }
}

/// What a message is, and which exchange it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageKind {
    /// A greeting, which begins no exchange because it precedes them all.
    Hello,
    /// Something asked.
    Request {
        /// Which exchange this begins.
        correlation_id: CorrelationId,
        /// What is being asked.
        action: Action,
    },
    /// The answer to something asked.
    Response {
        /// Which exchange this answers.
        correlation_id: CorrelationId,
        /// What was asked.
        action: Action,
    },
    /// Calling off something asked.
    Cancel {
        /// Which exchange is being called off.
        correlation_id: CorrelationId,
    },
}

impl MessageKind {
    /// Which exchange this belongs to, for the messages that belong to one.
    #[must_use]
    pub const fn correlation_id(self) -> Option<CorrelationId> {
        match self {
            Self::Hello => None,
            Self::Request { correlation_id, .. }
            | Self::Response { correlation_id, .. }
            | Self::Cancel { correlation_id } => Some(correlation_id),
        }
    }

    /// What is being asked or answered, for the messages that ask or answer.
    #[must_use]
    pub const fn action(self) -> Option<Action> {
        match self {
            Self::Request { action, .. } | Self::Response { action, .. } => Some(action),
            Self::Hello | Self::Cancel { .. } => None,
        }
    }

    /// The oldest revision this kind of message may be written in.
    ///
    /// A greeting reaches further back than anything else, because it is what a
    /// peer sends before either side knows how old the other is.
    #[must_use]
    pub const fn oldest_revision(self) -> u16 {
        match self {
            Self::Hello => OLDEST_HELLO_REVISION,
            Self::Request { .. } | Self::Response { .. } | Self::Cancel { .. } => PREVIOUS_PROTOCOL_REVISION,
        }
    }
}

/// A frame this build cannot take in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidMessageEnvelopeError {
    /// Written in a revision this build does not read.
    #[error("this build reads revisions {} through {CURRENT_PROTOCOL_REVISION}", .0)]
    UnsupportedProtocolRevision(u16),
    /// Requiring something this build has never heard of.
    #[error("a frame cannot require a capability nobody here knows")]
    UnknownRequiredCapability,
    /// Longer than one frame.
    #[error("a frame carries at most {MAX_HOST_FRAME_BYTES} bytes")]
    HostFrameTooLarge,
}

/// The name [`InvalidMessageEnvelopeError`] had before every error type ended in `Error`.
pub type InvalidMessageEnvelope = InvalidMessageEnvelopeError;

/// What a frame says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageEnvelope {
    revision: u16,
    kind: MessageKind,
    required_capabilities: ProtocolCapabilities,
    payload_len: u32,
}

impl MessageEnvelope {
    /// An envelope for a frame, if this build can take that frame in.
    ///
    /// # Errors
    ///
    /// [`InvalidMessageEnvelopeError`] when the revision is one this build does not
    /// read, when the frame requires a capability nobody here knows, or when
    /// the payload is longer than a frame carries.
    pub fn new(
        revision: u16,
        kind: MessageKind,
        required_capabilities: ProtocolCapabilities,
        payload: &[u8],
    ) -> Result<Self, InvalidMessageEnvelopeError> {
        if revision < kind.oldest_revision() || revision > CURRENT_PROTOCOL_REVISION {
            return Err(InvalidMessageEnvelopeError::UnsupportedProtocolRevision(revision));
        }
        if !ProtocolCapabilities::KNOWN.holds(required_capabilities) {
            return Err(InvalidMessageEnvelopeError::UnknownRequiredCapability);
        }
        let Ok(payload_len) = u32::try_from(payload.len()) else {
            return Err(InvalidMessageEnvelopeError::HostFrameTooLarge);
        };
        if payload.len() > MAX_HOST_FRAME_BYTES {
            return Err(InvalidMessageEnvelopeError::HostFrameTooLarge);
        }
        Ok(Self {
            revision,
            kind,
            required_capabilities,
            payload_len,
        })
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

    /// How long the payload is.
    #[must_use]
    pub const fn payload_len(self) -> u32 {
        self.payload_len
    }
}

/// What a message carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "MessagePayloadWire", into = "MessagePayloadWire")]
pub enum MessagePayload {
    /// A greeting.
    Hello(ProtocolHello),
    /// Something asked of a terminal session.
    Request(Box<ActionRequest>),
    /// What came of it.
    Response(Box<ActionOutcome>),
    /// Nothing, because calling something off says everything in the envelope.
    Cancel,
}

impl MessagePayload {
    /// What is being asked or answered, for the payloads that ask or answer.
    #[must_use]
    pub const fn action(&self) -> Option<Action> {
        match self {
            Self::Request(request) => Some(request.action()),
            Self::Response(outcome) => Some(outcome.action()),
            Self::Hello(_) | Self::Cancel => None,
        }
    }
}

/// What a message carries, as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MessagePayloadWire {
    Hello(ProtocolHello),
    Request(Box<ActionRequest>),
    Response(Box<ActionOutcome>),
    Cancel {},
}

impl From<MessagePayloadWire> for MessagePayload {
    fn from(wire: MessagePayloadWire) -> Self {
        match wire {
            MessagePayloadWire::Hello(hello) => Self::Hello(hello),
            MessagePayloadWire::Request(request) => Self::Request(request),
            MessagePayloadWire::Response(response) => Self::Response(response),
            MessagePayloadWire::Cancel {} => Self::Cancel,
        }
    }
}

impl From<MessagePayload> for MessagePayloadWire {
    fn from(payload: MessagePayload) -> Self {
        match payload {
            MessagePayload::Hello(hello) => Self::Hello(hello),
            MessagePayload::Request(request) => Self::Request(request),
            MessagePayload::Response(response) => Self::Response(response),
            MessagePayload::Cancel => Self::Cancel {},
        }
    }
}

/// A payload that is not the payload its envelope announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a message carries what its envelope says it carries")]
pub struct MessageKindMismatchError;

/// The name [`MessageKindMismatchError`] had before every error type ended in `Error`.
pub type MessageKindMismatch = MessageKindMismatchError;

/// One message, and what the frame around it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMessage {
    envelope: MessageEnvelope,
    payload: MessagePayload,
}

impl HostMessage {
    /// A message, if the payload is the one the envelope announced.
    ///
    /// # Errors
    ///
    /// [`MessageKindMismatchError`] when the payload is a different kind of thing
    /// from what the envelope says, or answers a different action.
    pub fn new(envelope: MessageEnvelope, payload: MessagePayload) -> Result<Self, MessageKindMismatchError> {
        let announced = match (envelope.kind(), &payload) {
            (MessageKind::Hello, MessagePayload::Hello(_)) | (MessageKind::Cancel { .. }, MessagePayload::Cancel) => {
                true
            }
            (MessageKind::Request { .. }, MessagePayload::Request(_))
            | (MessageKind::Response { .. }, MessagePayload::Response(_)) => {
                envelope.kind().action() == payload.action()
            }
            _ => false,
        };
        if announced {
            Ok(Self { envelope, payload })
        } else {
            Err(MessageKindMismatchError)
        }
    }

    /// What the frame says about itself.
    #[must_use]
    pub const fn envelope(&self) -> MessageEnvelope {
        self.envelope
    }

    /// What the message carries.
    #[must_use]
    pub const fn payload(&self) -> &MessagePayload {
        &self.payload
    }
}

#[cfg(test)]
mod tests;
