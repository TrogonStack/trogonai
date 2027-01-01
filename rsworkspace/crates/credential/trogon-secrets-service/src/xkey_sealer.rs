use std::fmt;

use nkeys::XKey;
use trogon_credential_domain::CredentialVersion;
use trogon_std::SecretString;
use zeroize::Zeroizing;

use super::constants::STATIC_VERSION_TAG;
use super::{RequesterXkey, SealError, SealedValue, Sealer};

/// Seals with the service's own xkey as the authenticated sender, per ADR#0083
/// Decision 1, so the requester can tell a value the service sealed from one
/// anyone else sealed to the same key.
#[derive(Clone)]
pub struct XkeySealer {
    service: XKey,
}

impl XkeySealer {
    /// Builds the sealer from the service's curve seed.
    pub fn from_seed(seed: &SecretString) -> Result<Self, XkeySealerError> {
        let service = XKey::from_seed(seed.as_str()).map_err(|_| XkeySealerError::NotACurveSeed)?;
        Ok(Self { service })
    }

    /// The public half of the service xkey, which a requester opens with.
    pub fn public_key(&self) -> String {
        self.service.public_key()
    }

    fn seal_bytes(&self, bytes: &[u8], recipient: &RequesterXkey) -> Result<SealedValue, SealError> {
        Ok(SealedValue::new(self.service.seal(bytes, recipient.key())?)?)
    }
}

impl Sealer for XkeySealer {
    fn seal(&self, value: &SecretString, recipient: &RequesterXkey) -> Result<SealedValue, SealError> {
        self.seal_bytes(value.as_str().as_bytes(), recipient)
    }

    fn seal_static_version(
        &self,
        value: &SecretString,
        version: CredentialVersion,
        recipient: &RequesterXkey,
    ) -> Result<SealedValue, SealError> {
        let version = version.get().to_be_bytes();
        let value = value.as_str().as_bytes();
        let mut frame = Zeroizing::new(Vec::with_capacity(
            STATIC_VERSION_TAG.len() + version.len() + value.len(),
        ));
        frame.extend_from_slice(STATIC_VERSION_TAG);
        frame.extend_from_slice(&version);
        frame.extend_from_slice(value);
        self.seal_bytes(&frame, recipient)
    }
}

#[cfg(feature = "connector-authority")]
impl super::broker_material::ReplySealer for XkeySealer {
    fn seal_reply(
        &self,
        plaintext: &[u8],
        recipient: &RequesterXkey,
    ) -> Result<trogonai_credential_broker_proto::v1alpha1::SealedCredentialReply, SealError> {
        Ok(trogonai_credential_broker_proto::v1alpha1::SealedCredentialReply {
            xkey_sealed_reply: self.seal_bytes(plaintext, recipient)?.into_bytes(),
        })
    }
}

impl fmt::Debug for XkeySealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("XkeySealer").field(&self.service.public_key()).finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum XkeySealerError {
    #[error("service xkey seed is not a curve seed")]
    NotACurveSeed,
}

#[cfg(test)]
mod tests;
