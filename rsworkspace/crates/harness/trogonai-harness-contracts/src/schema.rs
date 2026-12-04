//! The shape of a tool's arguments, as the provider is told it.

use std::borrow::Cow;

use serde_json::{Map, Value};

mod constants;
use constants::{CARRIED_VALUES, NAMED_SCHEMAS};
pub use constants::{DESCRIPTION_MAX_BYTES, TRUNCATION_MARKER};

/// A description cut down to what a provider is sent.
///
/// The cut lands on a character boundary, so the marker always follows whole characters.
#[must_use]
pub fn capped_description(text: &str) -> Cow<'_, str> {
    if text.len() <= DESCRIPTION_MAX_BYTES {
        return Cow::Borrowed(text);
    }
    let prefix =
        trogonai_harness_text::boundary::prefix_by_bytes(text, DESCRIPTION_MAX_BYTES - TRUNCATION_MARKER.len());
    Cow::Owned(format!("{prefix}{TRUNCATION_MARKER}"))
}

/// A tool's input schema with every description in it cut down to what a
/// provider is sent.
///
/// The cap on a tool's own description holds for an argument's too, and for
/// the same reason: text past it is paid for on every request and read by
/// nobody who can act on it. A schema with nothing over the cap is lent back
/// as it was, which is nearly every schema.
#[must_use]
pub fn capped_schema_descriptions(schema: &Value) -> Cow<'_, Value> {
    if !says_too_much(schema) {
        return Cow::Borrowed(schema);
    }
    let mut capped = schema.clone();
    cap_descriptions(&mut capped);
    Cow::Owned(capped)
}

/// Whether any description in `schema` is longer than a provider is sent.
fn says_too_much(schema: &Value) -> bool {
    match schema {
        Value::Object(keywords) => keywords.iter().any(|(keyword, value)| {
            if CARRIED_VALUES.contains(&keyword.as_str()) {
                false
            } else if NAMED_SCHEMAS.contains(&keyword.as_str()) {
                value.as_object().is_some_and(|named| named.values().any(says_too_much))
            } else if keyword == "description" {
                value.as_str().is_some_and(|text| text.len() > DESCRIPTION_MAX_BYTES)
            } else {
                says_too_much(value)
            }
        }),
        Value::Array(schemas) => schemas.iter().any(says_too_much),
        _ => false,
    }
}

/// Cuts every description in `schema` that [`says_too_much`] found.
fn cap_descriptions(schema: &mut Value) {
    match schema {
        Value::Object(keywords) => {
            for (keyword, value) in keywords.iter_mut() {
                if CARRIED_VALUES.contains(&keyword.as_str()) {
                    continue;
                }
                if NAMED_SCHEMAS.contains(&keyword.as_str()) {
                    if let Some(named) = value.as_object_mut() {
                        named.values_mut().for_each(cap_descriptions);
                    }
                } else if keyword == "description" {
                    if let Value::String(text) = value
                        && let Cow::Owned(cut) = capped_description(text)
                    {
                        *text = cut;
                    }
                } else {
                    cap_descriptions(value);
                }
            }
        }
        Value::Array(schemas) => schemas.iter_mut().for_each(cap_descriptions),
        _ => {}
    }
}

/// One of the JSON types a value is allowed to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsonType {
    /// Text.
    #[default]
    String,
    /// A whole number.
    Integer,
    /// True or false.
    Boolean,
    /// An object.
    Object,
    /// A list.
    Array,
}

impl JsonType {
    /// The name JSON Schema knows this type by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::Array => "array",
        }
    }
}

/// The schema of one JSON object.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectSchema {
    /// An object with these fields.
    Fields(Fields),
    /// An object matching exactly one of these schemas.
    OneOf(Vec<ObjectSchema>),
}

impl Default for ObjectSchema {
    fn default() -> Self {
        Self::Fields(Fields::default())
    }
}

impl From<Fields> for ObjectSchema {
    fn from(fields: Fields) -> Self {
        Self::Fields(fields)
    }
}

impl ObjectSchema {
    /// Renders the schema the way a provider reads it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Fields(fields) => fields.to_json(),
            Self::OneOf(alternatives) => {
                let mut schema = Map::new();
                schema.insert(
                    "oneOf".to_owned(),
                    Value::Array(alternatives.iter().map(Self::to_json).collect()),
                );
                Value::Object(schema)
            }
        }
    }
}

