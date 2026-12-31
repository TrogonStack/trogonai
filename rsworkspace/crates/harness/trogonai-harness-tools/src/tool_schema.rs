//! Typed builders for the flat object schemas the tools advertise.
//!
//! The field order of every struct here is the key order of the advertised schema.

use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;
use trogonai_harness_types::ToolName;

/// One property of an object schema.
#[derive(Serialize)]
pub(crate) struct Property {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    variants: Option<&'static [&'static str]>,
    #[serde(rename = "minLength", skip_serializing_if = "Option::is_none")]
    min_length: Option<u64>,
    #[serde(rename = "maxLength", skip_serializing_if = "Option::is_none")]
    max_length: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Box<Property>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl Property {
    fn of(kind: &'static str, description: Option<String>) -> Self {
        Self {
            kind,
            variants: None,
            min_length: None,
            max_length: None,
            minimum: None,
            items: None,
            description,
        }
    }

    /// A string property.
    pub(crate) fn string(description: impl Into<String>) -> Self {
        Self::of("string", Some(description.into()))
    }

    /// A string property with no description.
    pub(crate) fn bare_string() -> Self {
        Self::of("string", None)
    }

    /// An integer property.
    pub(crate) fn integer(description: impl Into<String>) -> Self {
        Self::of("integer", Some(description.into()))
    }

    /// An object property.
    pub(crate) fn object(description: impl Into<String>) -> Self {
        Self::of("object", Some(description.into()))
    }

    /// An array property over `items`.
    pub(crate) fn array(items: Self, description: impl Into<String>) -> Self {
        let mut property = Self::of("array", Some(description.into()));
        property.items = Some(Box::new(items));
        property
    }

    /// Restricts the property to `variants`.
    pub(crate) fn variants(mut self, variants: &'static [&'static str]) -> Self {
        self.variants = Some(variants);
        self
    }

    /// Sets `minLength`.
    pub(crate) fn min_length(mut self, length: usize) -> Self {
        self.min_length = Some(widen(length));
        self
    }

    /// Sets `maxLength`.
    pub(crate) fn max_length(mut self, length: usize) -> Self {
        self.max_length = Some(widen(length));
        self
    }

    /// Sets `minimum`.
    pub(crate) fn minimum(mut self, minimum: usize) -> Self {
        self.minimum = Some(widen(minimum));
        self
    }
}

fn widen(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// The named properties of an object, serialized in the order given.
struct Properties(Vec<(&'static str, Property)>);

impl Serialize for Properties {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, property) in &self.0 {
            map.serialize_entry(name, property)?;
        }
        map.end()
    }
}

/// An object schema: its properties, which are required, and whether others are refused.
#[derive(Serialize)]
pub(crate) struct ObjectSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: Properties,
    required: Vec<&'static str>,
    #[serde(rename = "additionalProperties", skip_serializing_if = "Option::is_none")]
    additional_properties: Option<bool>,
}

impl ObjectSchema {
    /// An object that accepts unlisted properties.
    pub(crate) fn open(properties: Vec<(&'static str, Property)>, required: Vec<&'static str>) -> Self {
        Self {
            kind: "object",
            properties: Properties(properties),
            required,
            additional_properties: None,
        }
    }

    /// An object whose schema says that it accepts unlisted properties.
    pub(crate) fn explicitly_open(properties: Vec<(&'static str, Property)>, required: Vec<&'static str>) -> Self {
        Self {
            additional_properties: Some(true),
            ..Self::open(properties, required)
        }
    }

    /// An object that refuses unlisted properties.
    pub(crate) fn closed(properties: Vec<(&'static str, Property)>, required: Vec<&'static str>) -> Self {
        Self {
            additional_properties: Some(false),
            ..Self::open(properties, required)
        }
    }

    /// The schema as the JSON a tool spec carries.
    pub(crate) fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// The name of a tool this crate ships.
pub(crate) const fn shipped_name(name: &'static str) -> ToolName {
    ToolName::from_static(name)
}
