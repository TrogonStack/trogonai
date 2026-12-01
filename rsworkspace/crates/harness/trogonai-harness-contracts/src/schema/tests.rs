use serde_json::json;

use super::*;

fn shape(properties: Vec<Property>, required: &[&str]) -> ObjectSchema {
    Fields {
        properties,
        required: required.iter().map(|name| (*name).to_owned()).collect(),
        additional_properties: Some(false),
        ..Fields::default()
    }
    .into()
}

#[test]
fn an_object_property_keeps_its_description() {
    let property =
        Property::new("config", PropertyValue::Object(shape(Vec::new(), &[]))).described("What the config is for.");

    assert_eq!(property.to_json()["description"], "What the config is for.");
}

#[test]
fn a_field_that_may_be_missing_keeps_everything_it_says_when_it_is_not() {
    let schema = shape(
        vec![
            Property::new("choice", PropertyValue::one_of(JsonType::String, ["one", "two"]))
                .described("Concrete choice.")
                .may_be_null("Concrete choice. Set null when unused."),
            Property::new(
                "config",
                PropertyValue::Object(shape(
                    vec![Property::new("kind", PropertyValue::of(JsonType::String))],
                    &["kind"],
                )),
            )
            .may_be_null("Set null when unused."),
        ],
        &["choice", "config"],
    )
    .to_json();

    let choice = &schema["properties"]["choice"];
    assert_eq!(choice["description"], "Concrete choice. Set null when unused.");
    assert_eq!(choice["anyOf"][0]["type"], "string");
    assert_eq!(choice["anyOf"][0]["enum"], json!(["one", "two"]));
    assert_eq!(choice["anyOf"][0]["description"], "Concrete choice.");
    assert_eq!(choice["anyOf"][1], json!({ "type": "null" }));

    let config = &schema["properties"]["config"];
    assert_eq!(config["anyOf"][0]["type"], "object");
    assert_eq!(config["anyOf"][0]["additionalProperties"], false);
    assert_eq!(config["anyOf"][1], json!({ "type": "null" }));
}

#[test]
fn a_field_that_may_be_null_and_says_nothing_about_it_says_nothing() {
    let schema = Property::new("choice", PropertyValue::of(JsonType::String))
        .may_be_null("")
        .to_json();

    assert_eq!(schema.as_object().expect("an object").len(), 1);
    assert_eq!(schema["anyOf"][1], json!({ "type": "null" }));
}

#[test]
fn an_object_inside_an_object_carries_its_own_bounds() {
    let schema = ObjectSchema::Fields(Fields {
        properties: vec![Property::new(
            "create",
            PropertyValue::Object(shape(
                vec![Property::new("name", PropertyValue::of(JsonType::String))],
                &["name"],
            )),
        )],
        additional_properties: Some(false),
        min_properties: Some(1),
        max_properties: Some(1),
        ..Fields::default()
    })
    .to_json();

    assert_eq!(schema["minProperties"], 1);
    assert_eq!(schema["maxProperties"], 1);
    assert_eq!(schema["properties"]["create"]["type"], "object");
    assert_eq!(schema["properties"]["create"]["properties"]["name"]["type"], "string");
    assert_eq!(schema["properties"]["create"]["required"], json!(["name"]));
}

#[test]
fn a_choice_between_shapes_is_the_shapes_and_nothing_else() {
    let schema = ObjectSchema::OneOf(vec![
        shape(
            vec![
                Property::new("action", PropertyValue::one_of(JsonType::String, ["read"])),
                Property::new("path", PropertyValue::of(JsonType::String)),
            ],
            &["action", "path"],
        ),
        shape(
            vec![Property::new(
                "action",
                PropertyValue::one_of(JsonType::String, ["list"]),
            )],
            &["action"],
        ),
    ])
    .to_json();

    let fields = schema.as_object().expect("an object");
    assert_eq!(fields.len(), 1);
    assert!(!fields.contains_key("type"));
    assert!(!fields.contains_key("properties"));
    assert_eq!(schema["oneOf"][0]["properties"]["action"]["enum"], json!(["read"]));
    assert_eq!(schema["oneOf"][1]["properties"]["action"]["enum"], json!(["list"]));
    assert_eq!(schema["oneOf"][0]["additionalProperties"], false);
    assert_eq!(schema["oneOf"][1]["additionalProperties"], false);
}

