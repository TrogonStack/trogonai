/// A key could not be parsed, or the cipher refused to encrypt or decrypt.
#[derive(Debug, thiserror::Error)]
pub enum KmsError {
    /// Carries no detail: the decoder's error names the offending byte and its offset in the key.
    #[error("the key is not valid base64")]
    InvalidEncoding,
    #[error("the key must decode to {expected} bytes, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },
    #[error("encryption failed")]
    Encrypt,
    #[error("decryption failed")]
    Decrypt,
}
