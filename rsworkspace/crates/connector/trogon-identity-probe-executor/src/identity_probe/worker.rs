use std::fmt;
use std::time::SystemTime;

use buffa::Message as _;
use nkeys::XKey;
use trogonai_proto::secrets::exchange::v1alpha1::{AccountIdentityProbe, SealedAccess};
use zeroize::Zeroizing;

use trogon_connector_control::authorization_attempts::IdentityError;

mod constants;

use constants::{MAX_BEARER_BYTES, MAX_SEALED_ACCESS_BYTES};

/// The registered probe worker's private curve key.
///
/// Custody admits this key as the probe sender and as the recipient of staged
/// access. It is never accepted from a request.
#[derive(Clone)]
pub struct IdentityProbeWorkerKey {
    key: XKey,
}

/// The registered worker identity and the two custody reply/seal keys.
#[derive(Clone)]
pub struct IdentityProbeWorker {
    pub worker_id: String,
    pub key: IdentityProbeWorkerKey,
    pub resolve_service_xkey: PinnedCustodyXkey,
    pub identity_custody_xkey: PinnedCustodyXkey,
}

impl IdentityProbeWorker {
    pub const fn new(
        worker_id: String,
        key: IdentityProbeWorkerKey,
        resolve_service_xkey: PinnedCustodyXkey,
        identity_custody_xkey: PinnedCustodyXkey,
    ) -> Self {
        Self {
            worker_id,
            key,
            resolve_service_xkey,
            identity_custody_xkey,
        }
    }
}

impl IdentityProbeWorkerKey {
    pub fn from_seed(seed: &str) -> Result<Self, WorkerKeyError> {
        XKey::from_seed(seed)
            .map(|key| Self { key })
            .map_err(|_| WorkerKeyError::Seed)
    }

    pub fn public_key(&self) -> String {
        self.key.public_key()
    }

    pub(super) fn open_access(
        &self,
        access: &SealedAccess,
        custody: &PinnedCustodyXkey,
        now: SystemTime,
    ) -> Result<OpenedStagedAccess, IdentityError> {
        if access.delivery_profile.is_some() {
            return Err(invalid("staged resolve returned an unsupported delivery profile"));
        }
        if access.xkey_sealed_value.is_empty() || access.xkey_sealed_value.len() > MAX_SEALED_ACCESS_BYTES {
            return Err(invalid("staged resolve returned an invalid sealed value"));
        }
        if access.bundle_generation == 0 {
            return Err(invalid("staged resolve returned no bundle generation"));
        }
        let valid_until = access
            .valid_until
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("staged resolve returned no validity bound"))?;
        let valid_until = SystemTime::try_from(valid_until)
            .map_err(|_| invalid("staged resolve returned an invalid validity bound"))?;
        if valid_until <= now {
            return Err(invalid("staged resolve returned expired access"));
        }
        let opened = self
            .key
            .open(&access.xkey_sealed_value, custody_key(custody))
            .map_err(|_| invalid("staged access was not sealed by the pinned custody key"))?;
        if opened.is_empty() || opened.len() > MAX_BEARER_BYTES {
            return Err(invalid("staged access has an invalid bearer length"));
        }
        if !opened.iter().all(u8::is_ascii_graphic) {
            return Err(invalid("staged access is not a bearer token"));
        }
        Ok(OpenedStagedAccess {
            bearer: Zeroizing::new(opened),
            valid_until,
            bundle_generation: access.bundle_generation,
        })
    }

    pub(super) fn seal_probe(
        &self,
        probe: &AccountIdentityProbe,
        custody: &PinnedCustodyXkey,
    ) -> Result<Vec<u8>, IdentityError> {
        let plaintext = Zeroizing::new(probe.encode_to_vec());
        if plaintext.is_empty() || plaintext.len() > 16 * 1024 {
            return Err(invalid("sealed identity probe exceeds its wire bound"));
        }
        self.key
            .seal(&plaintext, custody_key(custody))
            .map_err(|_| invalid("identity probe could not be sealed to custody"))
    }
}

impl fmt::Debug for IdentityProbeWorkerKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IdentityProbeWorkerKey")
            .field("public_key", &self.key.public_key())
            .finish()
    }
}

#[derive(Clone)]
pub struct OpenedStagedAccess {
    bearer: Zeroizing<Vec<u8>>,
    valid_until: SystemTime,
    bundle_generation: u64,
}

/// Custody public xkey pinned from authoritative boot/registration material.
/// It is never supplied by the probe request.
#[derive(Clone)]
pub struct PinnedCustodyXkey {
    key: XKey,
    encoded: String,
}

impl PinnedCustodyXkey {
    pub fn from_public_key(raw: &str) -> Result<Self, WorkerKeyError> {
        let key = XKey::from_public_key(raw).map_err(|_| WorkerKeyError::CustodyPublicKey)?;
        Ok(Self {
            key,
            encoded: raw.to_owned(),
        })
    }

    pub fn public_key(&self) -> &str {
        &self.encoded
    }

    fn key(&self) -> &XKey {
        &self.key
    }
}

impl fmt::Debug for PinnedCustodyXkey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("PinnedCustodyXkey").field(&self.encoded).finish()
    }
}

impl OpenedStagedAccess {
    pub(super) fn bearer(&self) -> &[u8] {
        &self.bearer
    }

    pub const fn valid_until(&self) -> SystemTime {
        self.valid_until
    }

    pub const fn bundle_generation(&self) -> u64 {
        self.bundle_generation
    }
}

impl fmt::Debug for OpenedStagedAccess {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenedStagedAccess")
            .field("valid_until", &self.valid_until)
            .field("bundle_generation", &self.bundle_generation)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum WorkerKeyError {
    #[error("identity-probe worker xkey seed is not a curve seed")]
    Seed,
    #[error("custody xkey pin is not a curve public key")]
    CustodyPublicKey,
}

fn custody_key(custody: &PinnedCustodyXkey) -> &XKey {
    custody.key()
}

fn invalid(message: &'static str) -> IdentityError {
    IdentityError::Invalid(message.to_owned())
}
