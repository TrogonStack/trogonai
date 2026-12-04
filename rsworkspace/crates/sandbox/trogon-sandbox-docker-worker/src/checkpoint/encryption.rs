//! Seal checkpoint archives before they leave the host. A CRIU checkpoint holds
//! the sandbox's memory, so credentials and open documents would otherwise sit
//! in the registry in plain text.
//!
//! Each archive is sealed under its own AES-256-GCM key, derived with HKDF from
//! the configured key and a random salt, so no key ever encrypts two archives.
//! The checkpoint name, format, key id and algorithm are authenticated with the
//! ciphertext, so changing any of them makes decryption fail. The registry,
//! repository and artifact reference are not bound, so a copy of the archive
//! together with those annotations still opens wherever it is stored. These
//! checks apply only to an archive that is opened as encrypted: while plaintext
//! checkpoints are allowed, a registry writer can replace the archive with a
//! valid plaintext one, which restores without any check. Require encryption
//! or verify signatures to rule that out.
//! Sealed layout: salt, nonce, then ciphertext with its tag.
use std::collections::BTreeMap;

use aws_lc_rs::aead::{Aad, MAX_TAG_LEN, Nonce};
use rand_core::{OsRng, RngCore};

use super::checkpoint_key::CheckpointKey;
use super::checkpoint_key_error::CheckpointKeyError;
use super::checkpoint_policy::CheckpointPolicy;
use super::constants::{
    CHECKPOINT_NAME_ANNOTATION, ENCRYPTION_ALGORITHM, ENCRYPTION_ANNOTATION, FORMAT_ANNOTATION, KEY_ID_ANNOTATION,
    NONCE_LEN, SALT_LEN,
};

#[derive(Debug, thiserror::Error)]
pub enum CheckpointSealError {
    #[error("could not encrypt the checkpoint archive")]
    Encrypt,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckpointOpenError {
    #[error("checkpoint is not encrypted, and this worker requires encrypted checkpoints")]
    Plaintext,
    #[error("checkpoint uses unsupported encryption {0}")]
    Algorithm(String),
    #[error("encrypted checkpoint names no key id")]
    MissingKeyId,
    #[error("no configured checkpoint key has id {0}")]
    UnknownKey(String),
    #[error("encrypted checkpoint archive is truncated")]
    Truncated,
    #[error("checkpoint archive failed authentication: wrong key, or the archive or its annotations changed")]
    Authentication,
}

/// The keys a worker seals new checkpoints with and opens restored ones with.
#[derive(Default)]
pub struct CheckpointKeys {
    seal: Option<CheckpointKey>,
    open: Vec<CheckpointKey>,
    policy: CheckpointPolicy,
}

impl CheckpointKeys {
    /// `seal` encrypts new checkpoints and also opens them. `open_only` keys
    /// open checkpoints sealed before a rotation. Requiring encryption without
    /// a sealing key is refused: the worker would push checkpoints it could
    /// not restore.
    pub fn new(
        seal: Option<CheckpointKey>,
        open_only: Vec<CheckpointKey>,
        policy: CheckpointPolicy,
    ) -> Result<Self, CheckpointKeyError> {
        if policy == CheckpointPolicy::RequireEncrypted && seal.is_none() {
            return Err(CheckpointKeyError::RequiredWithoutKey);
        }
        Ok(Self {
            seal,
            open: open_only,
            policy,
        })
    }

    pub fn seals(&self) -> bool {
        self.seal.is_some()
    }

    /// Encrypts `data` when a sealing key is configured and records how in
    /// `annotations`, which must already carry the checkpoint name and format.
    pub fn seal(
        &self,
        mut data: Vec<u8>,
        annotations: &mut BTreeMap<String, String>,
    ) -> Result<Vec<u8>, CheckpointSealError> {
        let Some(key) = &self.seal else {
            return Ok(data);
        };
        annotations.insert(ENCRYPTION_ANNOTATION.into(), ENCRYPTION_ALGORITHM.into());
        annotations.insert(KEY_ID_ANNOTATION.into(), key.id().to_owned());
        let mut header = [0u8; SALT_LEN + NONCE_LEN];
        OsRng.fill_bytes(&mut header);
        let (salt, nonce) = header.split_at(SALT_LEN);
        // Each archive's key is derived from its own random salt and seals
        // only that archive, so its one nonce is never reused under it.
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| CheckpointSealError::Encrypt)?;
        // Room for the tag and the header up front, so neither grows the
        // archive by copying it.
        data.reserve_exact(MAX_TAG_LEN + header.len());
        key.cipher(salt)
            .seal_in_place_append_tag(nonce, Aad::from(associated_data(annotations)), &mut data)
            .map_err(|_| CheckpointSealError::Encrypt)?;
        data.splice(0..0, header);
        Ok(data)
    }

    /// Decrypts a sealed archive, or passes a plaintext one through unless
    /// encrypted checkpoints are required.
    pub fn open(
        &self,
        mut data: Vec<u8>,
        annotations: &BTreeMap<String, String>,
    ) -> Result<Vec<u8>, CheckpointOpenError> {
        let Some(algorithm) = annotations.get(ENCRYPTION_ANNOTATION) else {
            if self.policy == CheckpointPolicy::RequireEncrypted {
                return Err(CheckpointOpenError::Plaintext);
            }
            tracing::warn!("restoring an unencrypted checkpoint without authenticating it");
            return Ok(data);
        };
        if algorithm != ENCRYPTION_ALGORITHM {
            return Err(CheckpointOpenError::Algorithm(algorithm.clone()));
        }
        let id = annotations
            .get(KEY_ID_ANNOTATION)
            .ok_or(CheckpointOpenError::MissingKeyId)?;
        let key = self
            .seal
            .iter()
            .chain(&self.open)
            .find(|key| key.id() == id)
            .ok_or_else(|| CheckpointOpenError::UnknownKey(id.clone()))?;
        if data.len() < SALT_LEN + NONCE_LEN {
            return Err(CheckpointOpenError::Truncated);
        }
        let mut header = [0u8; SALT_LEN + NONCE_LEN];
        for (slot, byte) in header.iter_mut().zip(data.drain(..SALT_LEN + NONCE_LEN)) {
            *slot = byte;
        }
        let (salt, nonce) = header.split_at(SALT_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| CheckpointOpenError::Truncated)?;
        let plaintext = key
            .cipher(salt)
            .open_in_place(nonce, Aad::from(associated_data(annotations)), &mut data)
            .map_err(|_| CheckpointOpenError::Authentication)?
            .len();
        data.truncate(plaintext);
        Ok(data)
    }
}

/// Length-prefixed fields, so no two annotation sets encode alike.
fn associated_data(annotations: &BTreeMap<String, String>) -> Vec<u8> {
    let mut data = Vec::new();
    for key in [
        ENCRYPTION_ANNOTATION,
        KEY_ID_ANNOTATION,
        CHECKPOINT_NAME_ANNOTATION,
        FORMAT_ANNOTATION,
    ] {
        let value = annotations.get(key).map(String::as_bytes).unwrap_or_default();
        for field in [key.as_bytes(), value] {
            data.extend_from_slice(&(field.len() as u64).to_be_bytes());
            data.extend_from_slice(field);
        }
    }
    data
}
