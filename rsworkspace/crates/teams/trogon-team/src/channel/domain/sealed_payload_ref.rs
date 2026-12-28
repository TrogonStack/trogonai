use serde::{Deserialize, Serialize};

use super::super::ChannelError;

/// Immutable claim-check reference to sealed bytes. Channel events never carry plaintext.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedPayloadRef {
    locator: String,
    sha256: [u8; 32],
}

impl SealedPayloadRef {
    pub fn new(locator: impl Into<String>, sha256: [u8; 32]) -> Result<Self, ChannelError> {
        let locator = locator.into();
        if locator.is_empty() {
            return Err(ChannelError::InvalidPayloadRef);
        }
        Ok(Self { locator, sha256 })
    }

    pub fn locator(&self) -> &str {
        &self.locator
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }
}
