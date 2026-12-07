use std::fmt;

use nkeys::XKey;
use trogon_std::SecretString;

use crate::RequesterXkey;

pub trait AccountIdentityProbeSealer: Send + Sync + 'static {
    fn open(&self, sealed: &[u8], sender: &RequesterXkey) -> Result<Vec<u8>, ProbeSealError>;
}

/// Opens worker-sealed probes with custody's private xkey. The sender key is
/// the registered worker's xkey, so an arbitrary sealer is not admitted.
pub struct XkeyAccountIdentityProbeSealer {
    custody: XKey,
}

impl XkeyAccountIdentityProbeSealer {
    pub fn from_seed(seed: &SecretString) -> Result<Self, ProbeSealError> {
        let custody = XKey::from_seed(seed.as_str()).map_err(|_| ProbeSealError::InvalidCustodyKey)?;
        Ok(Self { custody })
    }

    pub fn from_xkey(custody: XKey) -> Self {
        Self { custody }
    }

    pub fn public_key(&self) -> String {
        self.custody.public_key()
    }
}

impl AccountIdentityProbeSealer for XkeyAccountIdentityProbeSealer {
    fn open(&self, sealed: &[u8], sender: &RequesterXkey) -> Result<Vec<u8>, ProbeSealError> {
        self.custody
            .open(sealed, sender.key())
            .map_err(|_| ProbeSealError::Open)
    }
}

impl fmt::Debug for XkeyAccountIdentityProbeSealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XkeyAccountIdentityProbeSealer")
            .field("public_key", &self.custody.public_key())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProbeSealError {
    #[error("custody account-identity xkey is invalid")]
    InvalidCustodyKey,
    #[error("account-identity probe could not be opened from its registered worker")]
    Open,
}
