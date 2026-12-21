use crate::KeyCapability;

/// A provider operation that uses a key. The key-state matrix distinguishes
/// wrapping from unwrapping because a decrypt-only key may still open an
/// existing envelope (ADR#0023, ADR#0030). It distinguishes signing from
/// publishing verification keys for the same reason: a key that no longer
/// signs still publishes what verifies the signatures it already made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyUsage {
    Wrap,
    Unwrap,
    Sign,
    PublishVerificationKeys,
}

impl KeyUsage {
    /// The capability a bound key must declare before this use reaches a provider.
    pub fn required_capability(self) -> KeyCapability {
        match self {
            Self::Wrap | Self::Unwrap => KeyCapability::EnvelopeWrapping,
            Self::Sign | Self::PublishVerificationKeys => KeyCapability::JwsSigning,
        }
    }
}
