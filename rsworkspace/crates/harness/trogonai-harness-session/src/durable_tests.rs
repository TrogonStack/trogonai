use super::*;

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("well-formed json")
}

#[test]
fn text_is_stored_as_the_text_it_is() {
    let stored = DurableBytes::from("hello \"world\"\n");
    assert_eq!(stored.to_json(), json(r#""hello \"world\"\n""#));
    assert_eq!(DurableBytes::from_json(&stored.to_json()), Ok(stored));
}

#[test]
fn bytes_that_are_not_text_survive_being_stored() {
    let stored = DurableBytes::new(vec![0x00, 0xff, 0xfe, 0x41]);
    assert_eq!(stored.to_json(), json(r#"{"encoding":"base64","data":"AP/+QQ=="}"#));
    assert_eq!(DurableBytes::from_json(&stored.to_json()), Ok(stored));
}

#[test]
fn bytes_that_could_have_been_stored_as_text_are_refused_in_the_other_form() {
    let text_as_base64 = json(r#"{"encoding":"base64","data":"aGk="}"#);
    assert_eq!(
        DurableBytes::from_json(&text_as_base64),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn an_encoding_written_more_than_one_way_is_not_read_as_either() {
    let non_canonical = json(r#"{"encoding":"base64","data":"AP/+QR=="}"#);
    assert_eq!(
        DurableBytes::from_json(&non_canonical),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn an_object_that_is_not_the_stored_form_is_refused() {
    for raw in [
        r#"{"encoding":"base64"}"#,
        r#"{"encoding":"base64","data":"AP8=","extra":1}"#,
        r#"{"data":"AP8=","encoding":"base64"}"#,
        r#"{"encoding":"hex","data":"00ff"}"#,
        r#"{"encoding":"base64","data":7}"#,
        r#"{"encoding":1,"data":"AP8="}"#,
        "7",
        "null",
        "[]",
    ] {
        assert_eq!(
            DurableBytes::from_json(&json(raw)),
            Err(SessionFormatError::Malformed),
            "{raw}"
        );
    }
}

#[test]
fn stored_bytes_that_were_allowed_to_be_absent_read_back_as_absent() {
    assert_eq!(DurableBytes::optional_from_json(&Value::Null), Ok(None));
    assert_eq!(
        DurableBytes::optional_from_json(&json(r#""hi""#)),
        Ok(Some(DurableBytes::from("hi")))
    );
    assert_eq!(
        DurableBytes::optional_from_json(&json("7")),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_required_field_that_is_not_there_is_not_read_as_empty() {
    let object = json(r#"{"text":"hi"}"#);
    let object = require_object(&object).expect("an object");
    assert_eq!(
        DurableBytes::required_from_object(object, "text"),
        Ok(DurableBytes::from("hi"))
    );
    assert_eq!(
        DurableBytes::required_from_object(object, "missing"),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_run_of_stored_bytes_reads_back_in_order() {
    assert_eq!(
        DurableBytes::array_from_json(&json(r#"["a","b"]"#)),
        Ok(vec![DurableBytes::from("a"), DurableBytes::from("b")])
    );
    assert_eq!(DurableBytes::array_from_json(&json("[]")), Ok(Vec::new()));
    assert_eq!(
        DurableBytes::array_from_json(&json(r#"["a",7]"#)),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(
        DurableBytes::array_from_json(&json(r#""a""#)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn an_object_holding_anything_but_the_keys_it_claims_is_refused() {
    let keys = ["a", "b"];
    assert!(exact_object(&json(r#"{"a":1,"b":2}"#), &keys).is_ok());
    assert!(exact_object(&json(r#"{"b":2,"a":1}"#), &keys).is_ok());
    assert_eq!(
        exact_object(&json(r#"{"a":1}"#), &keys),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(
        exact_object(&json(r#"{"a":1,"b":2,"c":3}"#), &keys),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(
        exact_object(&json(r#"{"a":1,"c":2}"#), &keys),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(exact_object(&json("[]"), &keys), Err(SessionFormatError::Malformed));
}

#[test]
fn a_workspace_root_that_bounds_nothing_is_refused() {
    assert!(validate_workspace_root("/work/repo").is_ok());
    assert_eq!(validate_workspace_root(""), Err(SessionFormatError::Malformed));
    assert_eq!(validate_workspace_root("work/repo"), Err(SessionFormatError::Malformed));
    assert_eq!(
        validate_workspace_root(&"/".repeat(MAX_PATH_BYTES + 1)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_model_name_that_would_not_survive_being_shown_is_refused() {
    assert!(validate_model("anthropic/claude-opus-4").is_ok());
    for raw in ["", " model", "model ", "mo\ndel", "mo\u{7f}del"] {
        assert_eq!(validate_model(raw), Err(SessionFormatError::Malformed), "{raw:?}");
    }
    assert_eq!(
        validate_model(&"m".repeat(MAX_MODEL_BYTES + 1)),
        Err(SessionFormatError::Malformed)
    );
}

#[test]
fn a_language_tag_is_read_back_only_as_the_tag_that_was_stored() {
    assert_eq!(
        parse_conversation_language("es").map(|tag| tag.as_str().to_owned()),
        Ok("es".to_owned())
    );
    for raw in ["", " es", "es ", "e\ts"] {
        assert_eq!(
            parse_conversation_language(raw),
            Err(SessionFormatError::Malformed),
            "{raw:?}"
        );
    }
    assert_eq!(
        parse_conversation_language(&"e".repeat(ConversationLanguage::MAX_BYTES + 1)),
        Err(SessionFormatError::Malformed)
    );
}
