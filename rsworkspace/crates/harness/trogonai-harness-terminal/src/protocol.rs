//! Which revision of the terminal protocol is spoken, and what it can do.

use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};

pub use crate::constants::{
    COMPATIBILITY_HELLO_REVISION, CURRENT_PROTOCOL_REVISION, OLDEST_HELLO_REVISION, PREVIOUS_PROTOCOL_REVISION,
};

/// What a peer says it can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProtocolCapabilities(u64);

impl ProtocolCapabilities {
    /// Authority is issued in generations, so an older grant can be retired.
    pub const AUTHORITY_GENERATIONS: Self = Self(1 << 0);
    /// A screen can be saved and restored.
    pub const SCREEN_CHECKPOINTS: Self = Self(1 << 1);
    /// A tmux session can be recovered after the host goes away.
    pub const TMUX_RECOVERY: Self = Self(1 << 2);
    /// A path outside the workspace is refused by its own error rather than a
    /// general one.
    pub const PATH_OUTSIDE_WORKSPACE_ERROR: Self = Self(1 << 3);
    /// A signal reaches every process the session started, not just the one
    /// it started first.
    pub const COMPLETE_PROCESS_TREE_SIGNALS: Self = Self(1 << 4);

    /// Every capability this build knows the name of.
    pub const KNOWN: Self = Self(
        Self::AUTHORITY_GENERATIONS.0
            | Self::SCREEN_CHECKPOINTS.0
            | Self::TMUX_RECOVERY.0
            | Self::PATH_OUTSIDE_WORKSPACE_ERROR.0
            | Self::COMPLETE_PROCESS_TREE_SIGNALS.0,
    );

    /// The capabilities a peer's word claims.
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// The word to send.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Whether every capability in `other` is among these.
    #[must_use]
    pub const fn holds(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// These capabilities and `other`'s together.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Only the capabilities this build knows the name of.
    #[must_use]
    pub const fn known_only(self) -> Self {
        Self(self.0 & Self::KNOWN.0)
    }

    /// The capabilities both of these claim.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// The capabilities in these that `other` does not claim.
    #[must_use]
    pub const fn missing_from(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Whether these are any capabilities at all.
    #[must_use]
    pub const fn any(self) -> bool {
        self.0 != 0
    }

    /// Whether any capability in `other` is among these.
    #[must_use]
    pub const fn holds_any(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

/// A range whose oldest revision is newer than its newest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a protocol range runs from the oldest revision to the newest")]
pub struct InvalidProtocolRangeError;

/// The name [`InvalidProtocolRangeError`] had before every error type ended in `Error`.
pub type InvalidProtocolRange = InvalidProtocolRangeError;

/// The revisions a peer speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ProtocolRangeWire", into = "ProtocolRangeWire")]
pub struct ProtocolRange {
    minimum: NonZeroU16,
    current: u16,
}

impl ProtocolRange {
    /// What this build speaks.
    pub const LOCAL: Self = Self {
        minimum: match NonZeroU16::new(PREVIOUS_PROTOCOL_REVISION) {
            Some(minimum) => minimum,
            None => unreachable!(),
        },
        current: CURRENT_PROTOCOL_REVISION,
    };

    /// A range, if it is one.
    ///
    /// # Errors
    ///
    /// [`InvalidProtocolRangeError`] when the oldest revision is newer than the
    /// newest, which names no revision at all.
    pub const fn new(minimum: NonZeroU16, current: u16) -> Result<Self, InvalidProtocolRangeError> {
        if minimum.get() > current {
            Err(InvalidProtocolRangeError)
        } else {
            Ok(Self { minimum, current })
        }
    }

    /// The oldest revision spoken.
    #[must_use]
    pub const fn minimum(self) -> u16 {
        self.minimum.get()
    }

    /// The newest revision spoken.
    #[must_use]
    pub const fn current(self) -> u16 {
        self.current
    }
}

/// A greeting that requires something it does not claim, or something nobody
/// knows the name of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidProtocolHelloError {
    /// A capability is required that this build has never heard of.
    #[error("this greeting requires a capability nobody here knows the name of")]
    UnknownRequiredCapability,
    /// A capability is required that the greeting itself does not claim.
    #[error("this greeting requires a capability it does not claim")]
    RequiredCapabilityNotClaimed,
}

/// The name [`InvalidProtocolHelloError`] had before every error type ended in `Error`.
pub type InvalidProtocolHello = InvalidProtocolHelloError;

/// What a peer says when it opens a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ProtocolHelloWire", into = "ProtocolHelloWire")]
pub struct ProtocolHello {
    range: ProtocolRange,
    capabilities: ProtocolCapabilities,
    required_capabilities: ProtocolCapabilities,
}

impl ProtocolHello {
    /// A greeting, if what it requires is something it could have.
    ///
    /// # Errors
    ///
    /// [`InvalidProtocolHelloError`] when it requires a capability this build has
    /// never heard of, or one it does not itself claim.
    pub const fn new(
        range: ProtocolRange,
        capabilities: ProtocolCapabilities,
        required_capabilities: ProtocolCapabilities,
    ) -> Result<Self, InvalidProtocolHelloError> {
        if required_capabilities.missing_from(ProtocolCapabilities::KNOWN).any() {
            return Err(InvalidProtocolHelloError::UnknownRequiredCapability);
        }
        if required_capabilities.missing_from(capabilities).any() {
            return Err(InvalidProtocolHelloError::RequiredCapabilityNotClaimed);
        }
        Ok(Self {
            range,
            capabilities,
            required_capabilities,
        })
    }

    /// Which revisions it speaks.
    #[must_use]
    pub const fn range(self) -> ProtocolRange {
        self.range
    }

    /// What it says it can do.
    #[must_use]
    pub const fn capabilities(self) -> ProtocolCapabilities {
        self.capabilities
    }

    /// What it will not go on without.
    #[must_use]
    pub const fn required_capabilities(self) -> ProtocolCapabilities {
        self.required_capabilities
    }

    /// What this greeting and a host's come to, this side being the client.
    ///
    /// Both sides have to be able to do everything the other requires, and
    /// there has to be a revision they both speak. What is agreed is the newest
    /// revision they share and the capabilities they both claim, less anything
    /// this build does not know the name of.
    #[must_use]
    pub fn negotiate(self, host: Self) -> Negotiation {
        let missing = host
            .required_capabilities
            .missing_from(self.capabilities)
            .with(self.required_capabilities.missing_from(host.capabilities));
        if missing.any() {
            return Negotiation::Incompatible(ProtocolIncompatibility {
                reason: IncompatibilityReason::RequiredCapabilityMissing,
                client_range: self.range,
                host_range: host.range,
                missing_capabilities: missing,
            });
        }

        let minimum = self.range.minimum().max(host.range.minimum());
        let current = self.range.current().min(host.range.current());
        if minimum > current {
            return Negotiation::Incompatible(ProtocolIncompatibility {
                reason: IncompatibilityReason::RevisionMismatch,
                client_range: self.range,
                host_range: host.range,
                missing_capabilities: ProtocolCapabilities::default(),
            });
        }

        Negotiation::Compatible(NegotiatedProtocol {
            revision: current,
            capabilities: self.capabilities.intersect(host.capabilities).known_only(),
        })
    }
}

/// Why two peers cannot talk to each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IncompatibilityReason {
    /// There is no revision they both speak.
    RevisionMismatch,
    /// One of them needs something the other cannot do.
    RequiredCapabilityMissing,
}

/// What two peers could not agree on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProtocolIncompatibility {
    /// Why they could not agree.
    pub reason: IncompatibilityReason,
    /// What the client speaks.
    pub client_range: ProtocolRange,
    /// What the host speaks.
    pub host_range: ProtocolRange,
    /// What one of them needed and the other could not do.
    pub missing_capabilities: ProtocolCapabilities,
}

/// What two peers agreed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NegotiatedProtocol {
    /// The revision they will speak.
    pub revision: u16,
    /// What they will both do.
    pub capabilities: ProtocolCapabilities,
}