/// The fields one object has, and the limits on the object itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields {
    /// The fields, in the order the provider is shown them.
    pub properties: Vec<Property>,
    /// The names of the fields that must be present.
    pub required: Vec<String>,
    /// Whether fields nobody described are allowed, when there is an opinion.
    pub additional_properties: Option<bool>,
    /// The fewest fields an object may carry.
    pub min_properties: Option<usize>,
    /// The most fields an object may carry.
    pub max_properties: Option<usize>,
}

impl Fields {
    /// Renders the fields the way a provider reads them.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut schema = Map::new();
        schema.insert("type".to_owned(), Value::from("object"));
        let mut properties = Map::new();
        for property in &self.properties {
            properties.insert(property.name.clone(), property.to_json());
        }
        schema.insert("properties".to_owned(), Value::Object(properties));
        if let Some(allowed) = self.additional_properties {
            schema.insert("additionalProperties".to_owned(), Value::from(allowed));
        }
        if let Some(fewest) = self.min_properties {
            schema.insert("minProperties".to_owned(), Value::from(fewest));
        }
        if let Some(most) = self.max_properties {
            schema.insert("maxProperties".to_owned(), Value::from(most));
        }
        if !self.required.is_empty() {
            schema.insert(
                "required".to_owned(),
                Value::Array(self.required.iter().map(|name| Value::from(name.as_str())).collect()),
            );
        }
        Value::Object(schema)
    }
}

/// Whether one field may be sent as null.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Nullability {
    /// The field is whatever it is, and never null.
    #[default]
    NeverNull,
    /// The field may be null, described as such when there is anything to say.
    MayBeNull {
        /// What being null means, when it means something worth saying.
        description: String,
    },
}

/// What one field of an object holds.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    /// One value of a JSON type, optionally one of a fixed set.
    One {
        /// The type the value must be.
        json_type: JsonType,
        /// The values it is allowed to be, when it is a fixed set.
        enum_values: Vec<String>,
    },
    /// A list whose entries are all one JSON type, optionally from a fixed set.
    ListOf {
        /// The type every entry must be.
        json_type: JsonType,
        /// The values an entry is allowed to be, when it is a fixed set.
        enum_values: Vec<String>,
    },
    /// A list of objects of one shape.
    ListOfObjects(ObjectSchema),
    /// An object of one shape.
    ///
    /// The object's own schema is written in place of the property, with the
    /// property's description added to it.
    Object(ObjectSchema),
}

impl Default for PropertyValue {
    fn default() -> Self {
        Self::of(JsonType::String)
    }
}

impl PropertyValue {
    /// One value of a type, with nothing said about which values.
    #[must_use]
    pub const fn of(json_type: JsonType) -> Self {
        Self::One {
            json_type,
            enum_values: Vec::new(),
        }
    }

    /// One value of a type, from a fixed set.
    #[must_use]
    pub fn one_of<T: Into<String>>(json_type: JsonType, values: impl IntoIterator<Item = T>) -> Self {
        Self::One {
            json_type,
            enum_values: values.into_iter().map(Into::into).collect(),
        }
    }

    /// A list of values of a type, with nothing said about which values.
    #[must_use]
    pub const fn list_of(json_type: JsonType) -> Self {
        Self::ListOf {
            json_type,
            enum_values: Vec::new(),
        }
    }
}

/// One field of an object, and everything the provider is told about it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Property {
    /// The name the field is sent under.
    pub name: String,
    /// What the field holds.
    pub value: PropertyValue,
    /// What the field is for, capped where it is written.
    pub description: String,
    /// Whether the field may be null.
    pub nullable: Nullability,
    /// The shortest the text may be.
    pub min_length: Option<usize>,
    /// The longest the text may be.
    pub max_length: Option<usize>,
    /// The smallest the number may be.
    pub minimum: Option<u64>,
    /// The largest the number may be.
    pub maximum: Option<u64>,
    /// The fewest entries the list may carry.
    pub min_items: Option<usize>,
    /// The most entries the list may carry.
    pub max_items: Option<usize>,
}

impl Property {
    /// A field of this name holding this.
    #[must_use]
    pub fn new(name: impl Into<String>, value: PropertyValue) -> Self {
        Self {
            name: name.into(),
            value,
            ..Self::default()
        }
    }

    /// Says what the field is for.
    #[must_use]
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Lets the field be sent as null, saying what that means.
    #[must_use]
    pub fn may_be_null(mut self, description: impl Into<String>) -> Self {
        self.nullable = Nullability::MayBeNull {
            description: description.into(),
        };
        self
    }

    /// Bounds how long the text may be.
    #[must_use]
    pub const fn text_between(mut self, shortest: usize, longest: usize) -> Self {
        self.min_length = Some(shortest);
        self.max_length = Some(longest);
        self
    }

