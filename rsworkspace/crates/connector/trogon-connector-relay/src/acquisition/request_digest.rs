use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::Digest;

/// SHA-256 over the exact encoded broker request bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestDigest(Digest);

impl RequestDigest {
    pub fn of(payload: &[u8]) -> Self {
        Self(Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(payload).to_vec(),
        })
    }

    pub fn matches(&self, other: &Digest) -> bool {
        self.0 == *other
    }

    pub const fn as_digest(&self) -> &Digest {
        &self.0
    }
}
