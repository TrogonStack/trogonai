use crate::KeyUsage;

/// The explicit key states of ADR#0023 Decision 6. For a customer managed key
/// this is desired and observed state, never enforced state: the provider is
/// authoritative (ADR#0030). The provider-side denial is observed on the next
/// attempted operation and is not a sixth state. For a signing key,
/// `DecryptOnly` means verify-only: it stops signing but keeps publishing the
/// keys that verify what it already signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyState {
    Active,
    DecryptOnly,
    Disabled,
    PendingDestruction,
    Destroyed,
}

impl KeyState {
    pub fn permits(self, usage: KeyUsage) -> bool {
        match self {
            Self::Active => true,
            Self::DecryptOnly => matches!(usage, KeyUsage::Unwrap | KeyUsage::PublishVerificationKeys),
            Self::Disabled | Self::PendingDestruction | Self::Destroyed => false,
        }
    }
}
