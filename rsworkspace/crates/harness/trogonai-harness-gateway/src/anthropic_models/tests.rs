use super::*;

const PAGE: &str = r#"{"data":[
        {"id":"claude-opus-5-5","display_name":"Claude Opus 5.5","max_input_tokens":1000000,"max_tokens":128000,
         "capabilities":{"image_input":{"supported":true},
           "thinking":{"supported":true,"types":{"enabled":{"supported":false},"adaptive":{"supported":true}}},
           "effort":{"supported":true,"low":{"supported":true},"medium":{"supported":true},"high":{"supported":true},"xhigh":{"supported":true},"max":{"supported":true}}}},
        {"id":"claude-haiku-4-5","display_name":"Claude Haiku 4.5","max_input_tokens":200000,"max_tokens":64000,
         "capabilities":{"image_input":{"supported":true},
           "thinking":{"supported":true,"types":{"enabled":{"supported":true},"adaptive":{"supported":false}}},
           "effort":{"supported":false}}},
        {"id":"future-model"}
    ],"has_more":true,"first_id":"claude-opus-5-5","last_id":"future-model"}"#;

#[test]
fn a_listed_model_carries_its_limits_efforts_and_vision() {
    let page = parse_models_page(PAGE).expect("a model listing");
    let opus = &page.models[0];

    assert_eq!(opus.id, "claude-opus-5-5");
    assert_eq!(opus.display_name.as_deref(), Some("Claude Opus 5.5"));
    assert_eq!(opus.context_window, Some(1_000_000));
    assert_eq!(opus.max_output_tokens, Some(128_000));
    assert_eq!(opus.supports_vision, Some(true));
    assert_eq!(opus.reasoning_efforts, ["low", "medium", "high", "xhigh", "max"]);
    assert_eq!(opus.thinking, ThinkingMode::Adaptive);
}

#[test]
fn a_model_that_cannot_think_adaptively_is_sent_no_thinking_field() {
    let page = parse_models_page(PAGE).expect("a model listing");
    let haiku = &page.models[1];

    assert_eq!(haiku.thinking, ThinkingMode::Omitted);
    assert!(haiku.reasoning_efforts.is_empty());
}

#[test]
fn a_model_the_api_says_nothing_about_is_treated_like_a_current_one() {
    let page = parse_models_page(PAGE).expect("a model listing");
    let unknown = &page.models[2];

    assert_eq!(unknown.context_window, None);
    assert_eq!(unknown.max_output_tokens, None);
    assert_eq!(unknown.supports_vision, None);
    assert_eq!(unknown.thinking, ThinkingMode::Adaptive);
    assert_eq!(unknown.display_name, None);
}

#[test]
fn a_page_that_says_there_is_more_names_where_the_next_one_starts() {
    assert_eq!(
        parse_models_page(PAGE).expect("a model listing").next_after.as_deref(),
        Some("future-model")
    );
    assert_eq!(
        parse_models_page(r#"{"data":[],"has_more":false,"last_id":"x"}"#)
            .expect("an empty listing")
            .next_after,
        None
    );
}

#[test]
fn a_body_that_is_not_a_model_listing_is_malformed() {
    for body in ["", "[]", r#"{"data":{}}"#, r#"{"data":[{"name":"no id"}]}"#] {
        assert_eq!(
            parse_models_page(body).map_err(|failure| failure.category),
            Err(FailureCategory::MalformedResponse),
            "{body}"
        );
    }
}