#[test]
fn a_description_too_long_to_send_says_where_it_was_cut() {
    let oversized = "x".repeat(DESCRIPTION_MAX_BYTES + 20);

    let capped = capped_description(&oversized);

    assert_eq!(capped.len(), DESCRIPTION_MAX_BYTES);
    assert!(capped.ends_with(TRUNCATION_MARKER));
}

#[test]
fn a_description_that_fits_is_sent_as_it_was_written() {
    let text = "Read a file.";

    assert!(matches!(capped_description(text), Cow::Borrowed(kept) if kept == text));
}

#[test]
fn a_description_is_never_cut_through_a_character() {
    let oversized = format!("{}\u{2014}{}", "x".repeat(1008), "y".repeat(64));

    let capped = capped_description(&oversized);

    assert!(capped.ends_with(TRUNCATION_MARKER));
    assert_eq!(capped.len(), DESCRIPTION_MAX_BYTES - 1);
    assert!(!capped.contains('\u{2014}'));
}

fn too_long() -> String {
    "x".repeat(DESCRIPTION_MAX_BYTES + 1)
}

fn was_cut(description: &Value) -> bool {
    description
        .as_str()
        .is_some_and(|text| text.len() == DESCRIPTION_MAX_BYTES && text.ends_with(TRUNCATION_MARKER))
}

#[test]
fn a_schema_with_nothing_over_the_cap_is_lent_back_as_it_was() {
    let schema = json!({
        "type": "object",
        "properties": { "path": { "type": "string", "description": "Where to read." } }
    });

    assert!(matches!(
        capped_schema_descriptions(&schema),
        Cow::Borrowed(kept) if *kept == schema
    ));
}

#[test]
fn an_arguments_description_is_cut_to_what_a_provider_is_sent() {
    let schema = json!({
        "type": "object",
        "properties": {
            "path": { "type": "string", "description": too_long() },
            "limit": { "type": "integer", "description": "How many." }
        },
        "required": ["path"]
    });

    let capped = capped_schema_descriptions(&schema);

    assert!(was_cut(&capped["properties"]["path"]["description"]));
    assert_eq!(capped["properties"]["limit"]["description"], "How many.");
    assert_eq!(capped["required"], json!(["path"]));
}

#[test]
fn a_description_is_cut_however_deep_in_the_schema_it_sits() {
    let schema = json!({
        "type": "object",
        "description": too_long(),
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "anyOf": [
                        { "type": "object", "properties": {
                            "name": { "type": "string", "description": too_long() }
                        } },
                        { "$ref": "#/$defs/other" }
                    ]
                }
            }
        },
        "additionalProperties": { "type": "string", "description": too_long() },
        "$defs": { "other": { "type": "string", "description": too_long() } }
    });

    let capped = capped_schema_descriptions(&schema);

    assert!(was_cut(&capped["description"]));
    assert!(was_cut(
        &capped["properties"]["items"]["items"]["anyOf"][0]["properties"]["name"]["description"]
    ));
    assert!(was_cut(&capped["additionalProperties"]["description"]));
    assert!(was_cut(&capped["$defs"]["other"]["description"]));
}

#[test]
fn an_argument_that_happens_to_be_called_description_is_not_a_description() {
    let schema = json!({
        "type": "object",
        "properties": {
            "description": { "type": "string", "description": too_long() }
        }
    });

    let capped = capped_schema_descriptions(&schema);

    let argument = &capped["properties"]["description"];
    assert_eq!(argument["type"], "string");
    assert!(was_cut(&argument["description"]));
}

#[test]
fn a_value_a_schema_carries_is_never_cut() {
    // Only the property's own description is over the cap by the rules,
    // and it is what makes the schema get copied at all; everything a
    // default, an enum, a constant or an example holds has to survive it.
    let carried = json!({ "description": too_long() });
    let schema = json!({
        "type": "object",
        "properties": {
            "options": {
                "type": "object",
                "description": too_long(),
                "default": carried,
                "const": carried,
                "enum": [carried],
                "examples": [carried]
            }
        }
    });

    let capped = capped_schema_descriptions(&schema);

    let options = &capped["properties"]["options"];
    assert!(was_cut(&options["description"]));
    assert_eq!(options["default"], carried);
    assert_eq!(options["const"], carried);
    assert_eq!(options["enum"], json!([carried]));
    assert_eq!(options["examples"], json!([carried]));
}

#[test]
fn a_long_value_alone_does_not_make_a_schema_get_copied() {
    let schema = json!({
        "type": "object",
        "properties": { "note": { "type": "string", "default": too_long() } }
    });

    assert!(matches!(capped_schema_descriptions(&schema), Cow::Borrowed(_)));
}

