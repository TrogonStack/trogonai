use super::*;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;

fn full(body: &str) -> Vec<CatalogEntry> {
    parse_catalog(body, CatalogView::Full).expect("a catalog body")
}

fn ids(catalog: &[CatalogEntry]) -> Vec<&str> {
    catalog.iter().map(|entry| entry.id.as_str()).collect()
}

fn entry<'a>(catalog: &'a [CatalogEntry], id: &str) -> &'a CatalogEntry {
    catalog
        .iter()
        .find(|entry| entry.id.as_str() == id)
        .expect("a listed model")
}

#[test]
fn a_body_with_no_data_array_is_not_a_short_catalog_but_no_catalog() {
    assert_eq!(
        parse_catalog("", CatalogView::Full),
        Err(MalformedCatalogError::NotJson)
    );
    assert_eq!(
        parse_catalog("[]", CatalogView::Full),
        Err(MalformedCatalogError::NotAnObject)
    );
    assert_eq!(
        parse_catalog("{}", CatalogView::Full),
        Err(MalformedCatalogError::NoData)
    );
    assert_eq!(
        parse_catalog(r#"{"data":{}}"#, CatalogView::Full),
        Err(MalformedCatalogError::NoData)
    );
}

#[test]
fn a_gateway_that_hosts_nothing_has_still_answered() {
    assert!(full(r#"{"data":[]}"#).is_empty());
}

#[test]
fn what_a_model_can_do_is_read_off_the_tags_it_was_published_under() {
    let catalog = full(
        r#"{"data":[{"id":"provider/search-priced-worker","type":"language","released":20,
               "tags":["reasoning","tool-use","vision","file-input","web-search",
                       "explicit-caching","implicit-caching"],
               "context_window":200000,"max_tokens":64000,"pricing":{"web_search":"0.01"}}]}"#,
    );

    let model = entry(&catalog, "provider/search-priced-worker");
    assert_eq!(model.model_type, "language");
    assert!(model.has_tool_use);
    assert!(model.has_reasoning);
    assert!(model.has_vision);
    assert!(model.has_file_input);
    assert!(model.has_web_search);
    assert!(model.has_explicit_caching);
    assert!(model.has_implicit_caching);
    assert_eq!(model.context_window, 200_000);
    assert_eq!(model.max_tokens, 64_000);
    assert_eq!(model.web_search_price.as_deref(), Some("0.01"));
}

#[test]
fn a_model_that_names_its_levels_is_reasoning_whether_or_not_it_says_so() {
    let catalog = full(
        r#"{"data":[{"id":"provider/future","type":"language","tags":["tool-use","fast"],
               "reasoning_options":[{"type":"effort","values":["future-tier","high"]},
                                    {"type":"budget_tokens","min":1,"max":2048}],
               "fast_options":[{"type":"toggle"}]}]}"#,
    );

    let model = entry(&catalog, "provider/future");
    assert!(model.has_reasoning);
    assert_eq!(
        model
            .reasoning_efforts
            .iter()
            .map(ReasoningEffort::label)
            .collect::<Vec<_>>(),
        ["future-tier", "high"]
    );
    assert!(model.supports_fast_mode);
}

#[test]
fn a_tag_saying_fast_is_not_a_price_for_it() {
    let catalog = full(
        r#"{"data":[
               {"id":"provider/tagged-fast","type":"language","owned_by":"provider","tags":["fast"]},
               {"id":"provider/priced-fast","type":"language","owned_by":"provider",
                "pricing":{"fast":{"input":"0.1","output":"0.2"}}},
               {"id":"openai/priority","type":"language","owned_by":"openai",
                "pricing":{"service_tiers":{"priority":{"input":"0.1","output":"0.2"}}}},
               {"id":"google/priority","type":"language","owned_by":"google",
                "pricing":{"service_tiers":{"priority":{"input":"0.1","output":"0.2"}}}},
               {"id":"provider/malformed-fast","type":"language","owned_by":"provider",
                "pricing":{"fast":"0.1","service_tiers":{"priority":"0.2"}}}]}"#,
    );

    assert!(!entry(&catalog, "provider/tagged-fast").supports_fast_mode);
    assert!(entry(&catalog, "provider/priced-fast").supports_fast_mode);
    assert!(
        entry(&catalog, "openai/priority").supports_fast_mode,
        "the priority tier is fast mode under the vendor's own name"
    );
    assert!(
        !entry(&catalog, "google/priority").supports_fast_mode,
        "another provider's priority tier is not the same product"
    );
    assert!(
        !entry(&catalog, "provider/malformed-fast").supports_fast_mode,
        "a price that is a bare string is not a price table"
    );
}

#[test]
fn a_catalog_cannot_name_more_levels_than_trogonai_agreed_to_hold() {
    let catalog = full(
        r#"{"data":[{"id":"provider/adversarial","type":"language","tags":["reasoning","fast"],
               "pricing":{"fast":"1"},
               "reasoning_options":[42,{"type":"toggle","values":["invented"]},
                 {"type":"effort","values":["default","first",7,"bad value","second","third",
                   "fourth","fifth","sixth","seventh","eighth","ninth","tenth","eleventh",
                   "twelfth","thirteenth","fourteenth","fifteenth","sixteenth","seventeenth"]}],
               "fast_options":[null,{"type":"budget_tokens"}]},
               {"id":"provider/malformed","type":"language",
                "reasoning_options":{"type":"effort","values":["high"]},
                "fast_options":{"type":"toggle"}}]}"#,
    );

    let adversarial = entry(&catalog, "provider/adversarial");
    assert_eq!(adversarial.reasoning_efforts.len(), ReasoningEffort::MAX_OPTIONS);
    assert_eq!(adversarial.reasoning_efforts[0].label(), "first");
    assert_eq!(adversarial.reasoning_efforts[15].label(), "sixteenth");
    assert!(!adversarial.supports_fast_mode);

    let malformed = entry(&catalog, "provider/malformed");
    assert!(malformed.reasoning_efforts.is_empty());
    assert!(!malformed.supports_fast_mode);
}

