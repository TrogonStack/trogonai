//! Deterministic tool schema advertisement policy and schema shape inspection.

use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::DynamicFunctionTool;
use trogonai_harness_contracts::{ToolRisk, ToolSpec};
use trogonai_harness_images::VisionToolMode;

/// How advertised tool schemas are ordered in outgoing provider requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolSchemaOrder {
    /// Preserve the caller's offered static order and dynamic resolution order.
    #[default]
    OfferedOrder,
    /// Order static tools by name ascending and dynamic tools by name
    /// ascending, keeping static tools before dynamic tools.
    CanonicalName,
    /// Order static tools by risk tier (`ReadOnly`, `Reversible`,
    /// `Irreversible`) then name ascending, and dynamic tools by name ascending.
    RiskThenName,
}

/// How JSON object keys inside advertised tool input schemas are ordered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SchemaKeyOrder {
    /// Preserve existing JSON object key insertion order.
    #[default]
    Preserve,
    /// Recursively sort JSON object keys lexicographically for deterministic
    /// wire serialization and prompt-cache prefix reuse.
    CanonicalLexicographic,
}

/// Bounded policy controlling deterministic tool schema advertisement.
///
/// This policy owns schema ordering, canonical object-key normalization, and an
/// optional narrowing ceiling on dynamic tool advertisements. It cannot add
/// tools, alter risk or permission metadata, or override `ToolChoice::None` and
/// `VisionMode::Required` enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolAdvertisementPolicy {
    order: ToolSchemaOrder,
    schema_keys: SchemaKeyOrder,
    max_dynamic_tools: Option<usize>,
}

impl ToolAdvertisementPolicy {
    /// The default policy: preserves offered order, JSON key order, and all
    /// resolved dynamic tools.
    pub const DEFAULT: Self = Self {
        order: ToolSchemaOrder::OfferedOrder,
        schema_keys: SchemaKeyOrder::Preserve,
        max_dynamic_tools: None,
    };

    /// Changes how static and dynamic tool declarations are ordered.
    #[must_use]
    pub const fn with_order(mut self, order: ToolSchemaOrder) -> Self {
        self.order = order;
        self
    }

    /// Changes how JSON object keys inside tool input schemas are ordered.
    #[must_use]
    pub const fn with_schema_keys(mut self, schema_keys: SchemaKeyOrder) -> Self {
        self.schema_keys = schema_keys;
        self
    }

    /// Sets an optional narrowing ceiling on advertised dynamic tools.
    #[must_use]
    pub const fn with_max_dynamic_tools(mut self, limit: Option<usize>) -> Self {
        self.max_dynamic_tools = limit;
        self
    }

    /// How static and dynamic tool declarations are ordered.
    #[must_use]
    pub const fn order(self) -> ToolSchemaOrder {
        self.order
    }

    /// How JSON object keys inside tool input schemas are ordered.
    #[must_use]
    pub const fn schema_keys(self) -> SchemaKeyOrder {
        self.schema_keys
    }

    /// Optional narrowing ceiling on advertised dynamic tools.
    #[must_use]
    pub const fn max_dynamic_tools(self) -> Option<usize> {
        self.max_dynamic_tools
    }

    /// Applies ordering and schema-key normalization to static tool specs.
    ///
    /// Never removes or adds tools and never modifies risk or permission fields.
    pub fn apply_static_tools(self, tools: &mut [ToolSpec]) {
        match self.order {
            ToolSchemaOrder::OfferedOrder => {}
            ToolSchemaOrder::CanonicalName => {
                tools.sort_by(|lhs, rhs| lhs.name.as_str().cmp(rhs.name.as_str()));
            }
            ToolSchemaOrder::RiskThenName => {
                tools.sort_by(|lhs, rhs| {
                    tool_risk_rank(lhs.risk)
                        .cmp(&tool_risk_rank(rhs.risk))
                        .then_with(|| lhs.name.as_str().cmp(rhs.name.as_str()))
                });
            }
        }
        if self.schema_keys == SchemaKeyOrder::CanonicalLexicographic {
            for tool in tools {
                canonicalize_schema_value(&mut tool.input_schema);
            }
        }
    }

