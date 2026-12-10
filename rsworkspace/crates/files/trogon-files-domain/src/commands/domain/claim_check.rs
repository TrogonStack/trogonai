use std::fmt;

use buffa::MessageField;
use trogonai_proto::files::types_v1alpha1 as types;
use uuid::Uuid;

use super::text::{TextFieldError, bounded_text};
use super::{AttemptNumber, FileImportId};
use crate::constants::IMPORT_OBJECT_PREFIX;

const STORAGE_REF_MAX_LEN: usize = 1024;
const SHA256_ALGORITHM: &str = "sha256";
const SHA256_LEN: usize = 32;

/// The object name a claim check points at.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageLocator(String);

/// A SHA-256 digest of the stored bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256Digest([u8; SHA256_LEN]);

/// Where the bytes of a stored import live and what they hash to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClaimCheck {
    storage_ref: StorageLocator,
    digest: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaimCheckError {
    #[error("claim_check is missing")]
    Missing,
    #[error("claim_check.storage_ref is missing")]
    MissingStorageRef,
    #[error(transparent)]
    StorageRef(#[from] TextFieldError),
    #[error("claim_check.digest is missing")]
    MissingDigest,
    #[error("claim_check.digest algorithm '{algorithm}' is not sha256")]
    UnsupportedAlgorithm { algorithm: String },
    #[error("claim_check.digest is {len} bytes, not {SHA256_LEN}")]
    DigestLength { len: usize },
}

impl StorageLocator {
    pub fn new(value: impl Into<String>) -> Result<Self, TextFieldError> {
        bounded_text("claim_check.storage_ref", value, STORAGE_REF_MAX_LEN).map(Self)
    }

    /// The object name one delivery writes:
    /// `imports/{file_import_id}/{attempt}/{delivery_nonce}` (ADR#0108,
    /// section 7). The nonce is fresh per delivery, so no name is written twice.
    pub fn for_delivery(file_import_id: &FileImportId, attempt: AttemptNumber, delivery_nonce: Uuid) -> Self {
        Self(format!(
            "{}{}",
            attempt_prefix(file_import_id, attempt),
            delivery_nonce.hyphenated()
        ))
    }

    /// Whether this name lies directly under the given attempt's prefix, so a
    /// worker cannot record an object another import or attempt wrote.
    pub fn names_attempt(&self, file_import_id: &FileImportId, attempt: AttemptNumber) -> bool {
        self.0
            .strip_prefix(&attempt_prefix(file_import_id, attempt))
            .is_some_and(|nonce| !nonce.is_empty() && !nonce.contains('/'))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StorageLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn attempt_prefix(file_import_id: &FileImportId, attempt: AttemptNumber) -> String {
    format!("{IMPORT_OBJECT_PREFIX}/{file_import_id}/{attempt}/")
}

impl Sha256Digest {
    pub const fn new(bytes: [u8; SHA256_LEN]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; SHA256_LEN] {
        &self.0
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("sha256:")?;
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl ClaimCheck {
    pub fn new(storage_ref: StorageLocator, digest: Sha256Digest) -> Self {
        Self { storage_ref, digest }
    }

    pub fn storage_ref(&self) -> &StorageLocator {
        &self.storage_ref
    }

    pub fn digest(&self) -> &Sha256Digest {
        &self.digest
    }

    pub fn to_proto(&self) -> types::ClaimCheck {
        types::ClaimCheck {
            storage_ref: MessageField::some(types::StorageLocator {
                value: self.storage_ref.0.clone(),
            }),
            digest: MessageField::some(types::Digest {
                algorithm: SHA256_ALGORITHM.to_string(),
                value: self.digest.0.to_vec(),
            }),
        }
    }
}

impl TryFrom<&types::ClaimCheck> for ClaimCheck {
    type Error = ClaimCheckError;

    fn try_from(value: &types::ClaimCheck) -> Result<Self, Self::Error> {
        let storage_ref = value
            .storage_ref
            .as_option()
            .ok_or(ClaimCheckError::MissingStorageRef)?;
        let digest = value.digest.as_option().ok_or(ClaimCheckError::MissingDigest)?;
        if digest.algorithm != SHA256_ALGORITHM {
            return Err(ClaimCheckError::UnsupportedAlgorithm {
                algorithm: digest.algorithm.clone(),
            });
        }
        let bytes: [u8; SHA256_LEN] =
            digest
                .value
                .as_slice()
                .try_into()
                .map_err(|_| ClaimCheckError::DigestLength {
                    len: digest.value.len(),
                })?;
        Ok(Self {
            storage_ref: StorageLocator::new(storage_ref.value.clone())?,
            digest: Sha256Digest(bytes),
        })
    }
}

#[cfg(test)]
mod tests;
