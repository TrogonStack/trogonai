use super::*;

fn refusal(tool: &str, arguments_json: &str) -> ScriptRefusal {
    ScriptRefusal::new(tool, arguments_json)
}

#[test]
fn the_same_fields_with_other_values_are_the_same_refusal() {
    assert_eq!(
        refusal("mcp__docs__get", r#"{"name":"a","limit":1}"#),
        refusal("mcp__docs__get", r#"{"limit":20,"name":"b"}"#)
    );
}

#[test]
fn another_tool_or_another_shape_is_another_refusal() {
    let first = refusal("mcp__docs__get", r#"{"name":"a"}"#);
    assert_ne!(first, refusal("mcp__docs__list", r#"{"name":"a"}"#));
    assert_ne!(first, refusal("mcp__docs__get", r#"{"name":1}"#));
    assert_ne!(first, refusal("mcp__docs__get", r#"{"id":"a"}"#));
    assert_ne!(first, refusal("mcp__docs__get", r#"{"name":"a","id":"b"}"#));
}