    /// Applies ordering, narrowing cap, and schema-key normalization to dynamic
    /// tool declarations.
    pub fn apply_dynamic_tools(self, dynamic: &mut Vec<DynamicFunctionTool>) {
        match self.order {
            ToolSchemaOrder::OfferedOrder => {}
            ToolSchemaOrder::CanonicalName | ToolSchemaOrder::RiskThenName => {
                dynamic.sort_by(|lhs, rhs| lhs.name.as_str().cmp(rhs.name.as_str()));
            }
        }
        if let Some(limit) = self.max_dynamic_tools {
            dynamic.truncate(limit);
        }
        if self.schema_keys == SchemaKeyOrder::CanonicalLexicographic {
            for tool in dynamic {
                canonicalize_schema_value(&mut tool.input_schema);
            }
        }
    }
}

impl Default for ToolAdvertisementPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

const fn tool_risk_rank(risk: ToolRisk) -> u8 {
    match risk {
        ToolRisk::ReadOnly => 0,
        ToolRisk::Reversible => 1,
        ToolRisk::Irreversible => 2,
    }
}

/// Recursively sorts JSON object keys lexicographically without changing array
/// ordering or scalar values.
pub fn canonicalize_schema_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
            entries.sort_by(|(lhs, _), (rhs, _)| lhs.cmp(rhs));
            let mut sorted = Map::with_capacity(entries.len());
            for (key, mut child) in entries {
                canonicalize_schema_value(&mut child);
                sorted.insert(key, child);
            }
            *map = sorted;
        }
        Value::Array(items) => {
            for item in items {
                canonicalize_schema_value(item);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Whether one advertised tool exposes a required `request` union field.
#[must_use]
pub fn request_union_schema_advertised(advertised: &[ToolSpec], tool_name: &str) -> bool {
    advertised
        .iter()
        .find(|spec| spec.name.as_str() == tool_name)
        .is_some_and(|spec| is_single_required_object_union_field_json(&spec.input_schema, "request"))
}

/// Whether the subagent tool advertises the nested `request` union shape.
#[must_use]
pub fn subagent_request_schema_advertised(advertised: &[ToolSpec]) -> bool {
    request_union_schema_advertised(advertised, "subagent")
}

/// Whether the shell tool advertises the nested `request` union shape.
#[must_use]
pub fn terminal_request_schema_advertised(advertised: &[ToolSpec]) -> bool {
    trogonai_harness_types::command_tool::CommandTool::shell_names()
        .any(|name| request_union_schema_advertised(advertised, name))
}

/// Whether the read-tool-result tool advertises the nested `request` union shape.
#[must_use]
pub fn read_tool_result_request_schema_advertised(advertised: &[ToolSpec]) -> bool {
    request_union_schema_advertised(advertised, "read_tool_result")
}

/// Whether terminal-request normalization may run for the current vision mode.
#[must_use]
pub fn terminal_request_normalization_eligible(
    base_nested_terminal_advertised: bool,
    vision_mode: VisionToolMode,
) -> bool {
    base_nested_terminal_advertised && vision_mode != VisionToolMode::Required
}

/// Whether subagent-request normalization may run for the current vision mode.
#[must_use]
pub fn subagent_request_normalization_eligible(
    base_nested_subagent_advertised: bool,
    vision_mode: VisionToolMode,
) -> bool {
    base_nested_subagent_advertised && vision_mode != VisionToolMode::Required
}

fn is_single_required_object_union_field_json(schema: &Value, field_name: &str) -> bool {
    let Some(object) = schema.as_object() else {
        return false;
    };
    let Some(properties) = object.get("properties").and_then(Value::as_object) else {
        return false;
    };
    if properties.len() != 1 {
        return false;
    }
    let Some(required) = object.get("required").and_then(Value::as_array) else {
        return false;
    };
    if required.len() != 1 || required[0].as_str() != Some(field_name) {
        return false;
    }
    if object.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
        return false;
    }
    let Some(field) = properties.get(field_name) else {
        return false;
    };
    field
        .get("oneOf")
        .and_then(Value::as_array)
        .is_some_and(|alternatives| !alternatives.is_empty())
}

#[cfg(test)]
mod tests;
