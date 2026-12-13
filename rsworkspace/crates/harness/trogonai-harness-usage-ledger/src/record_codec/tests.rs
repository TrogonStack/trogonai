use super::*;

const STORED: &str = concat!(
    r#"{"id":"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV","created_at_ms":42,"#,
    r#""model":"rust/provider-model","input_tokens":8,"output_tokens":3,"#,
    r#""cache_read_tokens":2,"cache_write_tokens":1,"reasoning_tokens":null,"#,
    r#""billable_web_search_calls":4,"total_cost":0.25}"#,
);

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("a well-formed JSON document")
}

fn encode(record: &GenerationRecord) -> String {
    let mut out = String::new();
    write(&mut out, record);
    out
}

#[test]
fn a_record_survives_being_written_down_and_read_back() {
    let record = parse(&json(STORED)).expect("a record trogonai stored");
    assert_eq!(encode(&record), STORED);
}

#[test]
fn the_stored_shape_names_the_totals_and_not_their_parts() {
    let record = parse(&json(STORED)).expect("a record trogonai stored");
    assert_eq!(record.tokens.prompt(), 5);
    assert_eq!(record.tokens.cache_read(), 2);
    assert_eq!(record.tokens.cache_write(), 1);
    assert_eq!(record.tokens.input(), 8);
    assert!(
        !encode(&record).contains("prompt"),
        "the parts are trogonai's own way of holding the counts, not the format",
    );
}

#[test]
fn nothing_carries_the_request_count_the_format_never_had() {
    let record = parse(&json(STORED)).expect("a record trogonai stored");
    assert!(!encode(&record).contains("request_count"));
}

#[test]
fn a_record_from_before_web_search_was_billed_reads_as_nothing_billed() {
    let record = parse(&json(concat!(
        r#"{"id":"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV","created_at_ms":42,"#,
        r#""model":"rust/provider-model","input_tokens":8,"output_tokens":3,"#,
        r#""cache_read_tokens":2,"cache_write_tokens":1,"reasoning_tokens":null,"#,
        r#""total_cost":0.25}"#,
    )))
    .expect("a record an older trogonai stored");
    assert_eq!(record.billable_web_search_calls, 0);
}

#[test]
fn an_object_holding_more_or_fewer_fields_than_the_format_has_is_refused() {
    assert_eq!(
        parse(&json(concat!(
            r#"{"id":"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV","created_at_ms":42,"#,
            r#""model":"rust/provider-model","input_tokens":8,"output_tokens":3,"#,
            r#""cache_read_tokens":2,"cache_write_tokens":1,"total_cost":0.25}"#,
        ))),
        Err(MalformedRecordError),
    );
    assert_eq!(
        parse(&json(concat!(
            r#"{"id":"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV","created_at_ms":42,"#,
            r#""model":"rust/provider-model","input_tokens":8,"output_tokens":3,"#,
            r#""cache_read_tokens":2,"cache_write_tokens":1,"reasoning_tokens":null,"#,
            r#""billable_web_search_calls":4,"total_cost":0.25,"request_count":9}"#,
        ))),
        Err(MalformedRecordError),
    );
}

#[test]
fn a_reasoning_count_that_was_never_reported_is_not_a_reasoning_count_of_zero() {
    let silent = parse(&json(STORED)).expect("a record trogonai stored");
    let reported = parse(&json(
        &STORED.replace(r#""reasoning_tokens":null"#, r#""reasoning_tokens":0"#),
    ))
    .expect("a record trogonai stored");
    assert_eq!(silent.tokens.reasoning(), None);
    assert_eq!(reported.tokens.reasoning(), Some(0));
    assert_ne!(encode(&silent), encode(&reported));
}

#[test]
fn cache_counts_that_do_not_fit_inside_the_input_together_are_refused() {
    assert_eq!(
        parse(&json(
            &STORED.replace(r#""cache_write_tokens":1"#, r#""cache_write_tokens":7"#)
        )),
        Err(MalformedRecordError),
        "each fits on its own, and together they claim more input than there was",
    );
}

#[test]
fn reasoning_that_outweighs_the_output_it_is_part_of_is_refused() {
    assert_eq!(
        parse(&json(
            &STORED.replace(r#""reasoning_tokens":null"#, r#""reasoning_tokens":4"#)
        )),
        Err(MalformedRecordError),
    );
}

#[test]
fn a_count_that_is_negative_or_fractional_is_not_a_count() {
    for refused in [
        r#""created_at_ms":42"#,
        r#""input_tokens":8"#,
        r#""cache_read_tokens":2"#,
    ] {
        let field = refused.split(':').next().expect("a field name");
        assert_eq!(
            parse(&json(&STORED.replace(refused, &format!("{field}:-1")))),
            Err(MalformedRecordError),
            "{field} accepted a negative count",
        );
        assert_eq!(
            parse(&json(&STORED.replace(refused, &format!("{field}:1.5")))),
            Err(MalformedRecordError),
            "{field} accepted a fractional count",
        );
    }
}

#[test]
fn a_cost_that_is_not_an_amount_is_refused() {
    for refused in [r#""total_cost":-1"#, r#""total_cost":"0.25""#] {
        assert_eq!(
            parse(&json(&STORED.replace(r#""total_cost":0.25"#, refused))),
            Err(MalformedRecordError),
            "{refused}",
        );
    }
}

#[test]
fn a_generation_the_gateway_would_never_have_named_is_refused() {
    assert_eq!(
        parse(&json(
            &STORED.replace("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV", "not-a-generation")
        )),
        Err(MalformedRecordError),
    );
}

#[test]
fn a_model_name_a_report_would_not_print_is_refused() {
    for refused in ["", "rust/provider-model with a space", "rust/provider-model\\nx"] {
        assert_eq!(
            parse(&json(&STORED.replace("rust/provider-model", refused))),
            Err(MalformedRecordError),
            "{refused}",
        );
    }
}

#[test]
fn an_identity_or_a_model_stored_as_something_other_than_text_is_refused() {
    assert_eq!(
        parse(&json(
            &STORED.replace(r#""id":"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV""#, r#""id":7"#)
        )),
        Err(MalformedRecordError),
    );
    assert_eq!(
        parse(&json(
            &STORED.replace(r#""model":"rust/provider-model""#, r#""model":null"#)
        )),
        Err(MalformedRecordError),
    );
}

#[test]
fn what_is_not_an_object_is_not_a_record() {
    for refused in ["[]", "7", "\"text\"", "null", "true"] {
        assert_eq!(parse(&json(refused)), Err(MalformedRecordError), "{refused}");
    }
}

#[test]
fn a_model_slug_is_escaped_rather_than_ending_the_string_it_is_written_in() {
    let mut record = parse(&json(STORED)).expect("a record trogonai stored");
    record.model = ModelId::new("provider/\"model\\").expect("a non-empty model");
    let encoded = encode(&record);
    assert!(encoded.contains(r#""model":"provider/\"model\\""#), "{encoded}",);
    assert_eq!(
        parse(&json(&encoded)).expect("a record trogonai just wrote").model,
        record.model,
    );
}