#[test]
fn every_shape_a_field_can_have_reaches_the_provider() {
    let schema = ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new("text", PropertyValue::one_of(JsonType::String, ["alpha", "beta"]))
                .described("bounded choice")
                .text_between(1, 8),
            Property::new("count", PropertyValue::of(JsonType::Integer)).between(2, 9),
            Property::new("enabled", PropertyValue::of(JsonType::Boolean)),
            Property::new(
                "config",
                PropertyValue::Object(shape(
                    vec![Property::new("name", PropertyValue::of(JsonType::String))],
                    &["name"],
                )),
            ),
            Property::new(
                "tags",
                PropertyValue::ListOf {
                    json_type: JsonType::String,
                    enum_values: vec!["red".to_owned(), "blue".to_owned()],
                },
            )
            .holding_between(1, 3),
            Property::new(
                "records",
                PropertyValue::ListOfObjects(shape(
                    vec![Property::new("id", PropertyValue::of(JsonType::Integer))],
                    &["id"],
                )),
            ),
        ],
        required: ["text", "count", "enabled", "config", "tags", "records"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        additional_properties: Some(false),
        min_properties: Some(6),
        max_properties: Some(6),
    })
    .to_json();

    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["minProperties"], 6);
    assert_eq!(schema["maxProperties"], 6);
    assert_eq!(schema["required"].as_array().expect("a list").len(), 6);

    let properties = &schema["properties"];
    assert_eq!(
        properties["text"],
        json!({
            "type": "string",
            "enum": ["alpha", "beta"],
            "minLength": 1,
            "maxLength": 8,
            "description": "bounded choice",
        })
    );
    assert_eq!(
        properties["count"],
        json!({ "type": "integer", "minimum": 2, "maximum": 9 })
    );
    assert_eq!(properties["enabled"], json!({ "type": "boolean" }));
    assert_eq!(properties["config"]["type"], "object");
    assert_eq!(
        properties["tags"],
        json!({
            "type": "array",
            "minItems": 1,
            "maxItems": 3,
            "items": { "type": "string", "enum": ["red", "blue"] },
        })
    );
    assert_eq!(properties["records"]["items"]["properties"]["id"]["type"], "integer");
}

#[test]
fn a_single_required_union_field_is_recognised_as_such() {
    let union = ObjectSchema::OneOf(vec![
        shape(
            vec![
                Property::new("action", PropertyValue::one_of(JsonType::String, ["read"])),
                Property::new("path", PropertyValue::of(JsonType::String)),
            ],
            &["action", "path"],
        ),
        shape(
            vec![Property::new(
                "action",
                PropertyValue::one_of(JsonType::String, ["list"]),
            )],
            &["action"],
        ),
    ]);
    let schema = shape(
        vec![Property::new("request", PropertyValue::Object(union))],
        &["request"],
    );
    assert!(is_single_required_object_union_field(&schema, "request"));
}

#[test]
fn a_required_object_that_is_not_a_union_is_not_a_union_field() {
    let schema = shape(
        vec![Property::new(
            "request",
            PropertyValue::Object(shape(
                vec![Property::new("path", PropertyValue::of(JsonType::String))],
                &["path"],
            )),
        )],
        &["request"],
    );
    assert!(!is_single_required_object_union_field(&schema, "request"));
}

#[test]
fn a_union_field_must_be_the_only_required_property() {
    let union = ObjectSchema::OneOf(vec![shape(
        vec![Property::new("action", PropertyValue::of(JsonType::String))],
        &["action"],
    )]);
    let schema = ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new("request", PropertyValue::Object(union)),
            Property::new("extra", PropertyValue::of(JsonType::String)),
        ],
        required: vec!["request".to_owned(), "extra".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    });
    assert!(!is_single_required_object_union_field(&schema, "request"));
}

#[test]
fn the_fields_are_written_in_the_order_a_reader_of_the_contract_would_expect() {
    let schema = ObjectSchema::Fields(Fields {
        properties: vec![Property::new("path", PropertyValue::of(JsonType::String))],
        required: vec!["path".to_owned()],
        additional_properties: Some(false),
        min_properties: Some(1),
        max_properties: Some(1),
    })
    .to_json();

    assert_eq!(
        schema.to_string(),
        "{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"}},\
             \"additionalProperties\":false,\"minProperties\":1,\"maxProperties\":1,\
             \"required\":[\"path\"]}"
    );
}
