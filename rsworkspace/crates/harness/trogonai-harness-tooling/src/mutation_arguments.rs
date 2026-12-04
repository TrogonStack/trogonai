//! Decoding `write_file` and `edit_file` arguments into the change they ask for.
//!
//! A host tool that a component serves admits a call through this one decode.
//! The refusal sentences are what a model corrects its next call from, so a
//! call is refused in the same words whichever component serves it.

use trogonai_harness_contracts::ToolError;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_workspace::MAX_PATH_BYTES;

mod constants;
pub use constants::MAX_ARGUMENT_CONTENT_BYTES;

/// The change a `write_file` call asks for.
///
/// # Errors
///
/// Returns [`ToolError::InvalidArguments`] when the arguments are not an
/// object, a field is missing or not a string, or a bound is exceeded.
pub fn write_input(arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
    let fields = Fields::of("write_file", arguments)?;
    let path = fields.string("path")?;
    let content = fields.string("content")?;
    // Both limits are checked before the path is resolved, so an absurd call
    // is refused for being absurd rather than for whatever the walk would
    // have hit first.
    within_the_path_limit(&path)?;
    if content.len() > MAX_ARGUMENT_CONTENT_BYTES {
        return Err(ToolError::InvalidArguments(
            "write_file failed: content exceeds the 4 MiB preparation limit".into(),
        ));
    }
    Ok(MutationInput::Write { path, content })
}

/// The change an `edit_file` call asks for.
///
/// # Errors
///
/// Returns [`ToolError::InvalidArguments`] when the arguments are not an
/// object, a field is missing or not a string, or a bound is exceeded.
pub fn edit_input(arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
    let fields = Fields::of("edit_file", arguments)?;
    let path = fields.string("path")?;
    let old_string = fields.string("old_string")?;
    let new_string = fields.string("new_string")?;
    within_the_path_limit(&path)?;
    // The two halves of the replacement are bounded independently: an edit
    // that removes 5 MiB is refused for the text it names, not for the text
    // it would leave behind.
    for (name, value) in [("old_string", &old_string), ("new_string", &new_string)] {
        if value.len() > MAX_ARGUMENT_CONTENT_BYTES {
            return Err(ToolError::InvalidArguments(format!(
                "edit_file failed: {name} exceeds the 4 MiB preparation limit"
            )));
        }
    }
    Ok(MutationInput::Edit {
        path,
        old_string,
        new_string,
    })
}

/// The path message names the preparation step rather than the tool, because
/// every file mutation shares that bound.
fn within_the_path_limit(path: &str) -> Result<(), ToolError> {
    if path.len() > MAX_PATH_BYTES {
        return Err(ToolError::InvalidArguments(
            "file mutation preparation failed: path exceeds the preparation limit".into(),
        ));
    }
    Ok(())
}

struct Fields<'a> {
    tool: &'static str,
    object: &'a serde_json::Map<String, serde_json::Value>,
}

impl<'a> Fields<'a> {
    fn of(tool: &'static str, arguments: &'a serde_json::Value) -> Result<Self, ToolError> {
        let object = arguments
            .as_object()
            .ok_or_else(|| ToolError::InvalidArguments(format!("{tool} arguments must be an object")))?;
        Ok(Self { tool, object })
    }

    fn string(&self, name: &str) -> Result<String, ToolError> {
        let tool = self.tool;
        match self.object.get(name) {
            None => Err(ToolError::InvalidArguments(format!(
                "{tool} requires string field \"{name}\""
            ))),
            Some(serde_json::Value::String(value)) => Ok(value.clone()),
            Some(_) => Err(ToolError::InvalidArguments(format!(
                "{tool} field \"{name}\" must be a string"
            ))),
        }
    }
}

#[cfg(test)]
mod tests;
