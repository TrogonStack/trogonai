use std::error::Error;

use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
use prost::Message as _;
use zeroize::Zeroizing;

use super::{
    MAX_SESSION_FACT_PLAINTEXT_BYTES, SealedSessionFactCodecError, SessionDataKeyRef, SessionFactContext,
    SessionKeyWrap, SessionSealingLease,
};

const STREAM_EVENT_LABEL: &str = "trogon/sealing/stream-event/v1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(super) enum SealingAlgorithm {
    Unspecified = 0,
    Aes256GcmHkdfSha256 = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(super) enum AadLayout {
    Unspecified = 0,
    StreamEvent = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(super) enum WrappingAlgorithm {
    Unspecified = 0,
    EnvelopeWrappingV1 = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct SealedContent {
    #[prost(enumeration = "SealingAlgorithm", tag = "1")]
    pub(super) algorithm: i32,
    #[prost(message, optional, tag = "2")]
    pub(super) key_ref: Option<DataKeyRef>,
    #[prost(bytes = "vec", tag = "3")]
    pub(super) nonce: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    pub(super) ciphertext: Vec<u8>,
    #[prost(message, repeated, tag = "5")]
    pub(super) wrapped_deks: Vec<DekWrap>,
    #[prost(message, optional, tag = "6")]
    pub(super) aad_descriptor: Option<AadDescriptor>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct DataKeyRef {
    #[prost(message, optional, tag = "1")]
    pub(super) series_id: Option<DataKeySeriesId>,
    #[prost(uint32, tag = "2")]
    pub(super) generation: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct DataKeySeriesId {
    #[prost(string, tag = "1")]
    pub(super) value: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct DekWrap {
    #[prost(message, optional, tag = "1")]
    pub(super) kek_ref: Option<KeyRef>,
    #[prost(enumeration = "WrappingAlgorithm", tag = "2")]
    pub(super) wrapping_algorithm: i32,
    #[prost(bytes = "vec", tag = "3")]
    pub(super) wrapped_dek: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct KeyRef {
    #[prost(string, tag = "1")]
    pub(super) value: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct AadDescriptor {
    #[prost(enumeration = "AadLayout", tag = "1")]
    pub(super) layout: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnvelopeError {
    Malformed,
    UnsupportedFormat,
    ContextMismatch,
    TooLarge,
    Authentication,
}

impl<E> From<EnvelopeError> for SealedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    fn from(error: EnvelopeError) -> Self {
        match error {
            EnvelopeError::Malformed => Self::MalformedEnvelope,
            EnvelopeError::UnsupportedFormat => Self::UnsupportedFormat,
            EnvelopeError::ContextMismatch => Self::ContextMismatch,
            EnvelopeError::TooLarge => Self::TooLarge,
            EnvelopeError::Authentication => Self::Authentication,
        }
    }
}

pub(super) struct OpenedEnvelope {
    key_ref: SessionDataKeyRef,
    nonce: [u8; NONCE_LEN],
    ciphertext: Vec<u8>,
    wraps: Vec<SessionKeyWrap>,
}

impl OpenedEnvelope {
    pub(super) fn key_ref(&self) -> &SessionDataKeyRef {
        &self.key_ref
    }

    pub(super) fn wraps(&self) -> &[SessionKeyWrap] {
        &self.wraps
    }
}

pub(super) fn seal<E>(
    lease: &SessionSealingLease,
    context: &SessionFactContext,
    plaintext: &[u8],
) -> Result<Vec<u8>, SealedSessionFactCodecError<E>>
where
    E: Error + Send + Sync + 'static,
{
    seal_inner(lease, context, plaintext).map_err(Into::into)
}

fn seal_inner(
    lease: &SessionSealingLease,
    context: &SessionFactContext,
    plaintext: &[u8],
) -> Result<Vec<u8>, EnvelopeError> {
    let aad = associated_data(context)?;
    let key = RandomizedNonceKey::new(&AES_256_GCM, lease.data_key()).map_err(|_| EnvelopeError::Authentication)?;
    let mut in_out = plaintext.to_vec();
    let nonce = key
        .seal_in_place_append_tag(Aad::from(aad.as_slice()), &mut in_out)
        .map_err(|_| EnvelopeError::Authentication)?;
    let nonce: [u8; NONCE_LEN] = *nonce.as_ref();
    let wire = SealedContent {
        algorithm: SealingAlgorithm::Aes256GcmHkdfSha256 as i32,
        key_ref: Some(DataKeyRef {
            series_id: Some(DataKeySeriesId {
                value: lease.key_ref().series().to_owned(),
            }),
            generation: lease.key_ref().generation().get(),
        }),
        nonce: nonce.to_vec(),
        ciphertext: in_out,
        wrapped_deks: lease
            .wraps()
            .iter()
            .map(|wrap| DekWrap {
                kek_ref: Some(KeyRef {
                    value: wrap.kek_ref().to_owned(),
                }),
                wrapping_algorithm: WrappingAlgorithm::EnvelopeWrappingV1 as i32,
                wrapped_dek: wrap.wrapped_dek().to_vec(),
            })
            .collect(),
        aad_descriptor: Some(AadDescriptor {
            layout: AadLayout::StreamEvent as i32,
        }),
    };
    Ok(wire.encode_to_vec())
}

pub(super) fn open_envelope(bytes: &[u8]) -> Result<OpenedEnvelope, EnvelopeError> {
    if bytes.is_empty() {
        return Err(EnvelopeError::Malformed);
    }
    let wire = SealedContent::decode(bytes).map_err(|_| EnvelopeError::Malformed)?;
    if wire.algorithm != SealingAlgorithm::Aes256GcmHkdfSha256 as i32 {
        return Err(EnvelopeError::UnsupportedFormat);
    }
    let key_ref = wire.key_ref.ok_or(EnvelopeError::Malformed)?;
    let series = key_ref.series_id.ok_or(EnvelopeError::Malformed)?.value;
    let generation = std::num::NonZeroU32::new(key_ref.generation).ok_or(EnvelopeError::Malformed)?;
    let key_ref = SessionDataKeyRef::new(series, generation).map_err(|_| EnvelopeError::Malformed)?;
    let nonce: [u8; NONCE_LEN] = wire.nonce.as_slice().try_into().map_err(|_| EnvelopeError::Malformed)?;
    if wire.ciphertext.len() < TAG_LEN {
        return Err(EnvelopeError::Malformed);
    }
    let descriptor = wire.aad_descriptor.ok_or(EnvelopeError::Malformed)?;
    if descriptor.layout != AadLayout::StreamEvent as i32 {
        return Err(EnvelopeError::UnsupportedFormat);
    }
    if wire.wrapped_deks.is_empty() || wire.wrapped_deks.len() > 2 {
        return Err(EnvelopeError::Malformed);
    }
    let wraps = wire
        .wrapped_deks
        .into_iter()
        .map(|wrap| {
            if wrap.wrapping_algorithm != WrappingAlgorithm::EnvelopeWrappingV1 as i32 {
                return Err(EnvelopeError::UnsupportedFormat);
            }
            let kek_ref = wrap.kek_ref.ok_or(EnvelopeError::Malformed)?.value;
            SessionKeyWrap::new(kek_ref, wrap.wrapped_dek).map_err(|_| EnvelopeError::Malformed)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if wraps
        .iter()
        .enumerate()
        .any(|(index, wrap)| wraps[..index].iter().any(|prior| prior.kek_ref() == wrap.kek_ref()))
    {
        return Err(EnvelopeError::Malformed);
    }
    Ok(OpenedEnvelope {
        key_ref,
        nonce,
        ciphertext: wire.ciphertext,
        wraps,
    })
}

pub(super) fn open<E>(
    lease: &SessionSealingLease,
    context: &SessionFactContext,
    envelope: OpenedEnvelope,
) -> Result<Vec<u8>, SealedSessionFactCodecError<E>>
where
    E: Error + Send + Sync + 'static,
{
    open_inner(lease, context, envelope).map_err(Into::into)
}

fn open_inner(
    lease: &SessionSealingLease,
    context: &SessionFactContext,
    envelope: OpenedEnvelope,
) -> Result<Vec<u8>, EnvelopeError> {
    let aad = associated_data(context)?;
    let key = RandomizedNonceKey::new(&AES_256_GCM, lease.data_key()).map_err(|_| EnvelopeError::Authentication)?;
    let mut in_out = Zeroizing::new(envelope.ciphertext);
    let plaintext_len = key
        .open_in_place(
            Nonce::from(&envelope.nonce),
            Aad::from(aad.as_slice()),
            in_out.as_mut_slice(),
        )
        .map_err(|_| EnvelopeError::Authentication)?
        .len();
    in_out.truncate(plaintext_len);
    if in_out.len() > MAX_SESSION_FACT_PLAINTEXT_BYTES {
        return Err(EnvelopeError::TooLarge);
    }
    Ok(in_out.to_vec())
}

fn associated_data(context: &SessionFactContext) -> Result<Vec<u8>, EnvelopeError> {
    let mut aad = Vec::new();
    push_lp(&mut aad, STREAM_EVENT_LABEL.as_bytes())?;
    push_lp(&mut aad, context.tenant().as_bytes())?;
    push_lp(&mut aad, context.stream_name().as_bytes())?;
    push_lp(&mut aad, context.stored_subject().as_bytes())?;
    push_lp(&mut aad, context.event_id().to_string().as_bytes())?;
    push_lp(&mut aad, context.event_type().as_bytes())?;
    Ok(aad)
}

fn push_lp(output: &mut Vec<u8>, value: &[u8]) -> Result<(), EnvelopeError> {
    let len = u32::try_from(value.len()).map_err(|_| EnvelopeError::ContextMismatch)?;
    output.extend_from_slice(&len.to_be_bytes());
    output.extend_from_slice(value);
    Ok(())
}
