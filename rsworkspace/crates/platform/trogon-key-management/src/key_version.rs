use std::num::NonZeroU32;

/// One version of a provider key. Versions start at 1 and only grow; a
/// signature names the version that made it so a verifier can pick the
/// matching public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyVersion(NonZeroU32);

impl KeyVersion {
    pub fn new(version: u32) -> Result<Self, KeyVersionError> {
        NonZeroU32::new(version).map(Self).ok_or(KeyVersionError)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("key versions start at 1")]
pub struct KeyVersionError;
