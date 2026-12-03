use std::collections::BTreeSet;

use serde_json::Value;

const MAX_BYTES: usize = 32_768;
const MAX_NODES: usize = 512;
const MAX_SUBSCHEMAS: usize = 64;
const MAX_DEPTH: usize = 16;

const TYPES: &[&str] = &["object", "array", "string", "number", "integer", "boolean", "null"];
const FORMATS: &[&str] = &[
    "date-time",
    "date",
    "time",
    "email",
    "uri",
    "uuid",
    "hostname",
    "ipv4",
    "ipv6",
];

#[derive(Clone, Copy)]
enum Place {
    Schema,
    Properties,
    Data,
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    subschemas: usize,
}

pub(super) fn valid(schema: &Value) -> bool {
    schema.get("type").and_then(Value::as_str) == Some("object")
        && Budget::default().visit(schema, 0, Place::Schema)
        && serde_json::to_vec(schema).is_ok_and(|json| json.len() <= MAX_BYTES)
}

impl Budget {
    fn visit(&mut self, value: &Value, depth: usize, place: Place) -> bool {
        self.nodes += 1;
        if depth > MAX_DEPTH || self.nodes > MAX_NODES {
            return false;
        }
        match value {
            Value::String(text) => keepable(text),
            Value::Array(items) => items.iter().all(|item| self.visit(item, depth + 1, place)),
            Value::Object(fields) => {
                if matches!(place, Place::Schema) {
                    self.subschemas += 1;
                    if self.subschemas > MAX_SUBSCHEMAS {
                        return false;
                    }
                }
                fields.iter().all(|(key, child)| {
                    let child_place = match place {
                        Place::Schema => keyword(key, child),
                        Place::Properties if is_subschema(child) => Some(Place::Schema),
                        Place::Properties => None,
                        Place::Data => Some(Place::Data),
                    };
                    keepable(key) && child_place.is_some_and(|place| self.visit(child, depth + 1, place))
                })
            }
            _ => true,
        }
    }
}

fn keepable(text: &str) -> bool {
    text.len() <= MAX_BYTES && !text.contains('\0')
}

fn is_subschema(value: &Value) -> bool {
    value.is_object() || value.is_boolean()
}

fn keyword(name: &str, value: &Value) -> Option<Place> {
    let is_type = |name: &str| TYPES.contains(&name);
    let data = match name {
        "$schema" | "title" | "description" => value.is_string(),
        "type" => {
            value.as_str().is_some_and(is_type)
                || value
                    .as_array()
                    .is_some_and(|items| !items.is_empty() && unique_strings(items, is_type))
        }
        "properties" => return value.is_object().then_some(Place::Properties),
        "required" => value.as_array().is_some_and(|items| unique_strings(items, |_| true)),
        "additionalProperties" | "items" | "not" => {
            return is_subschema(value).then_some(Place::Schema);
        }
        "oneOf" | "anyOf" | "allOf" => {
            return value
                .as_array()
                .is_some_and(|items| !items.is_empty() && items.len() <= MAX_NODES && items.iter().all(is_subschema))
                .then_some(Place::Schema);
        }
        "minItems" | "maxItems" | "minLength" | "maxLength" => value
            .as_f64()
            .is_some_and(|n| n.is_finite() && n >= 0.0 && n.fract() == 0.0),
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => value.as_f64().is_some_and(f64::is_finite),
        "multipleOf" => value.as_f64().is_some_and(|n| n.is_finite() && n > 0.0),
        "enum" => value.as_array().is_some_and(|items| !items.is_empty()),
        "const" => true,
        "format" => value.as_str().is_some_and(|format| FORMATS.contains(&format)),
        _ => false,
    };
    data.then_some(Place::Data)
}

fn unique_strings(items: &[Value], accepts: impl Fn(&str) -> bool) -> bool {
    let mut seen = BTreeSet::new();
    items.len() <= MAX_NODES
        && items
            .iter()
            .all(|item| item.as_str().is_some_and(|text| accepts(text) && seen.insert(text)))
}

pub(super) fn equivalent(left: &Value, right: &Value) -> bool {
    match (left, right) {
        // JSON numbers have one number representation in the Vercel protocol.
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| equivalent(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| equivalent(value, other)))
        }
        _ => left == right,
    }
}
