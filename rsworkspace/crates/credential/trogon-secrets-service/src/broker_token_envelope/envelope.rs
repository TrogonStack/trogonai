//! Wire-compatible ADR 0083 `SealedContent` codec for the token-set layout.
//!
//! The message shape and field numbers mirror
//! `proto/trogonai/platform/sealing/v1/sealed_content.proto` from the sealing
//! work. `trogon-sealing` is not in this checkout, so the small subset the
//! token-set envelope needs is declared here with `prost`. A later
//! integration can swap these types for the generated ones without changing
//! the stored bytes.

use prost::Message as _;

pub(crate) const TOKEN_SET_ENVELOPE_VERSION: u8 = 1;
const MIN_CIPHERTEXT_LEN: usize = 16;
const MAX_WRAPPED_DEK_LEN: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum SealingAlgorithm {
    Unspecified = 0,
    Aes256GcmHkdfSha256 = 1,
}

impl SealingAlgorithm {
    pub(crate) fn number(self) -> u32 {
        self as u32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum WrappingAlgorithm {
    Unspecified = 0,
    EnvelopeWrappingV1 = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum AadLayout {
    Unspecified = 0,
    StreamEvent = 1,
    KvRecord = 2,
    ClaimBlob = 3,
    Object = 4,
    TokenSet = 5,
}

#[derive(Clone, PartialEq, prost::Message)]
struct SealedContent {
    #[prost(enumeration = "SealingAlgorithm", tag = "1")]
    algorithm: i32,
    #[prost(message, optional, tag = "2")]
    key_ref: Option<DataKeyRef>,
    #[prost(bytes = "vec", tag = "3")]
    nonce: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    ciphertext: Vec<u8>,
    #[prost(message, repeated, tag = "5")]
    wrapped_deks: Vec<DekWrap>,
    #[prost(message, optional, tag = "6")]
    aad_descriptor: Option<AadDescriptor>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct DataKeyRef {
    #[prost(message, optional, tag = "1")]
    series_id: Option<DataKeySeriesId>,
    #[prost(uint32, tag = "2")]
    generation: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
struct DataKeySeriesId {
    #[prost(string, tag = "1")]
    value: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct DekWrap {
    #[prost(message, optional, tag = "1")]
    kek_ref: Option<KeyRef>,
    #[prost(enumeration = "WrappingAlgorithm", tag = "2")]
    wrapping_algorithm: i32,
    #[prost(bytes = "vec", tag = "3")]
    wrapped_dek: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct KeyRef {
    #[prost(string, tag = "1")]
    value: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct AadDescriptor {
    #[prost(enumeration = "AadLayout", tag = "1")]
    layout: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TokenSetEnvelope {
    pub(crate) series_id: String,
    pub(crate) generation: u32,
    pub(crate) wraps: Vec<TokenSetWrap>,
    pub(crate) nonce: [u8; 12],
    pub(crate) ciphertext: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TokenSetWrap {
    pub(crate) kek_ref: String,
    pub(crate) wrapped_dek: Vec<u8>,
}

// `DekWrap.wrapped_dek` carries the key-management adapter payload. The
// material suite and format version are the ADR 0083 defaults
// (`Dek32V1`/1), matching `trogon-sealing`'s `ShareWrap`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvelopeError {
    Empty,
    Version,
    Wire,
    Invalid,
}

impl TokenSetEnvelope {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let wire = SealedContent {
            algorithm: SealingAlgorithm::Aes256GcmHkdfSha256 as i32,
            key_ref: Some(DataKeyRef {
                series_id: Some(DataKeySeriesId {
                    value: self.series_id.clone(),
                }),
                generation: self.generation,
            }),
            nonce: self.nonce.to_vec(),
            ciphertext: self.ciphertext.clone(),
            wrapped_deks: self
                .wraps
                .iter()
                .map(|wrap| DekWrap {
                    kek_ref: Some(KeyRef {
                        value: wrap.kek_ref.clone(),
                    }),
                    wrapping_algorithm: WrappingAlgorithm::EnvelopeWrappingV1 as i32,
                    wrapped_dek: wrap.wrapped_dek.clone(),
                })
                .collect(),
            aad_descriptor: Some(AadDescriptor {
                layout: AadLayout::TokenSet as i32,
            }),
        };
        let mut encoded = Vec::with_capacity(1 + wire.encoded_len());
        encoded.push(TOKEN_SET_ENVELOPE_VERSION);
        encoded.extend_from_slice(&wire.encode_to_vec());
        encoded
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, EnvelopeError> {
        let Some((&version, rest)) = bytes.split_first() else {
            return Err(EnvelopeError::Empty);
        };
        if version != TOKEN_SET_ENVELOPE_VERSION {
            return Err(EnvelopeError::Version);
        }
        let wire = SealedContent::decode(rest).map_err(|_| EnvelopeError::Wire)?;
        Self::try_from(wire)
    }
}

impl TryFrom<SealedContent> for TokenSetEnvelope {
    type Error = EnvelopeError;

    fn try_from(wire: SealedContent) -> Result<Self, Self::Error> {
        if wire.algorithm != SealingAlgorithm::Aes256GcmHkdfSha256 as i32 {
            return Err(EnvelopeError::Invalid);
        }
        let key_ref = wire.key_ref.ok_or(EnvelopeError::Invalid)?;
        let series_id = key_ref.series_id.ok_or(EnvelopeError::Invalid)?.value;
        if series_id.is_empty() || key_ref.generation == 0 {
            return Err(EnvelopeError::Invalid);
        }
        let nonce: [u8; 12] = wire.nonce.as_slice().try_into().map_err(|_| EnvelopeError::Invalid)?;
        if wire.ciphertext.len() < MIN_CIPHERTEXT_LEN {
            return Err(EnvelopeError::Invalid);
        }
        let descriptor = wire.aad_descriptor.ok_or(EnvelopeError::Invalid)?;
        if descriptor.layout != AadLayout::TokenSet as i32 {
            return Err(EnvelopeError::Invalid);
        }
        if !(1..=2).contains(&wire.wrapped_deks.len()) {
            return Err(EnvelopeError::Invalid);
        }
        let wraps = wire
            .wrapped_deks
            .into_iter()
            .map(TokenSetWrap::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            series_id,
            generation: key_ref.generation,
            wraps,
            nonce,
            ciphertext: wire.ciphertext,
        })
    }
}

impl TryFrom<DekWrap> for TokenSetWrap {
    type Error = EnvelopeError;

    fn try_from(wrap: DekWrap) -> Result<Self, Self::Error> {
        if wrap.wrapping_algorithm != WrappingAlgorithm::EnvelopeWrappingV1 as i32 {
            return Err(EnvelopeError::Invalid);
        }
        let kek_ref = wrap.kek_ref.ok_or(EnvelopeError::Invalid)?.value;
        if kek_ref.is_empty() || wrap.wrapped_dek.is_empty() || wrap.wrapped_dek.len() > MAX_WRAPPED_DEK_LEN {
            return Err(EnvelopeError::Invalid);
        }
        Ok(Self {
            kek_ref,
            wrapped_dek: wrap.wrapped_dek,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_set_layout_is_distinct_from_the_adr_0083_layouts() {
        assert_eq!(AadLayout::TokenSet as i32, 5);
        assert_ne!(AadLayout::TokenSet as i32, AadLayout::KvRecord as i32);
    }

    #[test]
    fn envelope_round_trips_the_versioned_wire_form() {
        let envelope = TokenSetEnvelope {
            series_id: "tenant.token-sets".to_owned(),
            generation: 1,
            wraps: vec![TokenSetWrap {
                kek_ref: "key-1".to_owned(),
                wrapped_dek: vec![1, 2, 3],
            }],
            nonce: [7; 12],
            ciphertext: vec![9; 32],
        };
        let decoded = TokenSetEnvelope::decode(&envelope.encode()).expect("decode");
        assert_eq!(decoded, envelope);
    }

    #[test]
    fn envelope_refuses_an_unknown_version() {
        let envelope = TokenSetEnvelope {
            series_id: "tenant.token-sets".to_owned(),
            generation: 1,
            wraps: vec![TokenSetWrap {
                kek_ref: "key-1".to_owned(),
                wrapped_dek: vec![1],
            }],
            nonce: [0; 12],
            ciphertext: vec![0; 16],
        };
        let mut encoded = envelope.encode();
        encoded[0] = 99;
        assert_eq!(TokenSetEnvelope::decode(&encoded), Err(EnvelopeError::Version));
    }

    #[test]
    fn customer_managed_wire_preserves_both_ordered_wraps() {
        let wire = SealedContent {
            algorithm: SealingAlgorithm::Aes256GcmHkdfSha256 as i32,
            key_ref: Some(DataKeyRef {
                series_id: Some(DataKeySeriesId {
                    value: "tenant.token-sets".to_owned(),
                }),
                generation: 1,
            }),
            nonce: vec![0; 12],
            ciphertext: vec![0; 16],
            wrapped_deks: ["platform-key", "customer-key"]
                .into_iter()
                .map(|key| DekWrap {
                    kek_ref: Some(KeyRef { value: key.to_owned() }),
                    wrapping_algorithm: WrappingAlgorithm::EnvelopeWrappingV1 as i32,
                    wrapped_dek: vec![1],
                })
                .collect(),
            aad_descriptor: Some(AadDescriptor {
                layout: AadLayout::TokenSet as i32,
            }),
        };
        let mut encoded = vec![TOKEN_SET_ENVELOPE_VERSION];
        encoded.extend_from_slice(&wire.encode_to_vec());
        let decoded = TokenSetEnvelope::decode(&encoded).expect("decode both wraps");
        assert_eq!(decoded.encode(), encoded);
    }
}
