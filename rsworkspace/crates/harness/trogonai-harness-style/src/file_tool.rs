//! What the `read`, `edit` and `write` tools share: where a path lands, how
//! their arguments are read, and how their schemas are written.

mod constants;

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use trogonai_harness_contracts::{ToolContext, ToolError};
use trogonai_harness_host::FsError;

use constants::PATH_DESCRIPTION;
pub(crate) use constants::PATH_FIELD;

/// Where `path` lands under `root`, or why it may not be used.
///
/// A relative path is taken from `root`. Either kind is resolved by its
/// components alone, without following links, and must stay inside `root`.
pub(crate) fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err(format!("`{PATH_FIELD}` must not be empty"));
    }
    let root = lexical(root);
    let resolved = lexical(&root.join(path));
    if resolved.starts_with(&root) {
        Ok(resolved)
    } else {
        Err(format!("{path} is outside the workspace"))
    }
}

fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
        }
    }
    resolved
}

/// Where the call's `path` lands in its workspace.
pub(crate) fn workspace_path(context: &ToolContext, path: &str) -> Result<PathBuf, ToolError> {
    let root = context
        .primary_root()
        .ok_or_else(|| ToolError::Failed("this call has no workspace root to resolve a path in".to_owned()))?;
    resolve(root, path).map_err(ToolError::InvalidArguments)
}

/// A filesystem failure as the model reads it, naming the path it was given.
pub(crate) fn fs_failure(path: &str, error: &FsError) -> ToolError {
    match error {
        FsError::NotFound(_) => ToolError::Failed(format!("{path} does not exist")),
        FsError::WrongKind(_) => ToolError::Failed(format!("{path} is a directory, not a file")),
        FsError::NotUtf8(_) => ToolError::Failed(format!("{path} is not UTF-8 text")),
        _ => ToolError::Failed(format!("{path}: {error}")),
    }
}

/// The call's arguments as an object, or why they are not one.
pub(crate) fn object<'a>(tool: &str, arguments: &'a Value) -> Result<&'a Map<String, Value>, String> {
    arguments
        .as_object()
        .ok_or_else(|| format!("{tool} arguments must be an object"))
}

/// The string in `field`, which must be present.
pub(crate) fn string(object: &Map<String, Value>, field: &str) -> Result<String, String> {
    match object.get(field) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("`{field}` must be a string")),
        None => Err(format!("`{field}` is required")),
    }
}

/// The path in `path`, which must be present and not blank.
pub(crate) fn path(object: &Map<String, Value>) -> Result<String, String> {
    let path = string(object, PATH_FIELD)?;
    if path.trim().is_empty() {
        return Err(format!("`{PATH_FIELD}` must not be empty"));
    }
    Ok(path)
}

/// The count of lines in `field`, when the call gives one.
pub(crate) fn optional_line_count(object: &Map<String, Value>, field: &str) -> Result<Option<usize>, String> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|count| *count >= 1)
            .and_then(|count| usize::try_from(count).ok())
            .map(Some)
            .ok_or_else(|| format!("`{field}` must be a whole number of at least 1")),
    }
}

/// The schema of a string argument.
pub(crate) fn string_property(description: &str) -> Value {
    let mut property = Map::new();
    property.insert("type".to_owned(), Value::from("string"));
    property.insert("description".to_owned(), Value::from(description));
    Value::Object(property)
}

/// A number with no advertised range or precision.
pub(crate) fn number_property(description: &str) -> Value {
    let mut property = Map::new();
    property.insert("type".to_owned(), Value::from("number"));
    property.insert("description".to_owned(), Value::from(description));
    Value::Object(property)
}

/// The schema of a line count of at least one.
pub(crate) fn line_count_property(description: &str) -> Value {
    let mut property = Map::new();
    property.insert("type".to_owned(), Value::from("integer"));
    property.insert("minimum".to_owned(), Value::from(1));
    property.insert("description".to_owned(), Value::from(description));
    Value::Object(property)
}

/// The schema of the `path` argument every file tool takes.
pub(crate) fn path_property() -> (&'static str, Value) {
    (PATH_FIELD, string_property(PATH_DESCRIPTION))
}

/// An object schema of `properties`, in order, naming the `required` ones
/// and refusing any other.
pub(crate) fn object_schema(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut schema = object_fields(properties, required);
    schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    Value::Object(schema)
}

/// An object schema that leaves the handling of additional keys unspecified.
pub(crate) fn open_object_schema(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    Value::Object(object_fields(properties, required))
}

fn object_fields(properties: Vec<(&str, Value)>, required: &[&str]) -> Map<String, Value> {
    let properties: Map<String, Value> = properties
        .into_iter()
        .map(|(name, property)| (name.to_owned(), property))
        .collect();
    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::from("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert(
        "required".to_owned(),
        Value::Array(required.iter().map(|name| Value::from(*name)).collect()),
    );
    schema
}

#[cfg(test)]
mod tests;
