use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_permissions::decision_tool;
use trogonai_harness_types::chat::Message;

use super::*;

#[test]
fn merged_instructions_default_to_a_helpful_assistant() {
    assert_eq!(merge_instructions(&[]), "You are a helpful assistant.".to_owned());
}

#[test]
fn a_required_tool_turn_includes_tool_choice() {
    let instructions = [Message::System {
        content: "Review the pending action.".to_owned(),
    }];
    let messages = [Message::User {
        content: "hello".to_owned(),
        images: Vec::new(),
    }];
    let tools = [decision_tool()];
    let body = write_responses_body(
        &ResponsesRequestData {
            model: "gpt-test",
            instructions: &instructions,
            messages: &messages,
            tools: &tools,
            selected_dynamic: &[],
            tool_choice: ToolChoice::Required,
            provider_options: ProviderOptions::default(),
            max_output_tokens: Some(2048),
        },
        1024,
        ReplayLimits::default(),
        false,
        true,
    )
    .expect("body");
    assert!(body.contains("\"tool_choice\":\"required\""));
}
#[test]
fn upstream_gateway_ultrafast_cannot_be_sent_on_a_direct_responses_route() {
    let options = ProviderOptions {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast,
        ..ProviderOptions::default()
    };
    let result = write_responses_body(
        &ResponsesRequestData {
            model: "gpt-6-astra",
            instructions: &[],
            messages: &[],
            tools: &[],
            selected_dynamic: &[],
            tool_choice: ToolChoice::Auto,
            provider_options: options,
            max_output_tokens: None,
        },
        1024,
        ReplayLimits::default(),
        false,
        true,
    );
    assert_eq!(result, Err(ResponsesRequestError::PremiumUnavailable));
}
