use std::ffi::OsStr;
use std::fmt;
use std::str::FromStr;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use clap::builder::{TypedValueParser, ValueParserFactory};
use clap::error::{ContextKind, ContextValue, ErrorKind};

use crate::aead_cipher::{aead_decrypt, aead_encrypt};
use crate::constants::{KEY_LEN, NONCE_LEN};
use crate::{KeyBinding, KmsError, KmsProvider};

/// A root key held in process memory.
///
/// It parses from the standard base64 encoding of exactly 32 bytes. `Debug` never shows the key.
#[derive(Clone)]
pub struct InProcessKey {
    key: [u8; KEY_LEN],
}

impl InProcessKey {
    pub fn from_bytes(key: [u8; KEY_LEN]) -> Self {
        Self { key }
    }
}

impl FromStr for InProcessKey {
    type Err = KmsError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let decoded = BASE64.decode(raw.trim()).map_err(|_| KmsError::InvalidEncoding)?;
        let actual = decoded.len();
        let key = <[u8; KEY_LEN]>::try_from(decoded).map_err(|_| KmsError::InvalidKeyLength {
            expected: KEY_LEN,
            actual,
        })?;
        Ok(Self { key })
    }
}

/// Clap's default parse error quotes the rejected value, which here is a near-miss root key, so this parser
/// reports why a key was rejected without it. Every `InProcessKey` argument picks it up through
/// [`ValueParserFactory`].
#[derive(Clone, Copy, Debug, Default)]
pub struct InProcessKeyParser;

impl TypedValueParser for InProcessKeyParser {
    type Value = InProcessKey;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<InProcessKey, clap::Error> {
        let reason = match value.to_str() {
            Some(raw) => match raw.parse() {
                Ok(key) => return Ok(key),
                Err(error) => KmsError::to_string(&error),
            },
            None => "the key is not valid UTF-8".to_string(),
        };
        let message = match arg {
            Some(arg) => format!("invalid value for '{arg}': {reason}"),
            None => reason,
        };
        let mut rejection = clap::Error::raw(ErrorKind::ValueValidation, message).format(&mut cmd.clone());
        if let Some(arg) = arg {
            rejection.insert(ContextKind::InvalidArg, ContextValue::String(arg.to_string()));
        }
        Err(rejection)
    }
}

impl ValueParserFactory for InProcessKey {
    type Parser = InProcessKeyParser;

    fn value_parser() -> Self::Parser {
        InProcessKeyParser
    }
}

impl fmt::Debug for InProcessKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InProcessKey([REDACTED])")
    }
}

#[async_trait]
impl KmsProvider for InProcessKey {
    async fn encrypt(&self, binding: KeyBinding<'_>, plaintext: &[u8]) -> Result<(Vec<u8>, [u8; NONCE_LEN]), KmsError> {
        aead_encrypt(&self.key, &binding.aad(), plaintext)
    }

    async fn decrypt(
        &self,
        binding: KeyBinding<'_>,
        ciphertext: &[u8],
        nonce: &[u8; NONCE_LEN],
    ) -> Result<Vec<u8>, KmsError> {
        aead_decrypt(&self.key, &binding.aad(), ciphertext, nonce)
    }
}
