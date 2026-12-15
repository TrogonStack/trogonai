use crate::{JwsAlgorithm, KeyVersion};

/// A JWS signature in its final encoding, with the key version that made it.
/// Its algorithm is the signing key's, published with that key's version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JwsSignature {
    version: KeyVersion,
    bytes: Vec<u8>,
}

impl JwsSignature {
    /// Checks `bytes` has the exact length `algorithm` produces.
    pub fn new(algorithm: JwsAlgorithm, version: KeyVersion, bytes: Vec<u8>) -> Result<Self, JwsSignatureError> {
        if bytes.len() != algorithm.signature_len() {
            return Err(JwsSignatureError);
        }
        Ok(Self { version, bytes })
    }

    pub fn version(&self) -> KeyVersion {
        self.version
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("signature length does not match its algorithm")]
pub struct JwsSignatureError;
