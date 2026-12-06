use super::*;
use crate::number::preserves_lexemes;

fn expect_validation(schema: &str, instance: &str, expected_valid: bool) {
    let outcome = validate_text(schema, instance, &Limits::default())
        .unwrap_or_else(|error| panic!("{schema} against {instance}: {error}"));
    assert_eq!(
        outcome == Outcome::Valid,
        expected_valid,
        "{schema} against {instance} came to {outcome:?}"
    );
}

fn assess(schema: &str) -> Assessment {
    validate_schema_text(schema, &Limits::default()).unwrap_or_else(|error| panic!("{schema}: {error}"))
}

fn schema_error(schema: &str) -> SchemaError {
    validate_schema_text(schema, &Limits::default()).expect_err("the schema should have been refused")
}

#[test]
fn rejects_invalid_array_keyword_shapes() {
    for schema in [
        r##"{"required":["value","value"]}"##,
        r##"{"dependentRequired":{"value":["other","other"]}}"##,
        r##"{"allOf":[]}"##,
        r##"{"anyOf":[]}"##,
        r##"{"oneOf":[]}"##,
    ] {
        assert_eq!(schema_error(schema), SchemaError::InvalidSchema, "{schema}");
    }
    assert_eq!(assess(r##"{"prefixItems":[]}"##), Assessment::LocallyEvaluable);
}

#[test]
fn validates_core_applicator_and_validation_corpus_cases() {
    let object_schema = r##"{"type":"object","properties":{"count":{"type":"integer","minimum":1}},"required":["count"],"additionalProperties":false}"##;
    expect_validation(object_schema, r##"{"count":2}"##, true);
    expect_validation(object_schema, r##"{"count":0}"##, false);
    expect_validation(r##"{"oneOf":[{"type":"integer"},{"type":"number"}]}"##, "1", false);
    expect_validation(
        r##"{"if":{"properties":{"kind":{"const":"a"}}},"then":{"required":["a"]},"else":{"required":["b"]}}"##,
        r##"{"kind":"a","a":1}"##,
        true,
    );
    expect_validation(
        r##"{"prefixItems":[{"type":"string"}],"items":{"type":"integer"},"contains":{"minimum":5},"minContains":1}"##,
        r##"["x",2,6]"##,
        true,
    );

    for (schema, instance, valid) in [
        ("true", "null", true),
        ("false", "null", false),
        (r##"{"type":["string","null"]}"##, "null", true),
        (r##"{"enum":[1,"x",null]}"##, r##""y""##, false),
        (r##"{"const":{"a":[1,2]}}"##, r##"{"a":[1,2]}"##, true),
        (r##"{"multipleOf":0.25}"##, "1.5", true),
        (r##"{"multipleOf":0.25}"##, "1.6", false),
        (r##"{"minimum":2,"maximum":4}"##, "5", false),
        (r##"{"exclusiveMinimum":2,"exclusiveMaximum":4}"##, "2", false),
        (r##"{"minLength":2,"maxLength":2}"##, r##""éa""##, true),
        (r##"{"pattern":"^\\p{Letter}+$"}"##, r##""π""##, true),
        (r##"{"pattern":"^[a-z]+$"}"##, r##""123""##, false),
        (r##"{"minItems":2,"maxItems":3}"##, "[1]", false),
        (r##"{"uniqueItems":true}"##, r##"[{"a":1},{"a":1.0}]"##, false),
        (
            r##"{"contains":{"type":"integer"},"minContains":2,"maxContains":2}"##,
            r##"[1,2,"x"]"##,
            true,
        ),
        (
            r##"{"prefixItems":[{"type":"string"}],"items":false}"##,
            r##"["x",2]"##,
            false,
        ),
        (r##"{"minProperties":2,"maxProperties":2}"##, r##"{"a":1}"##, false),
        (r##"{"required":["a","b"]}"##, r##"{"a":1}"##, false),
        (r##"{"properties":{"a":{"type":"integer"}}}"##, r##"{"a":"x"}"##, false),
        (
            r##"{"properties":{"a":true},"additionalProperties":false}"##,
            r##"{"a":1,"b":2}"##,
            false,
        ),
        (
            r##"{"patternProperties":{"^x":{"type":"integer"}},"additionalProperties":false}"##,
            r##"{"x-value":1}"##,
            true,
        ),
        (r##"{"propertyNames":{"minLength":2}}"##, r##"{"a":1}"##, false),
        (
            r##"{"dependentRequired":{"card":["billing"]}}"##,
            r##"{"card":1}"##,
            false,
        ),
        (
            r##"{"dependentSchemas":{"card":{"required":["billing"]}}}"##,
            r##"{"card":1,"billing":2}"##,
            true,
        ),
        (r##"{"allOf":[{"type":"integer"},{"minimum":2}]}"##, "1", false),
        (r##"{"anyOf":[{"type":"integer"},{"type":"string"}]}"##, "true", false),
        (r##"{"not":{"type":"integer"}}"##, r##""x""##, true),
        (
            r##"{"allOf":[{"properties":{"known":true}}],"unevaluatedProperties":false}"##,
            r##"{"known":1}"##,
            true,
        ),
        (r##"{"prefixItems":[true],"unevaluatedItems":false}"##, "[1,2]", false),
        (
            r##"{"format":"email","contentEncoding":"base64"}"##,
            r##""not asserted""##,
            true,
        ),
    ] {
        expect_validation(schema, instance, valid);
    }
}

#[test]
fn patterns_use_ecmascript_whitespace_semantics_in_both_dialects() {
    let non_space = r##"{"pattern":"^\\S+$"}"##;
    for instance in [r##"" ""##, r##""﻿""##, r##"" ""##, r##"" ""##, r##"" ""##] {
        expect_validation(non_space, instance, false);
    }
    expect_validation(non_space, r##""plain""##, true);
    expect_validation(
        r##"{"patternProperties":{"^\\s$":{"type":"integer"}},"additionalProperties":false}"##,
        r##"{" ":1}"##,
        true,
    );
    expect_validation(
        r##"{"patternProperties":{"^\\s$":{"type":"integer"}},"additionalProperties":false}"##,
        r##"{" ":"invalid"}"##,
        false,
    );
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","pattern":"^\\S+$"}"##,
        r##"" ""##,
        false,
    );
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","patternProperties":{"^\\s$":{"type":"integer"}},"additionalProperties":false}"##,
        r##"{"﻿":1}"##,
        true,
    );
}

#[test]
fn compares_json_numbers_exactly() {
    expect_validation(r##"{"const":9007199254740992}"##, "9007199254740993", false);
    expect_validation(r##"{"minimum":9007199254740993}"##, "9007199254740992", false);
    expect_validation(r##"{"type":"integer"}"##, "9007199254740993.000", true);
    expect_validation(r##"{"type":"integer"}"##, "1e-1", false);
    expect_validation(r##"{"const":0}"##, "-0.0e999", true);
    expect_validation(r##"{"uniqueItems":true}"##, "[9007199254740992,9007199254740993]", true);
    expect_validation(r##"{"uniqueItems":true}"##, "[0,-0.0]", false);
}

/// A number written with a decimal point or an exponent is only exact as far as
/// the build keeps its digits. A build that does not keep them reads it as the
/// `f64` nearest to it, so the integer-valued float below no longer names the
/// integer beside it.
#[test]
fn a_number_written_past_a_double_is_exact_only_where_the_build_keeps_its_digits() {
    expect_validation(
        r##"{"enum":[9007199254740993]}"##,
        "9.007199254740993e15",
        preserves_lexemes(),
    );
    if !preserves_lexemes() {
        return;
    }
    expect_validation(
        r##"{"multipleOf":0.000000000000000000000000000001}"##,
        "0.123456789012345678901234567890",
        true,
    );
    expect_validation(
        r##"{"multipleOf":0.000000000000000000000000000003}"##,
        "0.123456789012345678901234567890",
        true,
    );
    expect_validation(
        r##"{"multipleOf":0.000000000000000000000000000004}"##,
        "0.123456789012345678901234567890",
        false,
    );
    expect_validation(
        r##"{"const":0.12345678901234567890123456789}"##,
        "12345678901234567890123456789e-29",
        true,
    );
}

#[test]
fn resolves_local_pointer_anchor_and_dynamic_references_without_io() {
    expect_validation(
        r##"{"$defs":{"positive":{"$anchor":"positive","type":"integer","minimum":1}},"properties":{"a":{"$ref":"#/$defs/positive"},"b":{"$ref":"#positive"}}}"##,
        r##"{"a":2,"b":3}"##,
        true,
    );
    expect_validation(
        r##"{"$defs":{"node":{"$dynamicAnchor":"node","type":"object","properties":{"value":{"type":"integer"},"child":{"$dynamicRef":"#node"}}}},"$ref":"#/$defs/node"}"##,
        r##"{"value":1,"child":{"value":2}}"##,
        true,
    );
    let bookend = r##"{"$id":"https://test.example/typical/root","$ref":"list","$defs":{"items":{"$dynamicAnchor":"items","type":"string"},"list":{"$id":"list","type":"array","items":{"$dynamicRef":"#items"},"$defs":{"bookend":{"$dynamicAnchor":"items"}}}}}"##;
    expect_validation(bookend, r##"["foo","bar"]"##, true);
    expect_validation(bookend, r##"["foo",42]"##, false);
    let extended = r##"{"$id":"https://test.example/relative/root","$dynamicAnchor":"meta","properties":{"foo":{"const":"pass"}},"$ref":"extended","$defs":{"extended":{"$id":"extended","$dynamicAnchor":"meta","properties":{"bar":{"$ref":"bar"}}},"bar":{"$id":"bar","properties":{"baz":{"$dynamicRef":"extended#meta"}}}}}"##;
    expect_validation(extended, r##"{"foo":"pass","bar":{"baz":{"foo":"pass"}}}"##, true);
    expect_validation(extended, r##"{"foo":"pass","bar":{"baz":{"foo":"fail"}}}"##, false);
}

#[test]
fn selects_only_declared_supported_dialects() {
    for (schema, dialect) in [
        ("{}", Dialect::Draft202012),
        ("true", Dialect::Draft202012),
        (
            r##"{"$schema":"https://json-schema.org/draft/2020-12/schema"}"##,
            Dialect::Draft202012,
        ),
        (
            r##"{"$schema":"https://json-schema.org/draft/2020-12/schema#"}"##,
            Dialect::Draft202012,
        ),
        (
            r##"{"$schema":"http://json-schema.org/draft-07/schema"}"##,
            Dialect::Draft7,
        ),
        (
            r##"{"$schema":"http://json-schema.org/draft-07/schema#"}"##,
            Dialect::Draft7,
        ),
    ] {
        let parsed: Value = serde_json::from_str(schema).expect("valid JSON");
        assert_eq!(detect_dialect(&parsed), Ok(dialect), "{schema}");
    }
    assert_eq!(
        schema_error(r##"{"$schema":"https://json-schema.org/draft/2019-09/schema"}"##),
        SchemaError::UnsupportedDialect
    );
    assert_eq!(
        schema_error(r##"{"$schema":"https://json-schema.org/draft-07/schema"}"##),
        SchemaError::UnsupportedDialect
    );
    assert_eq!(schema_error(r##"{"$schema":7}"##), SchemaError::InvalidSchema);
}

#[test]
fn draft_7_validates_legacy_applicators_references_and_ref_siblings() {
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"positive":{"type":"integer","minimum":1}},"properties":{"value":{"$ref":"#/definitions/positive"}}}"##,
        r##"{"value":2}"##,
        true,
    );
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","items":[{"type":"integer"},{"type":"string"}],"additionalItems":false}"##,
        r##"[1,"x",true]"##,
        false,
    );
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","dependencies":{"card":["billing"],"billing":{"required":["address"]}}}"##,
        r##"{"card":1,"billing":2,"address":3}"##,
        true,
    );
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"https://example.test/root","definitions":{"number":{"$id":"#number","type":"number"}},"properties":{"value":{"$ref":"#number"}}}"##,
        r##"{"value":1}"##,
        true,
    );
    expect_validation(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"array":{"type":"array"}},"$ref":"#/definitions/array","maxItems":1}"##,
        "[1,2]",
        true,
    );
}

#[test]
fn treats_other_dialect_keywords_as_annotations() {
    for schema in [
        r##"{"definitions":{}}"##,
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","prefixItems":[]}"##,
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","deprecated":true}"##,
    ] {
        assert_eq!(assess(schema), Assessment::LocallyEvaluable, "{schema}");
    }
}

#[test]
fn treats_unknown_keywords_as_annotations() {
    let schema = r##"{"type":"string","futureKeyword":{"type":7}}"##;
    assert_eq!(assess(schema), Assessment::LocallyEvaluable);
    assert_eq!(
        validate_text(schema, "7", &Limits::default()),
        Ok(Outcome::Invalid(Violation::Type))
    );
}

#[test]
fn ignores_vocabulary_support_declarations_in_ordinary_schemas() {
    let schema = r##"{"$vocabulary":{"https://example.test/required":true},"type":"string"}"##;
    assert_eq!(assess(schema), Assessment::LocallyEvaluable);
    assert_eq!(
        validate_text(schema, "7", &Limits::default()),
        Ok(Outcome::Invalid(Violation::Type))
    );
    assert_eq!(schema_error(r##"{"$vocabulary":[]}"##), SchemaError::InvalidSchema);
    assert_eq!(
        schema_error(r##"{"$vocabulary":{"https://example.test/invalid":1}}"##),
        SchemaError::InvalidSchema
    );
}

#[test]
fn rejects_external_references_and_malformed_referenced_schemas() {
    assert_eq!(
        schema_error(r##"{"$ref":"https://example.com/schema"}"##),
        SchemaError::ExternalReference
    );
    assert_eq!(
        schema_error(r##"{"title":"not a schema","$ref":"#/title"}"##),
        SchemaError::InvalidSchema
    );
}

#[test]
fn delegates_provider_patterns_outside_the_local_evaluator() {
    let schema = r##"{"type":"object","properties":{"contact":{"type":"object","properties":{"email":{"type":"string","pattern":"^(?!\\.)(?!.*\\.\\.)[A-Za-z0-9_+.-]+@[A-Za-z0-9.-]+$"}}}}}"##;
    assert_eq!(assess(schema), Assessment::ServerAuthoritative);
    assert_eq!(
        validate_text(
            schema,
            r##"{"contact":{"email":"person@example.com"}}"##,
            &Limits::default()
        ),
        Ok(Outcome::ServerAuthoritative)
    );
}

#[test]
fn delegates_pattern_properties_outside_the_local_evaluator() {
    let schema = r##"{"type":"object","patternProperties":{"^(?!secret$).*":{"type":"string"}}}"##;
    assert_eq!(assess(schema), Assessment::ServerAuthoritative);
    assert_eq!(
        validate_text(schema, r##"{"public":"value"}"##, &Limits::default()),
        Ok(Outcome::ServerAuthoritative)
    );
}

#[test]
fn hard_errors_dominate_delegated_patterns_regardless_of_order() {
    for schema in [
        r##"{"pattern":"(?=a)","minLength":"invalid"}"##,
        r##"{"minLength":"invalid","pattern":"(?=a)"}"##,
        r##"{"patternProperties":{"(?=a)":true},"required":7}"##,
        r##"{"required":7,"patternProperties":{"(?=a)":true}}"##,
        r##"{"properties":{"delegated":{"pattern":"(?=a)"},"malformed":{"required":7}}}"##,
        r##"{"properties":{"malformed":{"required":7},"delegated":{"pattern":"(?=a)"}}}"##,
    ] {
        assert_eq!(schema_error(schema), SchemaError::InvalidSchema, "{schema}");
        assert_eq!(
            validate_text(schema, "{}", &Limits::default()),
            Err(SchemaError::InvalidSchema),
            "{schema}"
        );
    }
    for schema in [
        r##"{"pattern":"(?=a)","$ref":"https://example.test/schema"}"##,
        r##"{"$ref":"https://example.test/schema","pattern":"(?=a)"}"##,
    ] {
        assert_eq!(schema_error(schema), SchemaError::ExternalReference, "{schema}");
        assert_eq!(
            validate_text(schema, "{}", &Limits::default()),
            Err(SchemaError::ExternalReference),
            "{schema}"
        );
    }
    let referenced = r##"{"pattern":"(?=a)","$ref":"#/default","default":{"type":7}}"##;
    assert_eq!(schema_error(referenced), SchemaError::InvalidSchema);
    assert_eq!(
        validate_text(referenced, "{}", &Limits::default()),
        Err(SchemaError::InvalidSchema)
    );
}

#[test]
fn rejects_malformed_schemas_reached_through_annotation_references() {
    for schema in [
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object","default":{"type":7},"$ref":"#/default"}"##,
        r##"{"default":{"type":7},"$ref":"#/default"}"##,
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object","default":{"$ref":"#/examples/0"},"examples":[{"type":7}],"$ref":"#/default"}"##,
        r##"{"default":{"$ref":"#/examples/0"},"examples":[{"type":7}],"$ref":"#/default"}"##,
    ] {
        assert_eq!(schema_error(schema), SchemaError::InvalidSchema, "{schema}");
        assert_eq!(
            validate_text(schema, "{}", &Limits::default()),
            Err(SchemaError::InvalidSchema),
            "{schema}"
        );
    }
}

#[test]
fn publication_preserves_recursive_annotation_references() {
    assess(r##"{"default":{"$ref":"#/default"},"$ref":"#/default"}"##);
    assess(
        r##"{"$schema":"http://json-schema.org/draft-07/schema#","type":"object","default":{"$ref":"#/default"},"$ref":"#/default"}"##,
    );
}

#[test]
fn delegates_pattern_grammar_the_local_evaluator_cannot_classify() {
    for schema in [
        r##"{"pattern":"[\\s-a]"}"##,
        r##"{"pattern":"[\\w-a]"}"##,
        r##"{"pattern":"(a)\\1"}"##,
        r##"{"pattern":"^*"}"##,
        r##"{"pattern":"$+"}"##,
    ] {
        assert_eq!(assess(schema), Assessment::ServerAuthoritative, "{schema}");
    }
    assert_eq!(assess(r##"{"pattern":"[\\s-]"}"##), Assessment::LocallyEvaluable);
    assert_eq!(assess(r##"{"pattern":"(^)?"}"##), Assessment::LocallyEvaluable);
}

#[test]
fn rejects_identifiers_reached_through_annotation_pointers_without_aborting() {
    for schema in [
        r##"{"$ref":"#/default","default":{"$id":"child","type":"string"}}"##,
        r##"{"$dynamicRef":"#/const","const":{"$id":"child","type":"string"}}"##,
        r##"{"$ref":"#/examples/0","examples":[{"$id":"child","type":"string"}]}"##,
        r##"{"$dynamicRef":"#/enum/0","enum":[{"$id":"child","type":"string"}]}"##,
    ] {
        assert_eq!(
            validate_text(schema, r##""value""##, &Limits::default()),
            Err(SchemaError::InvalidSchema),
            "{schema}"
        );
    }
}

#[test]
fn bounds_recursive_references_and_container_work() {
    let four_hops = Limits {
        max_ref_hops: 4,
        ..Limits::default()
    };
    assert_eq!(
        validate_text(
            r##"{"$defs":{"loop":{"$ref":"#/$defs/loop"}},"$ref":"#/$defs/loop"}"##,
            "null",
            &four_hops
        ),
        Err(SchemaError::InstanceLimitExceeded)
    );
    assert_eq!(
        validate_text(
            r##"{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"loop":{"$ref":"#/definitions/loop"}},"$ref":"#/definitions/loop"}"##,
            "null",
            &four_hops
        ),
        Err(SchemaError::InstanceLimitExceeded)
    );
    assert_eq!(
        validate_schema_text(
            r##"{"$defs":{"a":true,"b":true}}"##,
            &Limits {
                max_nodes: 2,
                ..Limits::default()
            }
        ),
        Err(SchemaError::SchemaLimitExceeded)
    );
    assert_eq!(
        schema_error(r##"{"pattern":"a{1025}"}"##),
        SchemaError::SchemaLimitExceeded
    );
    assert_eq!(
        validate_text(r##"{"pattern":"a{1025}"}"##, r##""a""##, &Limits::default()),
        Err(SchemaError::SchemaLimitExceeded)
    );

    let few_pattern_steps = Limits {
        max_pattern_steps: 64,
        ..Limits::default()
    };
    let runtime_pattern = r##"{"pattern":"(a|aa)*b"}"##;
    assert_eq!(
        validate_schema_text(runtime_pattern, &few_pattern_steps),
        Ok(Assessment::LocallyEvaluable)
    );
    assert_eq!(
        validate_text(runtime_pattern, r##""aaaaaaaaaaaaaaaa""##, &few_pattern_steps),
        Err(SchemaError::InstanceLimitExceeded)
    );
    assert_eq!(
        validate_text(
            "true",
            "[[[0]]]",
            &Limits {
                max_depth: 2,
                ..Limits::default()
            }
        ),
        Err(SchemaError::InstanceLimitExceeded)
    );

    let short_repeat = Limits {
        max_pattern_repeat: 2,
        ..Limits::default()
    };
    assert_eq!(
        validate_schema_text(r##"{"pattern":"a{2}"}"##, &short_repeat),
        Ok(Assessment::LocallyEvaluable)
    );
    assert_eq!(
        validate_schema_text(r##"{"pattern":"a{3}"}"##, &short_repeat),
        Err(SchemaError::SchemaLimitExceeded)
    );

    let two_entries = Limits {
        max_container_entries: 2,
        ..Limits::default()
    };
    assert_eq!(
        validate_schema_text(r##"{"required":["a","b"]}"##, &two_entries),
        Ok(Assessment::LocallyEvaluable)
    );
    assert_eq!(
        validate_schema_text(r##"{"required":["a","b","c"]}"##, &two_entries),
        Err(SchemaError::SchemaLimitExceeded)
    );
}

#[test]
fn requires_an_object_root_for_tool_input_schemas() {
    let object: Value = serde_json::from_str(r##"{"type":"object"}"##).expect("valid JSON");
    assert_eq!(require_object_root(&object), Ok(()));
    for schema in ["true", r##"{"type":"string"}"##, "{}"] {
        let parsed: Value = serde_json::from_str(schema).expect("valid JSON");
        assert_eq!(
            require_object_root(&parsed),
            Err(SchemaError::InvalidSchema),
            "{schema}"
        );
    }
}
