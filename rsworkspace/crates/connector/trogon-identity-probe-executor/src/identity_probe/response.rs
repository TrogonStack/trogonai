use std::cell::Cell;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use trogonai_proto::connections::types::v1alpha1::{ProviderAccountIdentityInput, ProviderIdentityComponent};

use super::ports::ProviderIdentityResponse;
use trogon_connector_control::authorization_attempts::IdentityError;

pub(super) const MAX_IDENTITY_PROVIDER_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const MAX_IDENTITY_COMPONENT_CHARS: usize = 512;
const MAX_IDENTITY_COMPONENT_BYTES: usize = 2048;

pub(super) fn parse_identity(
    response: &ProviderIdentityResponse,
    bearer: &[u8],
) -> Result<ProviderAccountIdentityInput, IdentityError> {
    if response.status != 200 {
        return Err(probe_failed("Linear identity probe returned a non-success status"));
    }
    if response
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
    {
        return Err(probe_failed("Linear identity response used a content encoding"));
    }
    if !response.content_type.as_deref().is_some_and(is_json_media_type) {
        return Err(probe_failed("Linear identity response was not JSON"));
    }
    if response.body.is_empty() || response.body.len() > MAX_IDENTITY_PROVIDER_RESPONSE_BYTES {
        return Err(probe_failed("Linear identity response exceeded its bound"));
    }
    if contains_credential(&response.body, bearer) {
        return Err(probe_failed("Linear identity response echoed the credential"));
    }
    let document = StrictJson::new(MAX_JSON_DEPTH)
        .parse(&response.body)
        .map_err(|error| match error {
            JsonError::DuplicateMember => probe_failed("Linear identity response had duplicate JSON members"),
            JsonError::DepthExceeded => probe_failed("Linear identity response was too deep"),
            JsonError::RootNotObject => probe_failed("Linear identity response was not an object"),
            JsonError::Invalid => probe_failed("Linear identity response was not valid JSON"),
        })?;
    if json_contains_credential(&document, bearer) {
        return Err(probe_failed("Linear identity response echoed the credential"));
    }
    let root = document
        .as_object()
        .ok_or_else(|| probe_failed("Linear identity response was not an object"))?;
    if root.get("errors").is_some_and(|errors| !errors.is_null()) {
        return Err(probe_failed("Linear identity probe returned GraphQL errors"));
    }
    let data = root
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| probe_failed("Linear identity response had no successful data"))?;
    let viewer = data
        .get("viewer")
        .and_then(Value::as_object)
        .ok_or_else(|| probe_failed("Linear identity response had no viewer"))?;
    let account_id = viewer
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| probe_failed("Linear identity response had no account id"))?;
    let organization_id = viewer
        .get("organization")
        .and_then(Value::as_object)
        .and_then(|organization| organization.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| probe_failed("Linear identity response had no organization id"))?;
    Ok(ProviderAccountIdentityInput {
        account_id: identity_component(account_id)?.into(),
        organization_id: identity_component(organization_id)?.into(),
        ..Default::default()
    })
}

fn is_json_media_type(content_type: &str) -> bool {
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    media_type.eq_ignore_ascii_case("application/json")
        || media_type.eq_ignore_ascii_case("application/graphql-response+json")
}

fn identity_component(value: &str) -> Result<ProviderIdentityComponent, IdentityError> {
    if value.is_empty()
        || value.chars().count() > MAX_IDENTITY_COMPONENT_CHARS
        || value.len() > MAX_IDENTITY_COMPONENT_BYTES
        || value
            .chars()
            .any(|character| matches!(character, '\u{0}'..='\u{1f}' | '\u{7f}'))
    {
        return Err(probe_failed("Linear identity component is invalid"));
    }
    Ok(ProviderIdentityComponent {
        value: value.to_owned(),
    })
}

fn json_contains_credential(value: &Value, bearer: &[u8]) -> bool {
    match value {
        Value::String(string) => contains_credential(string.as_bytes(), bearer),
        Value::Array(values) => values.iter().any(|value| json_contains_credential(value, bearer)),
        Value::Object(values) => values
            .iter()
            .any(|(key, value)| contains_credential(key.as_bytes(), bearer) || json_contains_credential(value, bearer)),
        _ => false,
    }
}

fn contains_credential(haystack: &[u8], bearer: &[u8]) -> bool {
    if bearer.is_empty() {
        return false;
    }
    let encoded = [
        bearer.to_vec(),
        STANDARD.encode(bearer).into_bytes(),
        URL_SAFE_NO_PAD.encode(bearer).into_bytes(),
        percent_encoded(bearer, true),
        percent_encoded(bearer, false),
    ];
    encoded
        .iter()
        .filter(|needle| !needle.is_empty())
        .any(|needle| haystack.windows(needle.len()).any(|window| window == needle.as_slice()))
}

fn percent_encoded(bytes: &[u8], uppercase: bool) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(bytes.len().saturating_mul(3));
    for byte in bytes {
        encoded.push(b'%');
        let digits = if uppercase {
            b"0123456789ABCDEF"
        } else {
            b"0123456789abcdef"
        };
        encoded.push(digits[usize::from(byte >> 4)]);
        encoded.push(digits[usize::from(byte & 0x0f)]);
    }
    encoded
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JsonError {
    DuplicateMember,
    DepthExceeded,
    RootNotObject,
    Invalid,
}

struct StrictJson {
    max_depth: usize,
}

impl StrictJson {
    const fn new(max_depth: usize) -> Self {
        Self { max_depth }
    }

    fn parse(&self, bytes: &[u8]) -> Result<Value, JsonError> {
        let violation = Cell::new(None);
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        let value = ValueSeed {
            depth: 0,
            max_depth: self.max_depth,
            violation: &violation,
        }
        .deserialize(&mut deserializer)
        .map_err(|_| violation.get().unwrap_or(JsonError::Invalid))?;
        if deserializer.end().is_err() {
            return Err(JsonError::Invalid);
        }
        if !value.is_object() {
            return Err(JsonError::RootNotObject);
        }
        Ok(value)
    }
}

struct ValueSeed<'a> {
    depth: usize,
    max_depth: usize,
    violation: &'a Cell<Option<JsonError>>,
}

impl<'de> DeserializeSeed<'de> for ValueSeed<'_> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        if self.depth > self.max_depth {
            self.violation.set(Some(JsonError::DepthExceeded));
            return Err(de::Error::custom("JSON depth exceeded"));
        }
        deserializer.deserialize_any(JsonValueVisitor {
            depth: self.depth,
            max_depth: self.max_depth,
            violation: self.violation,
        })
    }
}

struct JsonValueVisitor<'a> {
    depth: usize,
    max_depth: usize,
    violation: &'a Cell<Option<JsonError>>,
}

impl<'de> Visitor<'de> for JsonValueVisitor<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(Value::from(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        ValueSeed {
            depth: self.depth,
            max_depth: self.max_depth,
            violation: self.violation,
        }
        .deserialize(deserializer)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(ValueSeed {
            depth: self.depth.saturating_add(1),
            max_depth: self.max_depth,
            violation: self.violation,
        })? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if values.contains_key(&key) {
                self.violation.set(Some(JsonError::DuplicateMember));
                return Err(de::Error::custom("duplicate JSON member"));
            }
            let value = map.next_value_seed(ValueSeed {
                depth: self.depth.saturating_add(1),
                max_depth: self.max_depth,
                violation: self.violation,
            })?;
            values.insert(key, value);
        }
        Ok(Value::Object(values))
    }
}

fn probe_failed(message: &'static str) -> IdentityError {
    IdentityError::ProbeFailed(message.to_owned())
}
