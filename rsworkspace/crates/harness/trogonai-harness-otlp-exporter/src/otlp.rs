//! The OTLP messages, encoded from plain values.
//!
//! Field numbers are those of `opentelemetry-proto`'s `common`, `resource`,
//! `trace` and `metrics` packages; each message's encoder lists the fields it
//! writes. The tests decode every request with the upstream messages.

use crate::conventions::{SCHEMA_URL, SCOPE_NAME};
use crate::proto::Writer;

/// An attribute value. Only the kinds the exporter writes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Value {
    /// A string.
    Str(String),
    /// A non-negative integer.
    Int(u64),
    /// A list of strings.
    StrList(Vec<String>),
    /// A boolean.
    Bool(bool),
}

/// One attribute.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Attribute {
    /// Its key.
    pub key: String,
    /// Its value.
    pub value: Value,
}

impl Attribute {
    /// A string attribute.
    #[must_use]
    pub fn str(key: &str, value: impl Into<String>) -> Self {
        Self {
            key: key.to_owned(),
            value: Value::Str(value.into()),
        }
    }

    /// An integer attribute.
    #[must_use]
    pub fn int(key: &str, value: u64) -> Self {
        Self {
            key: key.to_owned(),
            value: Value::Int(value),
        }
    }

    /// A boolean attribute.
    #[must_use]
    pub fn bool(key: &str, value: bool) -> Self {
        Self {
            key: key.to_owned(),
            value: Value::Bool(value),
        }
    }

    /// A string-list attribute.
    #[must_use]
    pub fn str_list(key: &str, values: Vec<String>) -> Self {
        Self {
            key: key.to_owned(),
            value: Value::StrList(values),
        }
    }
}

/// `AnyValue`: string 1, bool 2, int 3, array 5.
///
/// `AnyValue` is a `oneof`, so every member is written even at its default:
/// an empty string, a `false` or a zero would otherwise leave no member set.
fn any_value(value: &Value) -> Writer {
    let mut any = Writer::new();
    match value {
        Value::Str(text) => any.string_always(1, text),
        Value::Bool(flag) => any.varint_always(2, u64::from(*flag)),
        Value::Int(number) => any.varint_always(3, *number),
        Value::StrList(items) => {
            // `ArrayValue`: values 1.
            let mut array = Writer::new();
            for item in items {
                array.message(1, any_value(&Value::Str(item.clone())));
            }
            any.message(5, array);
        }
    }
    any
}

/// `KeyValue`: key 1, value 2.
fn key_value(attribute: &Attribute) -> Writer {
    let mut pair = Writer::new();
    pair.string(1, &attribute.key);
    pair.message(2, any_value(&attribute.value));
    pair
}

/// Writes `attributes` as repeated `KeyValue` at `field`.
pub fn attributes(message: &mut Writer, field: u32, attributes: &[Attribute]) {
    for attribute in attributes {
        message.message(field, key_value(attribute));
    }
}

/// `Resource`: attributes 1.
#[must_use]
pub fn resource(resource_attributes: &[Attribute]) -> Writer {
    let mut resource = Writer::new();
    attributes(&mut resource, 1, resource_attributes);
    resource
}

/// `InstrumentationScope`: name 1, version 2.
#[must_use]
pub fn scope() -> Writer {
    let mut scope = Writer::new();
    scope.string(1, SCOPE_NAME);
    scope.string(2, env!("CARGO_PKG_VERSION"));
    scope
}

/// The schema URL every scope carries.
#[must_use]
pub const fn schema_url() -> &'static str {
    SCHEMA_URL
}

#[cfg(test)]
mod tests;
