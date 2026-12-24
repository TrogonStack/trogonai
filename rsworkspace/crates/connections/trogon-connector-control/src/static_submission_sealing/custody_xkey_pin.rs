use std::fmt;

use nkeys::XKey;

/// The custody static-submission public key pinned from authoritative boot or
/// registration material.
///
/// This value is never accepted from a request. A deployment constructs it
/// from the same reviewed custody identity that authenticates the management
/// edge.
#[derive(Clone)]
pub struct CustodyXkeyPin {
    key: XKey,
    encoded: String,
}

impl CustodyXkeyPin {
    /// Parses a custody curve public key.
    pub fn from_public_key(raw: &str) -> Result<Self, CustodyXkeyPinError> {
        let key = XKey::from_public_key(raw).map_err(|_| CustodyXkeyPinError::PublicKey)?;
        Ok(Self {
            key,
            encoded: raw.to_owned(),
        })
    }

    /// The pinned public key in NATS xkey form.
    pub fn public_key(&self) -> &str {
        &self.encoded
    }

    pub(crate) fn key(&self) -> &XKey {
        &self.key
    }
}

impl fmt::Debug for CustodyXkeyPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CustodyXkeyPin").field(&self.encoded).finish()
    }
}

/// A custody public-key pin is malformed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CustodyXkeyPinError {
    /// The configured pin is not a NATS curve public key.
    #[error("custody public-key pin is not a curve public key")]
    PublicKey,
}
