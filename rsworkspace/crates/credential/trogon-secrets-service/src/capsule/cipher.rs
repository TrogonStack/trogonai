use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
use nkeys::XKey;
use trogon_std::SecretString;
use zeroize::Zeroizing;

use super::record::CapsuleRecord;

const STORAGE_KEY_SALT: &[u8] = b"trogon/secrets/capsule-storage/v1";
const STORAGE_KEY_INFO: &[u8] = b"xkey";
const KEY_LEN: usize = 32;

/// The custody encryption boundary for capsule storage.
///
/// A dedicated curve key is derived from the service xkey seed, so capsule
/// ciphertext is not sealed under the key that authenticates release replies.
/// The plaintext record exists only inside this type; JetStream KV receives
/// the sealed bytes and nothing else.
#[derive(Clone)]
pub struct CapsuleCipher {
    key: XKey,
    public: XKey,
}

impl CapsuleCipher {
    /// Derives the capsule storage key from the service xkey seed.
    pub fn from_service_seed(seed: &SecretString) -> Result<Self, CapsuleCipherError> {
        let prk = Salt::new(HKDF_SHA256, STORAGE_KEY_SALT).extract(seed.as_str().as_bytes());
        let mut raw = Zeroizing::new([0u8; KEY_LEN]);
        prk.expand(&[STORAGE_KEY_INFO], OutputLen)
            .and_then(|okm| okm.fill(raw.as_mut_slice()))
            .map_err(|_| CapsuleCipherError::KeyDerivation)?;
        Self::from_key(XKey::new_from_raw(*raw))
    }

    /// Uses an explicit key, for tests and for a custody key source that
    /// already holds one.
    pub fn from_key(key: XKey) -> Result<Self, CapsuleCipherError> {
        let public = XKey::from_public_key(&key.public_key()).map_err(|_| CapsuleCipherError::KeyDerivation)?;
        Ok(Self { key, public })
    }

    pub(crate) fn seal(&self, record: &CapsuleRecord) -> Result<Vec<u8>, CapsuleCipherError> {
        let plaintext = record.encode();
        self.key
            .seal(plaintext.as_slice(), &self.public)
            .map_err(|_| CapsuleCipherError::Seal)
    }

    pub(crate) fn open(&self, sealed: &[u8]) -> Result<CapsuleRecord, CapsuleCipherError> {
        let plaintext = Zeroizing::new(
            self.key
                .open(sealed, &self.public)
                .map_err(|_| CapsuleCipherError::Open)?,
        );
        CapsuleRecord::decode(plaintext.as_slice()).map_err(|_| CapsuleCipherError::Record)
    }
}

impl std::fmt::Debug for CapsuleCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CapsuleCipher").field(&self.public.public_key()).finish()
    }
}

struct OutputLen;

impl KeyType for OutputLen {
    fn len(&self) -> usize {
        KEY_LEN
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleCipherError {
    #[error("capsule storage key could not be derived")]
    KeyDerivation,
    #[error("capsule record could not be sealed")]
    Seal,
    #[error("capsule record could not be opened")]
    Open,
    #[error("capsule record is malformed")]
    Record,
}
