use nkeys::XKey;
use sha2::{Digest, Sha256};
use trogon_std::SecretString;
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionRecipient, SealedCredentialReply};

use super::{BrokerMaterialError, RecipientError, RegisteredRecipient, ReplySealer};
use crate::{RequesterXkey, SealError, XkeySealerError};

/// Verifies the authoritative registration and returns its reply key.
///
/// The acceptance carries only a fingerprint. The key itself must come from
/// the service registration, and the fingerprint is recomputed here so a
/// different registered key cannot be substituted.
pub fn verify_recipient(
    recipient: &AcquisitionRecipient,
    registered: RegisteredRecipient,
) -> Result<RequesterXkey, BrokerMaterialError> {
    let principal = recipient
        .principal_id
        .as_option()
        .ok_or(BrokerMaterialError::RecipientMismatch)?;
    if principal != &registered.principal_id
        || recipient.registration_revision == 0
        || recipient.recovery_fence == 0
        || recipient.registration_revision != registered.registration_revision
        || recipient.recovery_fence != registered.recovery_fence
        || recipient.reply_key_sha256.len() != 32
    {
        return Err(BrokerMaterialError::RecipientMismatch);
    }
    let digest = Sha256::digest(registered.xkey.as_str().as_bytes());
    if digest.as_slice() != recipient.reply_key_sha256.as_slice() {
        return Err(BrokerMaterialError::RecipientMismatch);
    }
    Ok(registered.xkey)
}

/// A byte-oriented reply sealer for the protobuf `CredentialReply`.
///
/// The existing `Sealer` port accepts a UTF-8 `SecretString`, which cannot
/// carry an encoded protobuf. This adapter uses the same authenticated xkey
/// box as `XkeySealer` and is wired to the same service seed.
#[derive(Clone)]
pub struct NkeysReplySealer {
    service: XKey,
}

impl NkeysReplySealer {
    pub fn from_seed(seed: &SecretString) -> Result<Self, XkeySealerError> {
        let service = XKey::from_seed(seed.as_str()).map_err(|_| XkeySealerError::NotACurveSeed)?;
        Ok(Self { service })
    }

    pub fn public_key(&self) -> String {
        self.service.public_key()
    }
}

impl std::fmt::Debug for NkeysReplySealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("NkeysReplySealer")
            .field(&self.service.public_key())
            .finish()
    }
}

impl ReplySealer for NkeysReplySealer {
    fn seal_reply(&self, plaintext: &[u8], recipient: &RequesterXkey) -> Result<SealedCredentialReply, SealError> {
        let sealed = self.service.seal(plaintext, recipient.key())?;
        if sealed.is_empty() {
            return Err(SealError::new("empty sealed reply"));
        }
        Ok(SealedCredentialReply {
            xkey_sealed_reply: sealed,
        })
    }
}

impl From<RecipientError> for BrokerMaterialError {
    fn from(error: RecipientError) -> Self {
        match error {
            RecipientError::NotFound => Self::RecipientMismatch,
            RecipientError::Unavailable => Self::Unavailable,
        }
    }
}
