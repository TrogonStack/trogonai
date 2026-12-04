use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::constants::NONCE_LEN;
use crate::envelope::Envelope;

/// A credential as it sits in a store: sealed material plus what is needed to open it again.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredCredential {
    pub(crate) version: u32,
    pub(crate) last_rotated: SystemTime,
    pub(crate) nonce: [u8; NONCE_LEN],
    pub(crate) ciphertext: Vec<u8>,
    pub(crate) envelope: Envelope,
}
