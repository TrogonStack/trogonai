use sha2::{Digest as _, Sha256};

/// A validated component exporting `wasi:http/handler@0.3.0`, ready to publish.
#[derive(Debug, Clone)]
pub struct ComposedComponent {
    pub(crate) bytes: Vec<u8>,
}

impl ComposedComponent {
    /// A component made of `bytes`, which the caller has already validated.
    pub fn from_validated(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// The component bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consumes the component, returning its bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The lowercase hex SHA-256 of the component bytes.
    pub fn sha256_hex(&self) -> String {
        hex::encode(Sha256::digest(&self.bytes))
    }
}