    /// Bounds how large the number may be.
    #[must_use]
    pub const fn between(mut self, smallest: u64, largest: u64) -> Self {
        self.minimum = Some(smallest);
        self.maximum = Some(largest);
        self
    }

    /// Bounds how many entries the list may carry.
    #[must_use]
    pub const fn holding_between(mut self, fewest: usize, most: usize) -> Self {
        self.min_items = Some(fewest);
        self.max_items = Some(most);
        self
    }

    /// Renders the field the way a provider reads it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        if let Nullability::MayBeNull { description } = &self.nullable {
            let concrete = Self {
                nullable: Nullability::NeverNull,
                ..self.clone()
            };
            let mut null_branch = Map::new();
            null_branch.insert("type".to_owned(), Value::from("null"));
            let mut nullable = Map::new();
            nullable.insert(
                "anyOf".to_owned(),
                Value::Array(vec![concrete.to_json(), Value::Object(null_branch)]),
            );
            if !description.is_empty() {
                nullable.insert(
                    "description".to_owned(),
                    Value::from(capped_description(description).as_ref()),
                );
            }
            return Value::Object(nullable);
        }
        if let PropertyValue::Object(schema) = &self.value {
            let mut object = schema.to_json();
            if !self.description.is_empty()
                && let Value::Object(fields) = &mut object
            {
                fields.insert(
                    "description".to_owned(),
                    Value::from(capped_description(&self.description).as_ref()),
                );
            }
            return object;
        }

        let mut field = Map::new();
        field.insert("type".to_owned(), Value::from(self.json_type().as_str()));
        if let PropertyValue::One { enum_values, .. } = &self.value
            && !enum_values.is_empty()
        {
            field.insert(
                "enum".to_owned(),
                Value::Array(enum_values.iter().map(|name| Value::from(name.as_str())).collect()),
            );
        }
        if let Some(shortest) = self.min_length {
            field.insert("minLength".to_owned(), Value::from(shortest));
        }
        if let Some(longest) = self.max_length {
            field.insert("maxLength".to_owned(), Value::from(longest));
        }
        if let Some(smallest) = self.minimum {
            field.insert("minimum".to_owned(), Value::from(smallest));
        }
        if let Some(largest) = self.maximum {
            field.insert("maximum".to_owned(), Value::from(largest));
        }
        if !self.description.is_empty() {
            field.insert(
                "description".to_owned(),
                Value::from(capped_description(&self.description).as_ref()),
            );
        }
        if let Some(fewest) = self.min_items {
            field.insert("minItems".to_owned(), Value::from(fewest));
        }
        if let Some(most) = self.max_items {
            field.insert("maxItems".to_owned(), Value::from(most));
        }
        match &self.value {
            PropertyValue::ListOf { json_type, enum_values } => {
                let mut entry = Map::new();
                entry.insert("type".to_owned(), Value::from(json_type.as_str()));
                if !enum_values.is_empty() {
                    entry.insert(
                        "enum".to_owned(),
                        Value::Array(enum_values.iter().map(|name| Value::from(name.as_str())).collect()),
                    );
                }
                field.insert("items".to_owned(), Value::Object(entry));
            }
            PropertyValue::ListOfObjects(schema) => {
                field.insert("items".to_owned(), schema.to_json());
            }
            PropertyValue::One { .. } | PropertyValue::Object(_) => {}
        }
        Value::Object(field)
    }

    /// The type the field itself is, which is a list whenever it holds entries.
    const fn json_type(&self) -> JsonType {
        match &self.value {
            PropertyValue::One { json_type, .. } => *json_type,
            PropertyValue::ListOf { .. } | PropertyValue::ListOfObjects(_) => JsonType::Array,
            PropertyValue::Object(_) => JsonType::Object,
        }
    }
}

/// Whether `schema` is one required object field whose value is a union.
///
/// The orchestrator asks this before it advertises a tool whose arguments are a single
/// `request` object wrapping alternatives, so it can tell a union schema from an ordinary
/// object.
#[must_use]
pub fn is_single_required_object_union_field(schema: &ObjectSchema, field_name: &str) -> bool {
    let ObjectSchema::Fields(fields) = schema else {
        return false;
    };
    if fields.properties.len() != 1
        || fields.required.len() != 1
        || fields.additional_properties != Some(false)
        || fields.required[0] != field_name
        || fields.properties[0].name != field_name
    {
        return false;
    }
    matches!(
        &fields.properties[0].value,
        PropertyValue::Object(ObjectSchema::OneOf(alternatives)) if !alternatives.is_empty()
    )
}

#[cfg(test)]
mod tests;
