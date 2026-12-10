use std::time::SystemTime;

use crate::{JwsAlgorithm, KeyVersion};

/// The public half of one signing-key version, for publication to verifiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationKey {
    version: KeyVersion,
    algorithm: JwsAlgorithm,
    spki_der: Vec<u8>,
    created_at: SystemTime,
}

impl VerificationKey {
    /// `spki_der` is the DER-encoded X.509 SubjectPublicKeyInfo.
    pub fn new(version: KeyVersion, algorithm: JwsAlgorithm, spki_der: Vec<u8>, created_at: SystemTime) -> Self {
        Self {
            version,
            algorithm,
            spki_der,
            created_at,
        }
    }

    pub fn version(&self) -> KeyVersion {
        self.version
    }

    pub fn algorithm(&self) -> JwsAlgorithm {
        self.algorithm
    }

    pub fn spki_der(&self) -> &[u8] {
        &self.spki_der
    }

    /// When the provider created this version, which a publisher uses to
    /// keep a version out of signing until verifiers have had time to fetch it.
    pub fn created_at(&self) -> SystemTime {
        self.created_at
    }
}