#[test]
fn anything_that_is_not_a_language_model_is_left_out_of_the_catalog() {
    let catalog = full(
        r#"{"data":[
               {"id":"google/gemini-2.5-flash-image","type":"image-generation","released":30},
               {"id":"anthropic/claude-haiku-4.5","type":"language","released":20,"tags":["tool-use"]},
               {"id":"openai/gpt-5","type":"language","released":40,"tags":["tool-use"]},
               {"id":"provider/unlabelled","released":10,"tags":["tool-use"]},
               {"type":"language","released":10},
               "not an entry"]}"#,
    );

    assert_eq!(
        ids(&catalog),
        ["openai/gpt-5", "provider/unlabelled", "anthropic/claude-haiku-4.5"]
    );
    assert_eq!(
        entry(&catalog, "provider/unlabelled").model_type,
        "",
        "an entry that named no type is kept without inventing one for it"
    );
}

#[test]
fn a_limit_written_as_something_other_than_a_count_is_no_limit() {
    let catalog = full(
        r#"{"data":[{"id":"provider/odd","type":"language",
               "context_window":-1,"max_tokens":"64000",
               "released":"yesterday","pricing":{"web_search":0.01}}]}"#,
    );

    let model = entry(&catalog, "provider/odd");
    assert_eq!(model.context_window, 0);
    assert_eq!(model.max_tokens, 0);
    assert_eq!(model.released, 0);
    assert_eq!(
        model.web_search_price.as_deref(),
        Some("0.01"),
        "a figure the gateway wrote as a number is shown as it was written"
    );
}

#[test]
fn the_picker_view_leads_with_the_highlights_and_still_lists_everything() {
    let body = r#"{"data":[
           {"id":"anthropic/claude-opus-4.8","type":"language","released":50,"tags":["tool-use"]},
           {"id":"anthropic/claude-opus-4.7","type":"language","released":40,"tags":["tool-use"]},
           {"id":"anthropic/claude-sonnet-4.6","type":"language","released":60,"tags":["tool-use"]},
           {"id":"openai/gpt-5.5","type":"language","released":90,"tags":["tool-use"]},
           {"id":"xai/grok-build-0.1","type":"language","released":95,"tags":["tool-use"]},
           {"id":"zai/glm-5.2","type":"language","released":100,"tags":["tool-use"]},
           {"id":"deepseek/deepseek-v4-pro","type":"language","released":110,"tags":["tool-use"]},
           {"id":"minimax/minimax-m3","type":"language","released":140,"tags":["tool-use"]}]}"#;

    let picker = parse_catalog(body, CatalogView::Picker).expect("a catalog body");
    assert_eq!(
        ids(&picker)[..6],
        [
            "openai/gpt-5.5",
            "xai/grok-build-0.1",
            "anthropic/claude-opus-4.8",
            "zai/glm-5.2",
            "deepseek/deepseek-v4-pro",
            "minimax/minimax-m3"
        ]
    );
    assert_eq!(picker.len(), full(body).len());
}
#[test]
fn ultrafast_requires_openai_and_complete_positive_catalog_prices() {
    let valid = serde_json::json!({"id":"openai/gpt-6-astra", "owned_by":"OpenAI", "pricing":{"service_tiers":{"ultrafast":{"input":"0.1","output":0.2}}}});
    let parse = |model: Value| {
        parse_catalog(&serde_json::json!({"data":[model]}).to_string(), CatalogView::Full).unwrap()[0].premium_latency
    };
    assert_eq!(parse(valid.clone()), PremiumLatencyCapability::Ultrafast);
    for invalid in [
        serde_json::json!(0),
        serde_json::json!(-1),
        serde_json::json!("NaN"),
        serde_json::json!("inf"),
        Value::Null,
    ] {
        let mut model = valid.clone();
        model["pricing"]["service_tiers"]["ultrafast"]["input"] = invalid;
        assert_eq!(parse(model), PremiumLatencyCapability::Unsupported);
    }
    let mut model = valid.clone();
    model["owned_by"] = serde_json::json!("anthropic");
    assert_eq!(parse(model), PremiumLatencyCapability::Unsupported);
    let mut model = valid.clone();
    model["pricing"]["input_cache_read"] = serde_json::json!("0.01");
    assert_eq!(parse(model.clone()), PremiumLatencyCapability::Unsupported);
    model["pricing"]["service_tiers"]["ultrafast"]["input_cache_read"] = serde_json::json!("0.06");
    assert_eq!(parse(model), PremiumLatencyCapability::Ultrafast);
    assert_eq!(
        parse(serde_json::json!({"id":"openai/ultrafast", "tags":["ultrafast"]})),
        PremiumLatencyCapability::Unsupported
    );
}
