use buffa::Message as _;
use trogonai_key_custody_proto::sealing::v1::{AadDescriptor, DataKeyRef, DataKeySeriesId, SealedContent};

use crate::value::{
    AadLayout, AadLayoutError, GcmNonce, GcmNonceError, Generation, GenerationError, SealedCiphertext,
    SealedCiphertextError, SealingAlgorithm, SealingAlgorithmError, SeriesId, SeriesIdError, ShareWraps,
    ShareWrapsError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedEnvelope {
    algorithm: SealingAlgorithm,
    series_id: SeriesId,
    generation: Generation,
    nonce: GcmNonce,
    ciphertext: SealedCiphertext,
    wraps: ShareWraps,
    layout: AadLayout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EnvelopeError {
    #[error("sealing algorithm is refused")]
    Algorithm(#[source] SealingAlgorithmError),
    #[error("envelope has no key_ref")]
    MissingKeyRef,
    #[error("key_ref has no series_id")]
    MissingSeriesId,
    #[error("key_ref series_id is invalid")]
    SeriesId(#[source] SeriesIdError),
    #[error("key_ref generation is invalid")]
    Generation(#[source] GenerationError),
    #[error("nonce is invalid")]
    Nonce(#[source] GcmNonceError),
    #[error("ciphertext is invalid")]
    Ciphertext(#[source] SealedCiphertextError),
    #[error("wrapped_deks are invalid")]
    Wraps(#[source] ShareWrapsError),
    #[error("envelope has no aad_descriptor")]
    MissingAadDescriptor,
    #[error("aad layout is refused")]
    Layout(#[source] AadLayoutError),
}

#[derive(Debug, thiserror::Error)]
pub enum EnvelopeDecodeError {
    #[error("sealed content is not valid protobuf")]
    Wire(#[source] buffa::DecodeError),
    #[error("sealed content violates the envelope rules")]
    Invalid(#[source] EnvelopeError),
}

impl SealedEnvelope {
    pub(crate) fn new(
        algorithm: SealingAlgorithm,
        series_id: SeriesId,
        generation: Generation,
        nonce: GcmNonce,
        ciphertext: SealedCiphertext,
        wraps: ShareWraps,
        layout: AadLayout,
    ) -> Self {
        Self {
            algorithm,
            series_id,
            generation,
            nonce,
            ciphertext,
            wraps,
            layout,
        }
    }

    pub fn algorithm(&self) -> SealingAlgorithm {
        self.algorithm
    }

    pub fn series_id(&self) -> &SeriesId {
        &self.series_id
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn nonce(&self) -> &GcmNonce {
        &self.nonce
    }

    pub fn ciphertext(&self) -> &SealedCiphertext {
        &self.ciphertext
    }

    pub fn wraps(&self) -> &ShareWraps {
        &self.wraps
    }

    pub fn layout(&self) -> AadLayout {
        self.layout
    }

    pub fn encode(&self) -> Vec<u8> {
        SealedContent::from(self).encode_to_vec()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, EnvelopeDecodeError> {
        let wire = SealedContent::decode_from_slice(bytes).map_err(EnvelopeDecodeError::Wire)?;
        Self::try_from(&wire).map_err(EnvelopeDecodeError::Invalid)
    }
}

impl TryFrom<&SealedContent> for SealedEnvelope {
    type Error = EnvelopeError;

    fn try_from(wire: &SealedContent) -> Result<Self, Self::Error> {
        let algorithm = SealingAlgorithm::try_from(wire.algorithm).map_err(EnvelopeError::Algorithm)?;
        let key_ref = wire.key_ref.as_option().ok_or(EnvelopeError::MissingKeyRef)?;
        let series_id = key_ref
            .series_id
            .as_option()
            .ok_or(EnvelopeError::MissingSeriesId)?
            .value
            .parse::<SeriesId>()
            .map_err(EnvelopeError::SeriesId)?;
        let generation = Generation::new(key_ref.generation).map_err(EnvelopeError::Generation)?;
        let nonce = GcmNonce::try_from(wire.nonce.as_slice()).map_err(EnvelopeError::Nonce)?;
        let ciphertext = SealedCiphertext::new(wire.ciphertext.clone()).map_err(EnvelopeError::Ciphertext)?;
        let wraps = ShareWraps::try_from(wire.wrapped_deks.as_slice()).map_err(EnvelopeError::Wraps)?;
        let descriptor = wire
            .aad_descriptor
            .as_option()
            .ok_or(EnvelopeError::MissingAadDescriptor)?;
        let layout = AadLayout::try_from(descriptor.layout).map_err(EnvelopeError::Layout)?;
        Ok(Self {
            algorithm,
            series_id,
            generation,
            nonce,
            ciphertext,
            wraps,
            layout,
        })
    }
}

impl From<&SealedEnvelope> for SealedContent {
    fn from(envelope: &SealedEnvelope) -> Self {
        Self {
            algorithm: envelope.algorithm.to_wire(),
            key_ref: DataKeyRef {
                series_id: DataKeySeriesId {
                    value: envelope.series_id.to_string(),
                }
                .into(),
                generation: envelope.generation.get(),
            }
            .into(),
            nonce: envelope.nonce.as_bytes().to_vec(),
            ciphertext: envelope.ciphertext.as_bytes().to_vec(),
            wrapped_deks: Vec::from(&envelope.wraps),
            aad_descriptor: AadDescriptor {
                layout: envelope.layout.to_wire(),
            }
            .into(),
        }
    }
}
