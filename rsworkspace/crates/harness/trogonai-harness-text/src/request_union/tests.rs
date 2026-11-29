use super::*;

fn advertised<'a>(name: &'a str, input_schema: &'a Value) -> AdvertisedFunctionSchema<'a> {
    AdvertisedFunctionSchema { name, input_schema }
}

#[test]
fn subagent_request_normalization_follows_effective_attempt_advertisement() {
    let nested = nested_shell_schema();
    let functions = [advertised("subagent", &nested)];
    assert!(subagent_request_schema_advertised(&functions));
    assert!(subagent_request_normalization_eligible(true, false));
    assert!(!subagent_request_normalization_eligible(true, true));
}

#[test]
fn shell_request_normalization_follows_effective_attempt_advertisement() {
    let nested = nested_shell_schema();
    let flat = flat_shell_schema();
    assert!(terminal_request_schema_advertised(&[advertised("shell", &nested)]));
    assert!(!terminal_request_schema_advertised(&[advertised("shell", &flat)]));
    assert!(!terminal_request_schema_advertised(&[]));
    assert!(terminal_request_normalization_eligible(true, false));
    assert!(!terminal_request_normalization_eligible(true, true));
    assert!(!terminal_request_normalization_eligible(false, false));
}

#[test]
fn read_tool_result_advertisement_uses_the_same_union_shape() {
    let nested = nested_shell_schema();
    assert!(read_tool_result_request_schema_advertised(&[advertised(
        "read_tool_result",
        &nested,
    )]));
    assert!(!read_tool_result_request_schema_advertised(&[advertised(
        "read_tool_result",
        &flat_shell_schema(),
    )]));
}

#[test]
fn a_required_object_that_is_not_a_union_is_not_a_union_field() {
    let schema = Value::Object(Map::from_iter([
        ("type".to_owned(), Value::String("object".to_owned())),
        (
            "properties".to_owned(),
            Value::Object(Map::from_iter([(
                "request".to_owned(),
                Value::Object(Map::from_iter([
                    ("type".to_owned(), Value::String("object".to_owned())),
                    (
                        "properties".to_owned(),
                        Value::Object(Map::from_iter([(
                            "path".to_owned(),
                            Value::Object(Map::from_iter([(
                                "type".to_owned(),
                                Value::String("string".to_owned()),
                            )])),
                        )])),
                    ),
                    (
                        "required".to_owned(),
                        Value::Array(vec![Value::String("path".to_owned())]),
                    ),
                ])),
            )])),
        ),
        (
            "required".to_owned(),
            Value::Array(vec![Value::String("request".to_owned())]),
        ),
        ("additionalProperties".to_owned(), Value::Bool(false)),
    ]));
    assert!(!is_single_required_object_union_field(&schema, "request"));
}
