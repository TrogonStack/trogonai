//! How a Pi `edit` call is advertised and decoded.

use serde_json::{Map, Value};

use crate::file_tool::{PATH_FIELD, object, open_object_schema, path, path_property, string_property};

use super::EDIT_TOOL_NAME;
use super::apply::EditReplacement;
use super::constants::{
    PI_EDITS_DESCRIPTION, PI_EDITS_FIELD, PI_NEW_TEXT_DESCRIPTION, PI_NEW_TEXT_FIELD, PI_OLD_TEXT_DESCRIPTION,
    PI_OLD_TEXT_FIELD,
};

/// The schema Pi advertises: a path and a list of replacements.
pub(super) fn pi_schema() -> Value {
    open_object_schema(
        vec![
            path_property(),
            (
                PI_EDITS_FIELD,
                Value::Object({
                    let mut property = Map::new();
                    property.insert("type".to_owned(), Value::from("array"));
                    property.insert("description".to_owned(), Value::from(PI_EDITS_DESCRIPTION));
                    property.insert("items".to_owned(), edit_item_schema());
                    property
                }),
            ),
        ],
        &[PATH_FIELD, PI_EDITS_FIELD],
    )
}

fn edit_item_schema() -> Value {
    open_object_schema(
        vec![
            (PI_OLD_TEXT_FIELD, string_property(PI_OLD_TEXT_DESCRIPTION)),
            (PI_NEW_TEXT_FIELD, string_property(PI_NEW_TEXT_DESCRIPTION)),
        ],
        &[PI_OLD_TEXT_FIELD, PI_NEW_TEXT_FIELD],
    )
}

/// Reads a Pi call's path and replacements, repairing shapes models often send.
pub(super) fn decode_pi(arguments: &Value) -> Result<(String, Vec<EditReplacement>), String> {
    let prepared = prepare_pi_arguments(arguments);
    let object = object(EDIT_TOOL_NAME, &prepared)?;
    let path = path(object)?;
    let edits = match object.get(PI_EDITS_FIELD) {
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| decode_replacement(index, item))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(format!("`{PI_EDITS_FIELD}` must be an array")),
        None => return Err(format!("`{PI_EDITS_FIELD}` is required")),
    };
    if edits.is_empty() {
        return Err(format!("`{PI_EDITS_FIELD}` must contain at least one replacement"));
    }
    Ok((path, edits))
}

fn decode_replacement(index: usize, item: &Value) -> Result<EditReplacement, String> {
    let object = item
        .as_object()
        .ok_or_else(|| format!("`{PI_EDITS_FIELD}[{index}]` must be an object"))?;
    Ok(EditReplacement {
        old_text: string_field(object, PI_OLD_TEXT_FIELD, &format!("{PI_EDITS_FIELD}[{index}]"))?,
        new_text: string_field(object, PI_NEW_TEXT_FIELD, &format!("{PI_EDITS_FIELD}[{index}]"))?,
    })
}

fn string_field(object: &Map<String, Value>, field: &str, owner: &str) -> Result<String, String> {
    match object.get(field) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("`{owner}.{field}` must be a string")),
        None => Err(format!("`{owner}.{field}` is required")),
    }
}

fn is_single_edit(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object.get(PI_OLD_TEXT_FIELD).is_some_and(Value::is_string)
            && object.get(PI_NEW_TEXT_FIELD).is_some_and(Value::is_string)
    })
}

fn prepare_pi_arguments(arguments: &Value) -> Value {
    let Some(object) = arguments.as_object() else {
        return arguments.clone();
    };
    let mut prepared = object.clone();
    repair_array(&mut prepared);
    append_legacy(&mut prepared);
    Value::Object(prepared)
}

// The array repair mutates the assistant call in Pi. Legacy fields are
// converted on a separate execution copy and survive in the conversation.
pub(super) fn replay_pi(arguments: &str) -> Option<String> {
    let mut fields = serde_json::from_str::<Map<String, Value>>(arguments).ok()?;
    if !matches!(fields.get(PI_EDITS_FIELD)?, Value::String(_) | Value::Object(_)) {
        return None;
    }
    repair_array(&mut fields);
    fields.get(PI_EDITS_FIELD)?.as_array()?;
    serde_json::to_string(&fields).ok()
}

fn repair_array(prepared: &mut Map<String, Value>) {
    match prepared.get(PI_EDITS_FIELD) {
        Some(Value::String(text)) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                if parsed.is_array() {
                    prepared.insert(PI_EDITS_FIELD.to_owned(), parsed);
                } else if is_single_edit(&parsed) {
                    prepared.insert(PI_EDITS_FIELD.to_owned(), Value::Array(vec![parsed]));
                }
            }
        }
        Some(value) if is_single_edit(value) => {
            prepared.insert(PI_EDITS_FIELD.to_owned(), Value::Array(vec![value.clone()]));
        }
        _ => {}
    }
}

fn append_legacy(prepared: &mut Map<String, Value>) {
    let legacy_old = prepared.get(PI_OLD_TEXT_FIELD).and_then(Value::as_str);
    let legacy_new = prepared.get(PI_NEW_TEXT_FIELD).and_then(Value::as_str);
    if let (Some(old_text), Some(new_text)) = (legacy_old, legacy_new) {
        let mut edits = match prepared.get(PI_EDITS_FIELD) {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        let mut replacement = Map::new();
        replacement.insert(PI_OLD_TEXT_FIELD.to_owned(), Value::from(old_text));
        replacement.insert(PI_NEW_TEXT_FIELD.to_owned(), Value::from(new_text));
        edits.push(Value::Object(replacement));
        prepared.insert(PI_EDITS_FIELD.to_owned(), Value::Array(edits));
        prepared.remove(PI_OLD_TEXT_FIELD);
        prepared.remove(PI_NEW_TEXT_FIELD);
    }
}
