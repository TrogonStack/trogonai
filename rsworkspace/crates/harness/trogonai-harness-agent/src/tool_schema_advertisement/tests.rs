use trogonai_harness_contracts::ToolRisk;
use trogonai_harness_types::ToolName;

use super::*;

fn union_request_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["request"],
        "properties": {
            "request": {
                "oneOf": [
                    { "type": "object", "properties": { "action": { "type": "string" } } },
                    { "type": "object", "properties": { "command": { "type": "string" } } }
                ]
            }
        }
    })
}

fn spec(name: &str, input_schema: Value) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("tool name"),
        description: String::new(),
        input_schema,
        risk: ToolRisk::ReadOnly,
        permission_target: Default::default(),
        permission_category: None,
    }
}

#[test]
fn the_nested_request_union_is_recognised_for_each_tool_name() {
    let advertised = vec![
        spec("shell", union_request_schema()),
        spec("subagent", union_request_schema()),
        spec("read_tool_result", union_request_schema()),
    ];
    assert!(terminal_request_schema_advertised(&advertised));
    assert!(subagent_request_schema_advertised(&advertised));
    assert!(read_tool_result_request_schema_advertised(&advertised));
    assert!(request_union_schema_advertised(&advertised, "shell"));
}

#[test]
fn a_tool_without_the_union_shape_is_not_advertised_as_such() {
    let advertised = vec![spec("shell", serde_json::json!({ "type": "object" }))];
    assert!(!terminal_request_schema_advertised(&advertised));
}

#[test]
fn normalization_waits_until_vision_is_not_required() {
    assert!(terminal_request_normalization_eligible(true, VisionToolMode::Optional));
    assert!(!terminal_request_normalization_eligible(true, VisionToolMode::Required));
    assert!(subagent_request_normalization_eligible(
        true,
        VisionToolMode::Unavailable
    ));
}
