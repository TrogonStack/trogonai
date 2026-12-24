use async_trait::async_trait;

use crate::constants::NONCE_LEN;
use crate::{InProcessKey, KeyBinding, KmsError, KmsProvider};

/// A root-key provider that delegates to an [`InProcessKey`].
///
/// It marks the seam where a managed key service plugs in: callers hold a [`KmsProvider`], so swapping the
/// backing key service changes no call site.
pub struct EnvelopeKms {
    inner: InProcessKey,
}

impl EnvelopeKms {
    pub fn new(inner: InProcessKey) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl KmsProvider for EnvelopeKms {
    async fn encrypt(&self, binding: KeyBinding<'_>, plaintext: &[u8]) -> Result<(Vec<u8>, [u8; NONCE_LEN]), KmsError> {
        self.inner.encrypt(binding, plaintext).await
    }

    async fn decrypt(
        &self,
        binding: KeyBinding<'_>,
        ciphertext: &[u8],
        nonce: &[u8; NONCE_LEN],
    ) -> Result<Vec<u8>, KmsError> {
        self.inner.decrypt(binding, ciphertext, nonce).await
    }
}
