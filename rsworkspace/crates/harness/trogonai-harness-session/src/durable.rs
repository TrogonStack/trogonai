//! The field-level rules every durable session record is written and read by.
//!
//! Two ideas run through it. A record is written once and read by every runtime that
//! follows, so what goes out is canonical: one spelling per value, so two
//! readers cannot disagree about what was stored. And what comes back is
//! checked rather than trusted, because the file survived a crash, a sync tool,
//! or a hand edit between the write and the read.

use crate::constants::MAX_MODEL_BYTES;
use serde_json::{Map, Value};
use trogonai_harness_text::base64;
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_workspace::MAX_PATH_BYTES;

use crate::stored_session::SessionFormatError;

/// Bytes as a durable record stores them.
///
/// Most stored bytes are text and are stored as a JSON string. The ones that
/// are not are a real case, not a hypothetical: a tool's output is whatever the
/// command wrote, and a record that dropped or replaced the parts that were not
/// UTF-8 would replay as something the model never saw. Those are stored as a
/// base64 object instead.
///
/// Which of the two a value uses is not a choice a caller makes. It follows
/// from the bytes, so the same bytes always store the same way and a reader can
/// refuse the spelling that does not match its contents.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct DurableBytes(Vec<u8>);

impl DurableBytes {
    /// Wraps bytes for storage.
    #[must_use]
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    /// The bytes themselves.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The bytes as text, when they are text.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    /// The bytes, released from the wrapper.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// How the record stores these bytes.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self.as_str() {
            Some(text) => Value::String(text.to_owned()),
            None => {
                let mut encoded = Map::new();
                encoded.insert("encoding".to_owned(), Value::String("base64".to_owned()));
                encoded.insert("data".to_owned(), Value::String(base64::encode(&self.0)));
                Value::Object(encoded)
            }
        }
    }

    /// Reads stored bytes back.
    ///
    /// The base64 form is held to more than decoding: the encoding must be the
    /// only one of those bytes, and the bytes must be ones that could not have
    /// been stored as a string. Otherwise the same value would have two
    /// spellings, and a record's meaning would depend on which writer produced
    /// it.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] for anything that is not one
    /// of the two forms, spelled the way this writes it.
    pub fn from_json(value: &Value) -> Result<Self, SessionFormatError> {
        match value {
            Value::String(text) => Ok(Self(text.clone().into_bytes())),
            Value::Object(encoded) => {
                let mut entries = encoded.iter();
                let (Some(("encoding", encoding)), Some(("data", data)), None) = (
                    entries.next().map(|(key, value)| (key.as_str(), value)),
                    entries.next().map(|(key, value)| (key.as_str(), value)),
                    entries.next(),
                ) else {
                    return Err(SessionFormatError::Malformed);
                };
                if encoding.as_str() != Some("base64") {
                    return Err(SessionFormatError::Malformed);
                }
                let data = data.as_str().ok_or(SessionFormatError::Malformed)?;
                let decoded = base64::decode(data).map_err(|_| SessionFormatError::Malformed)?;
                if std::str::from_utf8(&decoded).is_ok() {
                    return Err(SessionFormatError::Malformed);
                }
                Ok(Self(decoded))
            }
            _ => Err(SessionFormatError::Malformed),
        }
    }

    /// Reads back stored bytes that were allowed to be absent.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when something is stored and
    /// it is not stored bytes.
    pub fn optional_from_json(value: &Value) -> Result<Option<Self>, SessionFormatError> {
        match value {
            Value::Null => Ok(None),
            _ => Self::from_json(value).map(Some),
        }
    }

    /// Reads back the stored bytes under `key`, which have to be there.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the key is missing or
    /// what is under it is not stored bytes.
    pub fn required_from_object(object: &Map<String, Value>, key: &str) -> Result<Self, SessionFormatError> {
        Self::from_json(object.get(key).ok_or(SessionFormatError::Malformed)?)
    }

    /// Reads back a stored run of bytes.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the value is not an array
    /// or any element is not stored bytes.
    pub fn array_from_json(value: &Value) -> Result<Vec<Self>, SessionFormatError> {
        value
            .as_array()
            .ok_or(SessionFormatError::Malformed)?
            .iter()
            .map(Self::from_json)
            .collect()
    }
}

impl From<&str> for DurableBytes {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl From<String> for DurableBytes {
    fn from(text: String) -> Self {
        Self(text.into_bytes())
    }
}

/// The object behind a value, when it is one.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when it is not.
pub fn require_object(value: &Value) -> Result<&Map<String, Value>, SessionFormatError> {
    value.as_object().ok_or(SessionFormatError::Malformed)
}

/// The object behind a value, when it holds exactly `keys` and nothing else.
///
/// A record with a key nobody put there was written by something that is not
/// this format, and one missing a key is not the shape it claims to be. Both
/// are refused rather than read around, so a field silently added by a future
/// The runtime cannot be silently dropped by this one.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the value is not an object,
/// or when its keys are not exactly `keys`.
pub fn exact_object<'value>(
    value: &'value Value,
    keys: &[&str],
) -> Result<&'value Map<String, Value>, SessionFormatError> {
    let object = require_object(value)?;
    if object.len() != keys.len() || !object.keys().all(|key| keys.contains(&key.as_str())) {
        return Err(SessionFormatError::Malformed);
    }
    Ok(object)
}

/// Checks a stored workspace root.
///
/// A relative root bounds nothing, since what it bounds depends on where the runtime
/// happens to be running from when the record is read back.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the root is empty, longer
/// than a path may be, or not absolute.
pub fn validate_workspace_root(root: &str) -> Result<(), SessionFormatError> {
    if root.is_empty()
        || root.len() > MAX_PATH_BYTES
        || !trogonai_harness_types::path::is_absolute(std::path::Path::new(root))
    {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

/// Checks a stored model name.
///
/// The name goes back out in a request and into what a person is shown, so a
/// control character or an edge of whitespace in it is refused here rather than
/// carried to either.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the name is empty, too long,
/// starts or ends with whitespace, or holds a control character.
pub fn validate_model(model: &str) -> Result<(), SessionFormatError> {
    if model.is_empty() || model.len() > MAX_MODEL_BYTES {
        return Err(SessionFormatError::Malformed);
    }
    let bytes = model.as_bytes();
    let padded =
        bytes.first().is_some_and(u8::is_ascii_whitespace) || bytes.last().is_some_and(u8::is_ascii_whitespace);
    if padded || bytes.iter().any(u8::is_ascii_control) {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

/// Reads back a stored conversation language.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the tag is empty, too long,
/// padded with whitespace, or holds a control character.
pub fn parse_conversation_language(raw: &str) -> Result<ConversationLanguage, SessionFormatError> {
    if raw.is_empty()
        || raw.len() > ConversationLanguage::MAX_BYTES
        || raw.trim_matches([' ', '\t', '\r', '\n']) != raw
        || raw.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(SessionFormatError::Malformed);
    }
    ConversationLanguage::new(raw).map_err(|_| SessionFormatError::Malformed)
}

#[cfg(test)]
#[path = "durable_tests.rs"]
mod tests;
