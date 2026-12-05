use std::fmt;
use std::future::Future;

use aws_lc_rs::hmac;
use buffa::Message as _;
use zeroize::Zeroizing;

use trogonai_proto::secrets::broker::material::v1alpha1::{
    ProvisionStaticConnectionIntent, ReplaceStaticCredentialIntent, StaticCandidateReservation,
};

use super::StaticMaterial;

const COMMITMENT_DOMAIN: &[u8] = b"trogonai/secrets/static-material-commitment/v1";

/// The complete typed action sealed to one request.
#[derive(Clone, Debug, PartialEq)]
pub enum StaticAction {
    Provision(ProvisionStaticConnectionIntent),
    Replace(ReplaceStaticCredentialIntent),
}

impl StaticAction {
    pub const fn tag(&self) -> u8 {
        match self {
            Self::Provision(_) => 1,
            Self::Replace(_) => 2,
        }
    }
}

/// One custody-owned key for the private material commitment.
#[derive(Clone)]
pub struct PrivateMaterialCommitmentKey {
    id: u32,
    bytes: Zeroizing<[u8; 32]>,
}

impl PrivateMaterialCommitmentKey {
    pub fn new(id: u32, bytes: [u8; 32]) -> Result<Self, MaterialCommitmentKeyError> {
        if id == 0 {
            return Err(MaterialCommitmentKeyError::InvalidId);
        }
        Ok(Self {
            id,
            bytes: Zeroizing::new(bytes),
        })
    }

    pub const fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn bytes_for_derivation(&self) -> &[u8; 32] {
        &self.bytes
    }

    fn sign(&self, data: &[u8]) -> [u8; 32] {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.bytes.as_ref());
        let signature = hmac::sign(&key, data);
        let mut out = [0u8; 32];
        out.copy_from_slice(signature.as_ref());
        out
    }

    fn verify(&self, data: &[u8], tag: &[u8; 32]) -> bool {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.bytes.as_ref());
        hmac::verify(&key, data, tag).is_ok()
    }
}

impl fmt::Debug for PrivateMaterialCommitmentKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrivateMaterialCommitmentKey")
            .field("id", &self.id)
            .field("bytes", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MaterialCommitmentKeyError {
    #[error("the material commitment key id is zero")]
    InvalidId,
    #[error("the material commitment key is unavailable")]
    Unavailable,
    #[error("the material commitment key was not found")]
    NotFound,
}

/// The custody-owned commitment keyring.
pub trait StaticCommitmentKeys: Send + Sync {
    fn current(&self) -> impl Future<Output = Result<PrivateMaterialCommitmentKey, MaterialCommitmentKeyError>> + Send;

    fn by_id(
        &self,
        id: u32,
    ) -> impl Future<Output = Result<PrivateMaterialCommitmentKey, MaterialCommitmentKeyError>> + Send;
}

/// A private, keyed comparison value for a fresh sealed submission.
///
/// The stored value never contains the material or a public hash of it. The
/// key id lets custody retain the key needed to validate a retry after key
/// rotation.
#[derive(Clone, Eq, PartialEq)]
pub struct PrivateMaterialCommitment {
    pub key_id: u32,
    pub mac: [u8; 32],
}

impl PrivateMaterialCommitment {
    pub fn new(key: &PrivateMaterialCommitmentKey, data: &CommitmentInput<'_>) -> Self {
        Self {
            key_id: key.id(),
            mac: key.sign(&data.encode()),
        }
    }

    pub fn verify(&self, key: &PrivateMaterialCommitmentKey, data: &CommitmentInput<'_>) -> bool {
        self.key_id == key.id() && key.verify(&data.encode(), &self.mac)
    }
}

impl fmt::Debug for PrivateMaterialCommitment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PrivateMaterialCommitment")
            .field("key_id", &self.key_id)
            .field("mac", &"[REDACTED]")
            .finish()
    }
}

/// Canonical, length-prefixed commitment input.
pub struct CommitmentInput<'a> {
    pub reservation: &'a StaticCandidateReservation,
    pub material: &'a StaticMaterial,
}

impl CommitmentInput<'_> {
    fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::new());
        put(&mut out, COMMITMENT_DOMAIN);
        let reservation = Zeroizing::new(self.reservation.encode_to_vec());
        put(&mut out, reservation.as_slice());
        match self.material {
            StaticMaterial::ApiKey(api_key) => {
                put(&mut out, b"api-key");
                put(&mut out, api_key.as_slice());
            }
            StaticMaterial::Basic { username, password } => {
                put(&mut out, b"basic");
                put(&mut out, username.as_slice());
                put(&mut out, password.as_slice());
            }
        }
        out
    }
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}
