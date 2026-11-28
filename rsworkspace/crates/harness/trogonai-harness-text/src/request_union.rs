//! Whether a tool advertises nested `request` arguments and when normalization may run.

#[cfg(test)]
use serde_json::Map;
use serde_json::Value;

/// One function the provider was told about, by name and input schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdvertisedFunctionSchema<'a> {
    /// The name the model sees on the tool.
    pub name: &'a str,
    /// The JSON Schema object describing the tool's arguments.
    pub input_schema: &'a Value,
}

/// `trogonai-harness-contracts` carries the typed form; here the question is asked over the
/// rendered schema so this crate stays acyclic.
#[must_use]
pub fn is_single_required_object_union_field(schema: &Value, field_name: &str) -> bool {
    let Value::Object(object) = schema else {
        return false;
    };
    let Some(Value::Object(properties)) = object.get("properties") else {
        return false;
    };
    if properties.len() != 1 {
        return false;
    }
    let Some(Value::Array(required)) = object.get("required") else {
        return false;
    };
    if required.len() != 1 {
        return false;
    }
    if object.get("additionalProperties") != Some(&Value::Bool(false)) {
        return false;
    }
    let Some(Value::String(required_name)) = required.first() else {
        return false;
    };
    if required_name != field_name {
        return false;
    }
    let Some((property_name, property_schema)) = properties.iter().next() else {
        return false;
    };
    if property_name != field_name {
        return false;
    }
    union_alternatives(property_schema).is_some_and(|alternatives| !alternatives.is_empty())
}

fn union_alternatives(schema: &Value) -> Option<&Vec<Value>> {
    let Value::Object(object) = schema else {
        return None;
    };
    match object.get("oneOf") {
        Some(Value::Array(alternatives)) => Some(alternatives),
        _ => None,
    }
}

/// Whether a schema advertises the requested union action.
#[must_use]
pub fn request_union_schema_advertised(advertised_functions: &[AdvertisedFunctionSchema<'_>], tool_name: &str) -> bool {
    advertised_functions.iter().any(|function| {
        function.name == tool_name && is_single_required_object_union_field(function.input_schema, "request")
    })
}

/// Whether a schema advertises subagent requests.
#[must_use]
pub fn subagent_request_schema_advertised(advertised_functions: &[AdvertisedFunctionSchema<'_>]) -> bool {
    request_union_schema_advertised(advertised_functions, "subagent")
}

/// Whether a schema advertises terminal requests.
#[must_use]
pub fn terminal_request_schema_advertised(advertised_functions: &[AdvertisedFunctionSchema<'_>]) -> bool {
    request_union_schema_advertised(advertised_functions, "shell")
}

/// Whether a schema advertises reading retained tool results.
#[must_use]
pub fn read_tool_result_request_schema_advertised(advertised_functions: &[AdvertisedFunctionSchema<'_>]) -> bool {
    request_union_schema_advertised(advertised_functions, "read_tool_result")
}

/// Whether terminal request arguments can be normalized under the vision policy.
#[must_use]
pub fn terminal_request_normalization_eligible(base_nested_terminal_advertised: bool, vision_required: bool) -> bool {
    base_nested_terminal_advertised && !vision_required
}

/// Whether subagent request arguments can be normalized under the vision policy.
#[must_use]
pub fn subagent_request_normalization_eligible(base_nested_subagent_advertised: bool, vision_required: bool) -> bool {
    base_nested_subagent_advertised && !vision_required
}

#[cfg(test)]
fn nested_shell_schema() -> Value {
    Value::Object(Map::from_iter([
        ("type".to_owned(), Value::String("object".to_owned())),
        (
            "properties".to_owned(),
            Value::Object(Map::from_iter([(
                "request".to_owned(),
                Value::Object(Map::from_iter([(
                    "oneOf".to_owned(),
                    Value::Array(vec![Value::Object(Map::new())]),
                )])),
            )])),
        ),
        (
            "required".to_owned(),
            Value::Array(vec![Value::String("request".to_owned())]),
        ),
        ("additionalProperties".to_owned(), Value::Bool(false)),
    ]))
}

#[cfg(test)]
fn flat_shell_schema() -> Value {
    Value::Object(Map::from_iter([(
        "type".to_owned(),
        Value::String("object".to_owned()),
    )]))
}

#[cfg(test)]
mod tests {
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
}
