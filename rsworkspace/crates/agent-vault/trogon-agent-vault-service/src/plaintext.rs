//! The one type that holds a submitted secret value.
//!
//! It has no `Debug`, `Display`, `Serialize` or `Clone`, so a tracing field, a
//! reply body or an event cannot be built from it by accident, and it zeroes
//! its buffer on drop. The only way out is [`Plaintext::expose`], called by
//! the [`VaultSecretStore`](crate::ports::VaultSecretStore) adapter that
//! writes it.

use zeroize::Zeroizing;

/// A password or environment secret value on its way to the Secret Store.
pub struct Plaintext(Zeroizing<String>);

impl Plaintext {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// The value, for the Secret Store adapter only.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A card as the processor's hosted capture saw it, named by an opaque handle.
/// The handle is not the PAN or CVV; it is only valid at the processor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureHandle(String);

impl CaptureHandle {
    pub fn parse(raw: impl Into<String>) -> Option<Self> {
        let raw = raw.into();
        (!raw.trim().is_empty()).then_some(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
