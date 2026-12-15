//! Codec: encode Rust values to/from the wire `Value` format.
//!
//! Wire format:
//!   encode: `T → serde_json → JSON bytes → base64(URL_SAFE_NO_PAD) → Value { data }`
//!   decode: `Value { data } → base64 decode → JSON bytes → T`
//!
//! The server uses standard base64 (with padding) in its reference SDK (`codec.rs`),
//! but the durable-nats server's `stream.rs` uses URL_SAFE_NO_PAD for subjects.
//! For the data payload itself we follow the reference SDK and use standard base64
//! so that any future cross-SDK interop works as expected.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::{de::DeserializeOwned, Serialize};

use crate::error::{ClientError, Result};
use crate::wire::Value;

// ─── Encryptor ────────────────────────────────────────────────────────────────

/// Hook for encrypting / decrypting the base64-encoded payload bytes.
///
/// The default implementation is a passthrough. Supply a custom encryptor via
/// [`JsonCodec::with_encryptor`] to add at-rest encryption of promise data.
pub trait Encryptor: Send + Sync {
    fn encrypt(&self, data: &[u8]) -> Vec<u8>;
    fn decrypt(&self, data: &[u8]) -> Vec<u8>;
}

/// Passthrough encryptor: does nothing.
pub struct PassthroughEncryptor;

impl Encryptor for PassthroughEncryptor {
    fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        data.to_vec()
    }
    fn decrypt(&self, data: &[u8]) -> Vec<u8> {
        data.to_vec()
    }
}

// ─── JsonCodec ────────────────────────────────────────────────────────────────

/// Stateful codec that optionally applies an [`Encryptor`] to the payload.
pub struct JsonCodec {
    encryptor: Box<dyn Encryptor>,
}

impl JsonCodec {
    /// Build a codec with the passthrough (no-op) encryptor.
    pub fn new() -> Self {
        Self {
            encryptor: Box::new(PassthroughEncryptor),
        }
    }

    /// Replace the encryptor. Encrypted data is written during `encode` and
    /// decrypted during `decode`.
    pub fn with_encryptor(mut self, encryptor: Box<dyn Encryptor>) -> Self {
        self.encryptor = encryptor;
        self
    }

    /// Encode a serializable value into the wire `Value` format, applying the
    /// encryptor to the raw JSON bytes before base64-encoding.
    pub fn encode<T: Serialize>(&self, value: &T) -> Result<Value> {
        let json_val = serde_json::to_value(value)?;
        if json_val.is_null() {
            return Ok(Value {
                headers: None,
                data: Some(String::new()),
            });
        }
        let json_str = serde_json::to_string(&json_val)?;
        let encrypted = self.encryptor.encrypt(json_str.as_bytes());
        let b64 = BASE64.encode(&encrypted);
        Ok(Value {
            headers: None,
            data: Some(b64),
        })
    }

    /// Decode a wire `Value` back into a Rust type, applying the encryptor's
    /// decrypt step before JSON deserialization.
    pub fn decode<T: DeserializeOwned>(&self, value: &Value) -> Result<Option<T>> {
        #[cfg(feature = "payload-protection")]
        if value
            .headers
            .as_ref()
            .is_some_and(|headers| headers.contains_key(crate::protection::KEY_ALIAS_HEADER))
        {
            return Err(ClientError::UnsupportedEnvelope {
                reason: "protection_not_configured".to_owned(),
                alias: value
                    .headers
                    .as_ref()
                    .and_then(|headers| headers.get(crate::protection::KEY_ALIAS_HEADER))
                    .cloned()
                    .map(Box::new),
                origin: String::new(),
                field: None,
                promise_id: None,
            });
        }
        let s = match &value.data {
            Some(s) if s.is_empty() => return Ok(None),
            Some(s) => s,
            None => return Ok(None),
        };
        let raw = BASE64.decode(s).map_err(ClientError::Base64Error)?;
        let decrypted = self.encryptor.decrypt(&raw);
        let decoded: T = serde_json::from_slice(&decrypted)?;
        Ok(Some(decoded))
    }
}

impl Default for JsonCodec {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Module-level helpers (passthrough, for backwards compatibility) ───────────

/// Encode a serializable Rust value into the wire `Value` format.
///
/// Returns `Value { data: Some("<base64>") }`.
/// A `null` / unit value encodes to `Value { data: Some("") }`.
pub fn encode<T: Serialize>(value: &T) -> Result<Value> {
    JsonCodec::new().encode(value)
}

/// Decode a wire `Value` back into a Rust type.
///
/// Returns `None` when `data` is absent or empty.
pub fn decode<T: DeserializeOwned>(value: &Value) -> Result<Option<T>> {
    JsonCodec::new().decode(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_json_value() {
        let original = json!({"hello": "world", "n": 42});
        let encoded = encode(&original).unwrap();
        assert!(encoded.data.is_some());
        assert!(!encoded.data.as_ref().unwrap().is_empty());

        let decoded: serde_json::Value = decode(&encoded).unwrap().unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn encode_null_gives_empty_data() {
        let null: Option<String> = None;
        let encoded = encode(&null).unwrap();
        assert_eq!(encoded.data, Some(String::new()));
    }

    #[test]
    fn decode_empty_data_gives_none() {
        let v = Value {
            headers: None,
            data: Some(String::new()),
        };
        let result: Option<String> = decode(&v).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn decode_absent_data_gives_none() {
        let v = Value {
            headers: None,
            data: None,
        };
        let result: Option<String> = decode(&v).unwrap();
        assert!(result.is_none());
    }
}
