use super::*;

#[test]
fn generated_titles_that_restate_a_key_or_sit_beside_a_description_are_dropped() {
    let schema = r#"{"properties":{"recipients":{"description":"Who gets it.","items":{"type":"string"},"title":"Recipients","type":"array"},"cc":{"anyOf":[{"items":{"type":"string"},"type":"array"},{"type":"null"}],"default":null,"title":"Cc"}},"required":["recipients"],"title":"Input schema for `send_email`","type":"object"}"#;

    assert_eq!(
        without_restated_titles(schema),
        r#"{"properties":{"recipients":{"description":"Who gets it.","items":{"type":"string"},"type":"array"},"cc":{"anyOf":[{"items":{"type":"string"},"type":"array"},{"type":"null"}],"default":null}},"required":["recipients"],"type":"object"}"#
    );
}

#[test]
fn a_property_named_title_is_kept() {
    let schema = r#"{"type":"object","properties":{"title":{"type":"string","description":"The event's title."}}}"#;

    assert_eq!(without_restated_titles(schema), schema);
}

#[test]
fn a_title_that_is_the_only_explanation_is_kept() {
    let schema = r#"{"type":"object","properties":{"n":{"type":"integer","title":"Results per page"}}}"#;

    assert_eq!(without_restated_titles(schema), schema);
}

#[test]
fn titles_inside_definitions_and_combinators_are_judged_the_same_way() {
    let schema = r##"{"$defs":{"Address":{"title":"Address","type":"object","properties":{"zip_code":{"title":"Zip Code","type":"string"}}}},"properties":{"home":{"allOf":[{"$ref":"#/$defs/Address"}],"title":"Home"}},"type":"object"}"##;

    assert_eq!(
        without_restated_titles(schema),
        r##"{"$defs":{"Address":{"type":"object","properties":{"zip_code":{"type":"string"}}}},"properties":{"home":{"allOf":[{"$ref":"#/$defs/Address"}]}},"type":"object"}"##
    );
}

#[test]
fn a_schema_without_titles_or_not_json_is_returned_as_written() {
    for schema in [r#"{"type":"object","properties":{}}"#, "not json", "[]"] {
        assert!(matches!(without_restated_titles(schema), Cow::Borrowed(text) if text == schema));
    }
}
