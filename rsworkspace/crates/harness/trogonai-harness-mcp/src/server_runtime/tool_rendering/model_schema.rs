//! A tool's input schema as the model is shown it.
//!
//! Schema generators label every schema with a `title` that only restates
//! something already there: the root is titled after the tool, and each
//! property after its own key ("recipients" becomes "Recipients"). The model
//! pays for those labels on every request and learns nothing from them, so
//! they are left out of what it is shown. A title is kept wherever it may be
//! the only text saying what a value is for: under a key it does not merely
//! restate, on a schema with no description of its own.
//!
//! Only the copy the model reads changes. The catalog keeps the schema as the
//! server wrote it, so identity, digests and argument checks see the
//! original.

use std::borrow::Cow;

use serde_json::{Map, Value};

use crate::schema_resolver::{Dialect, keyword_contains_schema_map, keyword_contains_schemas};

/// The schema to show the model, with titles that only restate dropped.
///
/// Returns the input unchanged when it is not a JSON object or no title was
/// dropped.
pub(crate) fn without_restated_titles(schema_json: &str) -> Cow<'_, str> {
    let Ok(mut schema) = serde_json::from_str::<Value>(schema_json) else {
        return Cow::Borrowed(schema_json);
    };
    let Value::Object(root) = &mut schema else {
        return Cow::Borrowed(schema_json);
    };
    let dropped = root.shift_remove("title").is_some() | strip_children(root);
    if !dropped {
        return Cow::Borrowed(schema_json);
    }
    serde_json::to_string(&schema).map_or(Cow::Borrowed(schema_json), Cow::Owned)
}

/// Strips restated titles from every subschema one schema holds; true if any
/// went. Both dialects' keywords are followed, since dropping a title can
/// never change what a schema accepts.
fn strip_children(schema: &mut Map<String, Value>) -> bool {
    let mut dropped = false;
    for (keyword, value) in schema.iter_mut() {
        let holds = |dialect| keyword_contains_schemas(dialect, keyword);
        if !holds(Dialect::Draft202012) && !holds(Dialect::Draft7) {
            continue;
        }
        let named = keyword_contains_schema_map(Dialect::Draft202012, keyword)
            || keyword_contains_schema_map(Dialect::Draft7, keyword);
        dropped |= match value {
            Value::Object(children) if named => children
                .iter_mut()
                .fold(false, |dropped, (key, child)| strip_schema(child, Some(key)) | dropped),
            Value::Array(children) => children
                .iter_mut()
                .fold(false, |dropped, child| strip_schema(child, None) | dropped),
            child => strip_schema(child, None),
        };
    }
    dropped
}

/// Strips one subschema's own title when it restates, then its children's.
fn strip_schema(schema: &mut Value, key: Option<&str>) -> bool {
    let Value::Object(object) = schema else {
        return false;
    };
    let restates = match object.get("title") {
        Some(Value::String(title)) => {
            object.contains_key("description") || key.is_some_and(|key| same_words(title, key))
        }
        _ => false,
    };
    if restates {
        object.shift_remove("title");
    }
    strip_children(object) | restates
}

/// Whether two labels spell the same words, ignoring case and separators.
fn same_words(left: &str, right: &str) -> bool {
    letters(left).eq(letters(right))
}

/// A label's letters and digits, lowercased.
fn letters(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
}

#[cfg(test)]
mod tests;
