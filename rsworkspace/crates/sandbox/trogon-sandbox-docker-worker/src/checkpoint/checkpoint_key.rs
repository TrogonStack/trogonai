//! A checkpoint encryption key and how it is loaded from a key file.
use std::path::Path;

use aws_lc_rs::aead::{AES_256_GCM, LessSafeKey, UnboundKey};
use hkdf::Hkdf;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::checkpoint_key_error::CheckpointKeyError;
use super::constants::{KEY_DERIVATION_INFO, KEY_ID_LEN, KEY_LEN};

/// A checkpoint key, identified by a fingerprint that reveals nothing about it.
pub struct CheckpointKey {
    id: String,
    key: Zeroizing<[u8; KEY_LEN]>,
}

impl CheckpointKey {
    pub fn load(path: &Path) -> Result<Self, CheckpointKeyError> {
        let text = Zeroizing::new(
            std::fs::read_to_string(path).map_err(|source| CheckpointKeyError::Read {
                path: path.to_owned(),
                source,
            })?,
        );
        crate::telemetry::warn_if_key_shared(path);
        Self::from_hex(text.trim()).ok_or_else(|| CheckpointKeyError::Format { path: path.to_owned() })
    }

    fn from_hex(text: &str) -> Option<Self> {
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        hex::decode_to_slice(text, key.as_mut_slice()).ok()?;
        Some(Self::from_bytes(key))
    }

    pub fn from_bytes(key: Zeroizing<[u8; KEY_LEN]>) -> Self {
        let fingerprint = Sha256::digest(key.as_slice());
        let mut id = hex::encode(fingerprint);
        id.truncate(KEY_ID_LEN);
        Self { id, key }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The AES-256-GCM key for the archive sealed with `salt`.
    ///
    /// AWS-LC rather than a pure-Rust cipher: an unoptimised build of a
    /// generic AES-GCM took seconds per tens of megabytes, where AWS-LC's
    /// assembly is as fast in a debug build as in a release one.
    pub(super) fn cipher(&self, salt: &[u8]) -> LessSafeKey {
        let mut archive_key = Zeroizing::new([0u8; KEY_LEN]);
        Hkdf::<Sha256>::new(Some(salt), self.key.as_slice())
            .expand(KEY_DERIVATION_INFO, archive_key.as_mut_slice())
            .unwrap_or_else(|_| unreachable!("HKDF-SHA256 always yields {KEY_LEN} bytes"));
        let key = UnboundKey::new(&AES_256_GCM, archive_key.as_slice())
            .unwrap_or_else(|_| unreachable!("AES-256-GCM takes a {KEY_LEN}-byte key"));
        LessSafeKey::new(key)
    }
}
