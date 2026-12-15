//! A composition can supply its own descriptions without replacing the tool.

use trogonai_harness_contracts::ToolSpec;

/// Wording for a single tool. Parameter paths are JSON pointers to schemas,
/// for example `/properties/edits/items/properties/oldText`. Only existing
/// description strings can change. Unrecognized paths leave the schema alone.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolWording<'a> {
    /// The function description, or the tool's own wording when absent.
    pub description: Option<&'a str>,
    /// Pairs of parameter schema pointers and their descriptions.
    pub parameters: &'a [(&'a str, &'a str)],
}

impl ToolWording<'_> {
    pub(crate) fn apply(&self, spec: &mut ToolSpec) {
        if let Some(description) = self.description {
            description.clone_into(&mut spec.description);
        }
        for &(pointer, text) in self.parameters {
            if let Some(serde_json::Value::String(slot)) = spec
                .input_schema
                .pointer_mut(pointer)
                .and_then(|schema| schema.get_mut("description"))
            {
                text.clone_into(slot);
            }
        }
    }
}

#[cfg(test)]
mod tests;
