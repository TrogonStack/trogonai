//! Seal checkpoint archives before they leave the host. A CRIU checkpoint holds
//! the sandbox's memory, so credentials and open documents would otherwise sit
//! in the registry in plain text.
//!
//! Each archive is sealed under its own AES-256-GCM key, derived with HKDF from
//! the configured key and a random salt, so no key ever encrypts two archives.
//! The checkpoint name, format, key id and algorithm are authenticated with the
//! ciphertext, so the archive cannot be moved to another artifact or relabeled.
//! Sealed layout: salt, nonce, then ciphertext with its tag.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::constants::{
    CHECKPOINT_NAME_ANNOTATION, ENCRYPTION_ALGORITHM, ENCRYPTION_ANNOTATION, FORMAT_ANNOTATION, KEY_DERIVATION_INFO,
    KEY_ID_ANNOTATION, KEY_ID_LEN, KEY_LEN, NONCE_LEN, SALT_LEN,
};

#[derive(Debug, thiserror::Error)]
pub enum CheckpointKeyError {
    #[error("could not read checkpoint key {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("checkpoint key {path} must hold {KEY_LEN} bytes as hex, for example from `openssl rand -hex 32`")]
    Format { path: PathBuf },
    #[error("requiring encrypted checkpoints needs a key to encrypt new ones; set --checkpoint-key-file")]
    RequiredWithoutKey,
}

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
        warn_if_shared(path);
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

    fn cipher(&self, salt: &[u8]) -> Aes256Gcm {
        let mut archive_key = Zeroizing::new([0u8; KEY_LEN]);
        Hkdf::<Sha256>::new(Some(salt), self.key.as_slice())
            .expand(KEY_DERIVATION_INFO, archive_key.as_mut_slice())
            .unwrap_or_else(|_| unreachable!("HKDF-SHA256 always yields {KEY_LEN} bytes"));
        Aes256Gcm::new(&(*archive_key).into())
    }
}

#[cfg(unix)]
fn warn_if_shared(path: &Path) {
    if let Ok(metadata) = std::fs::metadata(path)
        && std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o077 != 0
    {
        tracing::warn!(path = %path.display(), "checkpoint key is readable by other users; restrict it to mode 0600");
    }
}

#[cfg(not(unix))]
fn warn_if_shared(_path: &Path) {}

/// The keys a worker seals new checkpoints with and opens restored ones with.
#[derive(Default)]
pub struct CheckpointKeys {
    seal: Option<CheckpointKey>,
    open: Vec<CheckpointKey>,
    require_encrypted: bool,
}

impl CheckpointKeys {
    /// `seal` encrypts new checkpoints and also opens them. `open_only` keys
    /// open checkpoints sealed before a rotation. Requiring encryption without
    /// a sealing key is refused: the worker would push checkpoints it could
    /// not restore.
    pub fn new(
        seal: Option<CheckpointKey>,
        open_only: Vec<CheckpointKey>,
        require_encrypted: bool,
    ) -> Result<Self, CheckpointKeyError> {
        if require_encrypted && seal.is_none() {
            return Err(CheckpointKeyError::RequiredWithoutKey);
        }
        Ok(Self {
            seal,
            open: open_only,
            require_encrypted,
        })
    }

    pub fn seals(&self) -> bool {
        self.seal.is_some()
    }

    /// Encrypts `data` when a sealing key is configured and records how in
    /// `annotations`, which must already carry the checkpoint name and format.
    pub(crate) fn seal(
        &self,
        mut data: Vec<u8>,
        annotations: &mut BTreeMap<String, String>,
    ) -> Result<Vec<u8>, CheckpointSealError> {
        let Some(key) = &self.seal else {
            return Ok(data);
        };
        annotations.insert(ENCRYPTION_ANNOTATION.into(), ENCRYPTION_ALGORITHM.into());
        annotations.insert(KEY_ID_ANNOTATION.into(), key.id.clone());
        let mut header = [0u8; SALT_LEN + NONCE_LEN];
        OsRng.fill_bytes(&mut header);
        let (salt, nonce) = header.split_at(SALT_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| CheckpointSealError::Encrypt)?;
        key.cipher(salt)
            .encrypt_in_place(&nonce, &associated_data(annotations), &mut data)
            .map_err(|_| CheckpointSealError::Encrypt)?;
        data.splice(0..0, header);
        Ok(data)
    }

    /// Decrypts a sealed archive, or passes a plaintext one through unless
    /// encrypted checkpoints are required.
    pub(crate) fn open(
        &self,
        mut data: Vec<u8>,
        annotations: &BTreeMap<String, String>,
    ) -> Result<Vec<u8>, CheckpointOpenError> {
        let Some(algorithm) = annotations.get(ENCRYPTION_ANNOTATION) else {
            return if self.require_encrypted {
                Err(CheckpointOpenError::Plaintext)
            } else {
                Ok(data)
            };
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
            .find(|key| key.id == *id)
            .ok_or_else(|| CheckpointOpenError::UnknownKey(id.clone()))?;
        if data.len() < SALT_LEN + NONCE_LEN {
            return Err(CheckpointOpenError::Truncated);
        }
        let mut header = [0u8; SALT_LEN + NONCE_LEN];
        for (slot, byte) in header.iter_mut().zip(data.drain(..SALT_LEN + NONCE_LEN)) {
            *slot = byte;
        }
        let (salt, nonce) = header.split_at(SALT_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| CheckpointOpenError::Truncated)?;
        key.cipher(salt)
            .decrypt_in_place(&nonce, &associated_data(annotations), &mut data)
            .map_err(|_| CheckpointOpenError::Authentication)?;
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
