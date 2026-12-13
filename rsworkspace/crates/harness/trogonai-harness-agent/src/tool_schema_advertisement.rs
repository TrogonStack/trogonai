//! Whether advertised tool schemas use the nested `request` union shape.

use serde_json::Value;
use trogonai_harness_contracts::ToolSpec;
use trogonai_harness_images::VisionToolMode;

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
