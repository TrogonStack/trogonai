use std::time::SystemTime;

use buffa::Message as _;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionRef, CredentialReply, SealedCredentialReply, credential_reply,
};
use zeroize::Zeroizing;

use super::{
    BrokerServiceXkey, ExecutorXkey, RequestDigest, SealedCredentialError,
    error::{require_acquisition, require_digest},
};

/// Usable provider material released for one admitted invocation.
///
/// The bytes are zeroized on drop. They are never exposed through `Debug`.
pub enum CredentialMaterial {
    AccessCredential(Zeroizing<Vec<u8>>),
    ApiKey(Zeroizing<Vec<u8>>),
    Basic {
        username: Zeroizing<Vec<u8>>,
        password: Zeroizing<Vec<u8>>,
    },
}

impl CredentialMaterial {
    pub fn as_bearer(&self) -> Option<&[u8]> {
        match self {
            Self::AccessCredential(value) | Self::ApiKey(value) => Some(value.as_slice()),
            Self::Basic { .. } => None,
        }
    }

    pub fn basic_parts(&self) -> Option<(&[u8], &[u8])> {
        match self {
            Self::Basic { username, password } => Some((username.as_slice(), password.as_slice())),
            _ => None,
        }
    }
}

impl std::fmt::Debug for CredentialMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccessCredential(_) => f.write_str("AccessCredential(***)"),
            Self::ApiKey(_) => f.write_str("ApiKey(***)"),
            Self::Basic { .. } => f.write_str("Basic(***)"),
        }
    }
}

/// A sealed broker reply that has been opened and checked against the exact
/// request, acquisition, recipient, sender, and local validity.
#[derive(Debug)]
pub struct VerifiedCredential {
    acquisition_ref: AcquisitionRef,
    credential_generation: u64,
    valid_until: SystemTime,
    material: CredentialMaterial,
}

impl VerifiedCredential {
    pub(crate) fn open(
        sealed: &SealedCredentialReply,
        request_digest: &RequestDigest,
        expected_acquisition: &AcquisitionRef,
        executor: &ExecutorXkey,
        broker: &BrokerServiceXkey,
        now: SystemTime,
    ) -> Result<Self, SealedCredentialError> {
        if sealed.xkey_sealed_reply.is_empty() || sealed.xkey_sealed_reply.len() > 131_072 {
            return Err(SealedCredentialError::InvalidSealedLength);
        }
        let opened = executor
            .key()
            .open(&sealed.xkey_sealed_reply, broker.key())
            .map_err(|_| SealedCredentialError::NotOpened)?;
        let reply = CredentialReply::decode_from_slice(&opened).map_err(|_| SealedCredentialError::MalformedReply)?;
        let acquisition_ref = reply
            .acquisition_ref
            .into_option()
            .ok_or(SealedCredentialError::AcquisitionMismatch)?;
        require_acquisition(&acquisition_ref, expected_acquisition)?;
        let reply_digest = reply
            .request_digest
            .into_option()
            .ok_or(SealedCredentialError::RequestDigestMismatch)?;
        require_digest(&reply_digest, request_digest.as_digest())?;
        let metadata = reply
            .access_metadata
            .into_option()
            .ok_or(SealedCredentialError::MissingAccessMetadata)?;
        if metadata.credential_generation == 0 {
            return Err(SealedCredentialError::InvalidGeneration);
        }
        let provider_expiry = metadata
            .provider_expiry
            .as_option()
            .and_then(|expiry| expiry.evidence.as_ref())
            .ok_or(SealedCredentialError::MissingAccessMetadata)?;
        let valid_until = metadata
            .valid_until
            .into_option()
            .ok_or(SealedCredentialError::MissingAccessMetadata)?;
        let valid_until = SystemTime::try_from(valid_until).map_err(|_| SealedCredentialError::NotValid)?;
        if valid_until <= now {
            return Err(SealedCredentialError::NotValid);
        }
        let provider_expiry = match provider_expiry {
            Evidence::ReportedExpiresAt(expiry) | Evidence::DocumentedExpiresAt(expiry) => {
                Some(SystemTime::try_from(expiry.as_ref().clone()).map_err(|_| SealedCredentialError::NotValid)?)
            }
            Evidence::Unknown(_) | Evidence::NonExpiring(_) => None,
        };
        if provider_expiry.is_some_and(|expiry| valid_until > expiry) {
            return Err(SealedCredentialError::NotValid);
        }
        let material = match reply.credential {
            Some(credential_reply::Credential::AccessCredential(value)) if !value.is_empty() => {
                CredentialMaterial::AccessCredential(Zeroizing::new(value))
            }
            Some(credential_reply::Credential::ApiKey(value)) if !value.is_empty() => {
                CredentialMaterial::ApiKey(Zeroizing::new(value))
            }
            Some(credential_reply::Credential::Basic(basic)) if !basic.username.is_empty() => {
                CredentialMaterial::Basic {
                    username: Zeroizing::new(basic.username),
                    password: Zeroizing::new(basic.password),
                }
            }
            Some(_) => return Err(SealedCredentialError::UnsupportedCredential),
            None => return Err(SealedCredentialError::MissingCredential),
        };
        Ok(Self {
            acquisition_ref,
            credential_generation: metadata.credential_generation,
            valid_until,
            material,
        })
    }

    pub const fn acquisition_ref(&self) -> &AcquisitionRef {
        &self.acquisition_ref
    }

    pub const fn credential_generation(&self) -> u64 {
        self.credential_generation
    }

    pub const fn valid_until(&self) -> SystemTime {
        self.valid_until
    }

    pub const fn material(&self) -> &CredentialMaterial {
        &self.material
    }
}
