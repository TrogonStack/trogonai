use async_trait::async_trait;

use crate::constants::NONCE_LEN;
use crate::{KeyBinding, KmsError};

/// Root-key operations.
///
/// Each operation is bound to a [`KeyBinding`], whose [`KeyBinding::aad`] is authenticated but not stored:
/// decryption fails unless the caller presents the same binding.
///
/// Raw bytes are not a binding, so an operation that names no tenant does not compile:
///
/// ```compile_fail
/// # async fn unbound(kms: &dyn trogon_sandbox_credential_broker::KmsProvider) {
/// let _ = kms.encrypt(b"", b"secret").await;
/// # }
/// ```
#[async_trait]
pub trait KmsProvider: Send + Sync {
    async fn encrypt(&self, binding: KeyBinding<'_>, plaintext: &[u8]) -> Result<(Vec<u8>, [u8; NONCE_LEN]), KmsError>;

    async fn decrypt(
        &self,
        binding: KeyBinding<'_>,
        ciphertext: &[u8],
        nonce: &[u8; NONCE_LEN],
    ) -> Result<Vec<u8>, KmsError>;
}
