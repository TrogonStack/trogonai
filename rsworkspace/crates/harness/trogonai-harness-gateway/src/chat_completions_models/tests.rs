use super::*;

/// Trimmed from a router's live listing: a chat model with every field,
/// one with a separate input limit, a decision model, and a bare entry.
const LISTING: &str = r#"{"object":"list","data":[
        {"id":"kimi-k3","object":"model","name":"Kimi K3","type":"chat",
         "modalities":{"input":["text","image/jpeg","image/png"],"output":["text"]},
         "capabilities":{"tools":{"supported":true},"reasoning":{"supported":true}},
         "limit":{"context":1048576,"output":1048576}},
        {"id":"gpt-6-luna","object":"model","name":"GPT 6 Luna","type":"chat",
         "modalities":{"input":["text"],"output":["text"]},
         "capabilities":{"tools":{"supported":true}},
         "limit":{"context":1050000,"input":922000,"output":128000}},
        {"id":"jev-1.13","object":"model","name":"Jev 1.13","type":"decision",
         "capabilities":{"tools":{"supported":false}},"limit":{"context":64000}},
        {"id":"plain-model","object":"model"}
    ]}"#;

#[test]
fn a_listed_model_carries_its_limits_tools_and_vision() {
    let models = parse_models_list(LISTING).expect("a model listing");
    let kimi = &models[0];
    assert_eq!(kimi.id, "kimi-k3");
    assert_eq!(kimi.display_name.as_deref(), Some("Kimi K3"));
    assert_eq!(kimi.context_window, Some(1_048_576));
    assert_eq!(kimi.max_output_tokens, Some(1_048_576));
    assert_eq!(kimi.supports_tool_use, Some(true));
    assert_eq!(kimi.supports_vision, Some(true));
}

#[test]
fn a_separate_input_limit_bounds_the_prompt_rather_than_the_whole_window() {
    let models = parse_models_list(LISTING).expect("a model listing");
    assert_eq!(models[1].context_window, Some(922_000));
    assert_eq!(models[1].supports_vision, Some(false));
}

#[test]
fn a_non_chat_entry_is_left_out_of_the_listing() {
    let models = parse_models_list(LISTING).expect("a model listing");
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["kimi-k3", "gpt-6-luna", "plain-model"]);
}

#[test]
fn a_bare_entry_is_named_and_claims_nothing() {
    let models = parse_models_list(LISTING).expect("a model listing");
    assert_eq!(
        models[2],
        ConfiguredModelMetadata {
            id: "plain-model".to_owned(),
            ..ConfiguredModelMetadata::default()
        }
    );
}

#[test]
fn a_body_without_a_data_list_is_not_a_listing() {
    for body in ["", "[]", r#"{"object":"list"}"#, r#"{"data":[{"name":"x"}]}"#] {
        assert_eq!(
            parse_models_list(body).map_err(|failure| failure.category),
            Err(FailureCategory::MalformedResponse),
            "{body:?}"
        );
    }
}
