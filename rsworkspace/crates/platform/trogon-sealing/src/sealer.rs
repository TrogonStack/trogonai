use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
use trogonai_proto::sealing::v1::SealedContent;
use zeroize::Zeroizing;

use crate::context::SealingContext;
use crate::envelope::{EnvelopeError, SealedEnvelope};
use crate::value::{
    AadLayout, DataKey, GcmNonce, Generation, LengthPrefixError, SealTooLargeError, SealedCiphertext,
    SealedCiphertextError, SealingAlgorithm, SealingUnits, SeriesId, ShareWraps,
};

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("plaintext is too large for one seal")]
    TooLarge(#[from] SealTooLargeError),
    #[error("associated data is too long")]
    Aad(#[from] LengthPrefixError),
    #[error("data key was rejected by the AEAD")]
    KeyRejected(#[source] aws_lc_rs::error::Unspecified),
    #[error("AEAD seal failed")]
    SealFailed(#[source] aws_lc_rs::error::Unspecified),
    #[error("AEAD produced an invalid ciphertext")]
    Ciphertext(#[from] SealedCiphertextError),
}

#[derive(Clone)]
pub struct Sealer {
    generation: Generation,
    data_key: DataKey,
    wraps: ShareWraps,
}

impl Sealer {
    pub fn new(generation: Generation, data_key: DataKey, wraps: ShareWraps) -> Self {
        Self {
            generation,
            data_key,
            wraps,
        }
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn seal(&self, context: &SealingContext, plaintext: &[u8]) -> Result<SealedContent, SealError> {
        self.seal_envelope(context, plaintext)
            .map(|envelope| SealedContent::from(&envelope))
    }

    pub fn seal_envelope(&self, context: &SealingContext, plaintext: &[u8]) -> Result<SealedEnvelope, SealError> {
        SealingUnits::for_seal(plaintext.len())?;
        let aad = context.aad()?;
        let key =
            RandomizedNonceKey::new(&AES_256_GCM, self.data_key.expose_secret()).map_err(SealError::KeyRejected)?;
        let mut in_out = plaintext.to_vec();
        let nonce = key
            .seal_in_place_append_tag(Aad::from(aad.as_slice()), &mut in_out)
            .map_err(SealError::SealFailed)?;
        Ok(SealedEnvelope::new(
            SealingAlgorithm::Aes256GcmHkdfSha256,
            context.series_id(),
            self.generation,
            GcmNonce::new(*nonce.as_ref()),
            SealedCiphertext::new(in_out)?,
            self.wraps.clone(),
            context.layout(),
        ))
    }
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealer")
            .field("generation", &self.generation)
            .field("data_key", &self.data_key)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("envelope is invalid")]
    Envelope(#[from] EnvelopeError),
    #[error("envelope layout {found} is not the store's layout {expected}")]
    LayoutMismatch { expected: AadLayout, found: AadLayout },
    #[error("envelope series {found} is not the expected series {expected}")]
    SeriesMismatch { expected: SeriesId, found: SeriesId },
    #[error("envelope generation {found} is not the opener's generation {expected}")]
    GenerationMismatch { expected: Generation, found: Generation },
    #[error("associated data is too long")]
    Aad(#[from] LengthPrefixError),
    #[error("data key was rejected by the AEAD")]
    KeyRejected(#[source] aws_lc_rs::error::Unspecified),
    #[error("sealed content failed authentication")]
    IntegrityFailure,
}

#[derive(Clone)]
pub struct Opener {
    generation: Generation,
    data_key: DataKey,
}

impl Opener {
    pub fn new(generation: Generation, data_key: DataKey) -> Self {
        Self { generation, data_key }
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn open(&self, content: &SealedContent, context: &SealingContext) -> Result<Zeroizing<Vec<u8>>, OpenError> {
        self.open_envelope(&SealedEnvelope::try_from(content)?, context)
    }

    pub fn open_envelope(
        &self,
        envelope: &SealedEnvelope,
        context: &SealingContext,
    ) -> Result<Zeroizing<Vec<u8>>, OpenError> {
        if envelope.layout() != context.layout() {
            return Err(OpenError::LayoutMismatch {
                expected: context.layout(),
                found: envelope.layout(),
            });
        }
        let expected = context.series_id();
        if envelope.series_id() != &expected {
            return Err(OpenError::SeriesMismatch {
                expected,
                found: envelope.series_id().clone(),
            });
        }
        if envelope.generation() != self.generation {
            return Err(OpenError::GenerationMismatch {
                expected: self.generation,
                found: envelope.generation(),
            });
        }

        let aad = context.aad()?;
        let key =
            RandomizedNonceKey::new(&AES_256_GCM, self.data_key.expose_secret()).map_err(OpenError::KeyRejected)?;
        let mut in_out = Zeroizing::new(envelope.ciphertext().as_bytes().to_vec());
        let plaintext_len = key
            .open_in_place(
                Nonce::from(envelope.nonce().as_bytes()),
                Aad::from(aad.as_slice()),
                in_out.as_mut_slice(),
            )
            .map_err(|_| OpenError::IntegrityFailure)?
            .len();
        in_out.truncate(plaintext_len);
        Ok(in_out)
    }
}

impl std::fmt::Debug for Opener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opener")
            .field("generation", &self.generation)
            .field("data_key", &self.data_key)
            .finish()
    }
}
