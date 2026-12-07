use std::fmt;

use nkeys::XKey;

use super::CustodyXkeyPin;

/// The management edge's registered private xkey.
#[derive(Clone)]
pub struct ManagementEdgeXkey(XKey);

impl ManagementEdgeXkey {
    /// Loads the edge's curve seed.
    pub fn from_seed(seed: &str) -> Result<Self, ManagementEdgeXkeyError> {
        XKey::from_seed(seed)
            .map(Self)
            .map_err(|_| ManagementEdgeXkeyError::Seed)
    }

    /// The public half registered with custody.
    pub fn public_key(&self) -> String {
        self.0.public_key()
    }

    pub(crate) fn seal(
        &self,
        plaintext: &[u8],
        recipient: &CustodyXkeyPin,
    ) -> Result<Vec<u8>, ManagementEdgeXkeyError> {
        self.0
            .seal(plaintext, recipient.key())
            .map_err(|_| ManagementEdgeXkeyError::Seal)
    }
}

impl fmt::Debug for ManagementEdgeXkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ManagementEdgeXkey").field(&self.0.public_key()).finish()
    }
}

/// A management-edge xkey could not be loaded or used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ManagementEdgeXkeyError {
    /// The configured seed is not a NATS curve seed.
    #[error("management-edge xkey seed is not a curve seed")]
    Seed,
    /// The xkey box could not be sealed.
    #[error("static submission xkey sealing failed")]
    Seal,
}