/// What came of two peers greeting each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Negotiation {
    /// They agreed.
    Compatible(NegotiatedProtocol),
    /// They did not.
    Incompatible(ProtocolIncompatibility),
}

/// A range as it is written down, which is two revisions and no promise that
/// the older one is older.
#[derive(Serialize, Deserialize)]
struct ProtocolRangeWire {
    minimum: NonZeroU16,
    current: u16,
}

impl TryFrom<ProtocolRangeWire> for ProtocolRange {
    type Error = InvalidProtocolRangeError;

    fn try_from(wire: ProtocolRangeWire) -> Result<Self, Self::Error> {
        Self::new(wire.minimum, wire.current)
    }
}

impl From<ProtocolRange> for ProtocolRangeWire {
    fn from(range: ProtocolRange) -> Self {
        Self {
            minimum: range.minimum,
            current: range.current,
        }
    }
}

/// A greeting as it is written down, which is a range and two sets of bits.
#[derive(Serialize, Deserialize)]
struct ProtocolHelloWire {
    range: ProtocolRange,
    capabilities: ProtocolCapabilities,
    required_capabilities: ProtocolCapabilities,
}

impl TryFrom<ProtocolHelloWire> for ProtocolHello {
    type Error = InvalidProtocolHelloError;

    fn try_from(wire: ProtocolHelloWire) -> Result<Self, Self::Error> {
        Self::new(wire.range, wire.capabilities, wire.required_capabilities)
    }
}

impl From<ProtocolHello> for ProtocolHelloWire {
    fn from(hello: ProtocolHello) -> Self {
        Self {
            range: hello.range,
            capabilities: hello.capabilities,
            required_capabilities: hello.required_capabilities,
        }
    }
}

#[cfg(test)]
mod tests;
