use super::*;

fn arguments(json: &str) -> ToolArguments {
    ToolArguments::parse(json).expect("the fixture is an object")
}

#[test]
fn a_call_that_named_nothing_is_not_a_call_a_tool_can_read() {
    assert_eq!(ToolArguments::parse("[]"), Err(InvalidToolArgumentsError));
    assert_eq!(ToolArguments::parse("\"path\""), Err(InvalidToolArgumentsError));
    assert_eq!(ToolArguments::parse("not-json"), Err(InvalidToolArgumentsError));
}

#[test]
fn a_value_the_call_had_to_give_is_missing_when_it_was_written_as_something_else() {
    let args = arguments(r#"{"path":"src/main.zig","count":3}"#);

    assert_eq!(args.required_string("path"), Ok("src/main.zig"));
    assert_eq!(args.required_string("missing"), Err(InvalidToolArgumentsError));
    assert_eq!(args.required_string("count"), Err(InvalidToolArgumentsError));
}

#[test]
fn a_value_written_as_the_wrong_kind_reads_the_same_as_one_never_written() {
    let args = arguments(r#"{"name":"trogonai","enabled":true,"count":3,"other":1.25}"#);

    assert_eq!(args.optional_string("name"), Some("trogonai"));
    assert_eq!(args.optional_string("missing"), None);
    assert_eq!(args.optional_string("enabled"), None);

    assert_eq!(args.optional_bool("enabled"), Some(true));
    assert_eq!(args.optional_bool("missing"), None);
    assert_eq!(args.optional_bool("name"), None);

    assert_eq!(args.optional_integer("count"), Some(3));
    assert_eq!(args.optional_integer("missing"), None);
    assert_eq!(args.optional_integer("other"), None);
}

#[test]
fn the_values_are_kept_for_a_caller_that_wants_the_whole_object() {
    let args = arguments(r#"{"path":"src/main.zig"}"#);

    assert_eq!(args.fields().len(), 1);
    assert_eq!(args.fields().get("path").and_then(Value::as_str), Some("src/main.zig"));
}

#[test]
fn composite_object_normalization_preserves_objects_and_decodes_json_strings() {
    let mut object = serde_json::from_value::<Value>(serde_json::json!({
        "kind": "executable",
        "path": "/bin/bash"
    }))
    .expect("object");
    let args = ToolArguments::default();
    args.normalize_composite_object_value(&mut object)
        .expect("object stays object");
    assert_eq!(object.get("path").and_then(Value::as_str), Some("/bin/bash"));

    let mut encoded = Value::String("{\"kind\":\"executable\",\"path\":\"/bin/zsh\"}".to_owned());
    args.normalize_composite_object_value(&mut encoded)
        .expect("string decodes");
    assert_eq!(encoded.get("path").and_then(Value::as_str), Some("/bin/zsh"));

    let mut invalid = Value::String("[]".to_owned());
    assert_eq!(
        args.normalize_composite_object_value(&mut invalid),
        Err(InvalidToolArgumentsError)
    );
}

#[test]
fn textual_null_placeholders_read_as_absent() {
    let args = arguments(r#"{"cwd":"null","profile":" NULL ","shell":null,"command":"echo null","dir":"nullify"}"#);

    assert_eq!(args.nullable_placeholder_string("cwd"), None);
    assert_eq!(args.nullable_placeholder_string("profile"), None);
    assert_eq!(args.nullable_placeholder_string("shell"), None);
    assert_eq!(args.nullable_placeholder_string("missing"), None);
    assert_eq!(args.nullable_placeholder_string("command"), Some("echo null"));
    assert_eq!(args.nullable_placeholder_string("dir"), Some("nullify"));
    assert_eq!(args.optional_string("cwd"), Some("null"));
}
