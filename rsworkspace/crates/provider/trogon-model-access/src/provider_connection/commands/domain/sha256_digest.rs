use sha2::{Digest, Sha256};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Sha256Digest([u8; 32]);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Sha256DigestError {
    #[error("digest algorithm must be sha256")]
    UnsupportedAlgorithm,
    #[error("sha256 digest must be 32 bytes, got {actual}")]
    InvalidLength { actual: usize },
}

impl Sha256Digest {
    pub fn from_digest(digest: &v1alpha1::Digest) -> Result<Self, Sha256DigestError> {
        if digest.algorithm != "sha256" {
            return Err(Sha256DigestError::UnsupportedAlgorithm);
        }
        let bytes: [u8; 32] = digest
            .value
            .as_slice()
            .try_into()
            .map_err(|_| Sha256DigestError::InvalidLength {
                actual: digest.value.len(),
            })?;
        Ok(Self(bytes))
    }

    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    pub fn is_digest_of(&self, bytes: &[u8]) -> bool {
        self.0 == Sha256::digest(bytes).as_slice()
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
