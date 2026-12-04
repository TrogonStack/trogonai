use super::*;
use serde_json::json;
use trogonai_harness_mcp::runtime::FeatureResult;
use trogonai_harness_types::ToolImage;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

struct Server {
    answer: Option<Result<FeatureResult, FeatureCallError>>,
    seen: std::cell::RefCell<Option<String>>,
}

impl Server {
    fn answering(model_output: &str) -> Self {
        Self {
            answer: Some(Ok(FeatureResult {
                model_output: model_output.to_owned(),
                images: Vec::new(),
            })),
            seen: std::cell::RefCell::new(None),
        }
    }

    fn failing(failure: FeatureCallError) -> Self {
        Self {
            answer: Some(Err(failure)),
            seen: std::cell::RefCell::new(None),
        }
    }
}

impl McpFeatureCaller for Server {
    fn call(&self, request: FeatureRequest<'_>) -> Result<FeatureResult, FeatureCallError> {
        *self.seen.borrow_mut() = Some(format!(
            "{}/{}/{}/{}/{}/{}",
            request.action.label(),
            request.server_name,
            request.identity,
            request.argument_name,
            request.arguments_json,
            request
                .context_arguments
                .iter()
                .map(|argument| format!("{}={}", argument.name, argument.value))
                .collect::<Vec<_>>()
                .join(","),
        ));
        self.answer.clone().expect("an answer for this call")
    }
}

fn refusal(arguments: serde_json::Value) -> String {
    match decode(&arguments) {
        Err(ToolError::InvalidArguments(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_call_that_is_not_an_object_is_not_a_call() {
    assert_eq!(refusal(json!("resource_list")), "Invalid mcp_features arguments.");
}

#[test]
fn a_field_this_tool_does_not_read_is_a_misunderstanding() {
    assert_eq!(
        refusal(json!({"action": "resource_list", "server": "files", "cursor": "abc"})),
        "mcp_features received an unknown argument field."
    );
}

#[test]
fn a_call_says_what_it_is_asking_for_and_whom_it_is_asking() {
    assert_eq!(refusal(json!({"server": "files"})), "mcp_features requires an action.");
    assert_eq!(
        refusal(json!({"action": "resource_delete", "server": "files"})),
        "mcp_features action is not supported."
    );
    assert_eq!(
        refusal(json!({"action": "resource_list"})),
        "mcp_features requires a stable server name."
    );
    assert_eq!(
        refusal(json!({"action": "resource_list", "server": ""})),
        "mcp_features requires a stable server name."
    );
}

#[test]
fn each_action_names_the_thing_it_is_about_in_its_own_words() {
    assert_eq!(
        refusal(json!({"action": "resource_read", "server": "files"})),
        "resource_read requires uri."
    );
    assert_eq!(
        refusal(json!({"action": "resource_complete", "server": "files", "argument": "a"})),
        "resource_complete requires uri_template."
    );
    assert_eq!(
        refusal(json!({"action": "prompt_get", "server": "files"})),
        "prompt actions require prompt."
    );
    assert_eq!(
        refusal(json!({"action": "resource_read", "server": "files", "uri": ""})),
        "mcp_features requires a stable feature identity."
    );
}

#[test]
fn listing_needs_nothing_beyond_the_server() {
    let input = decode(&json!({"action": "prompt_list", "server": "files"})).expect("a well formed listing");
    assert_eq!(input.action, FeatureAction::PromptList);
    assert_eq!(input.identity, "");
    assert_eq!(input.arguments_json, "{}");
    assert!(input.context_arguments.is_empty());
}

#[test]
fn a_completion_says_which_argument_it_is_completing() {
    assert_eq!(
        refusal(json!({"action": "prompt_complete", "server": "files", "prompt": "review"})),
        "completion actions require argument."
    );
    assert_eq!(
        refusal(json!({
            "action": "prompt_complete", "server": "files", "prompt": "review",
            "argument": ""
        })),
        "completion actions require argument."
    );
}

#[test]
fn a_prompt_is_rendered_with_the_arguments_exactly_as_they_were_given() {
    let input = decode(&json!({
        "action": "prompt_get", "server": "files", "prompt": "review",
        "arguments": {"zebra": "1", "apple": "2"}
    }))
    .expect("a well formed prompt request");
    assert_eq!(input.arguments_json, "{\"zebra\":\"1\",\"apple\":\"2\"}");
}

#[test]
fn arguments_that_are_not_all_text_are_not_prompt_arguments() {
    assert_eq!(
        refusal(json!({
            "action": "prompt_get", "server": "files", "prompt": "review",
            "arguments": {"depth": 3}
        })),
        "mcp_features arguments are invalid or too large."
    );
    assert_eq!(
        refusal(json!({
            "action": "prompt_get", "server": "files", "prompt": "review",
            "arguments": ["a"]
        })),
        "mcp_features arguments are invalid or too large."
    );
}

#[test]
fn arguments_too_long_to_send_are_refused() {
    let long = "x".repeat(MAX_ARGUMENTS_JSON_BYTES);
    assert_eq!(
        refusal(json!({
            "action": "prompt_get", "server": "files", "prompt": "review",
            "arguments": {"body": long}
        })),
        "mcp_features arguments are invalid or too large."
    );
}

#[test]
fn arguments_mean_nothing_to_an_action_that_does_not_render_a_prompt() {
    assert_eq!(
        refusal(json!({
            "action": "resource_read", "server": "files", "uri": "file:///a",
            "arguments": {"body": "x"}
        })),
        "mcp_features arguments are invalid or too large."
    );
}

#[test]
fn a_completion_carries_what_has_already_been_settled() {
    let input = decode(&json!({
        "action": "prompt_complete", "server": "files", "prompt": "review",
        "argument": "path", "value": "src/", "context": {"lang": "rust"}
    }))
    .expect("a well formed completion");
    assert_eq!(input.value, "src/");
    assert_eq!(
        input.context_arguments,
        vec![OwnedFeatureArgument {
            name: "lang".to_owned(),
            value: "rust".to_owned()
        }]
    );
}

#[test]
fn context_mean_nothing_to_an_action_that_completes_nothing() {
    assert_eq!(
        refusal(json!({
            "action": "prompt_list", "server": "files", "context": {"lang": "rust"}
        })),
        "mcp_features completion context is invalid or too large."
    );
}

#[test]
fn context_that_is_too_much_to_carry_is_refused() {
    let mut context = serde_json::Map::new();
    for index in 0..=MAX_CONTEXT_ARGUMENTS {
        context.insert(format!("k{index}"), json!("v"));
    }
    assert_eq!(
        refusal(json!({
            "action": "resource_complete", "server": "files", "uri_template": "file:///{a}",
            "argument": "a", "context": context
        })),
        "mcp_features completion context is invalid or too large."
    );

    let long = "x".repeat(MAX_CONTEXT_BYTES + 1);
    assert_eq!(
        refusal(json!({
            "action": "resource_complete", "server": "files", "uri_template": "file:///{a}",
            "argument": "a", "context": {"lang": long}
        })),
        "mcp_features completion context is invalid or too large."
    );
    assert_eq!(
        refusal(json!({
            "action": "resource_complete", "server": "files", "uri_template": "file:///{a}",
            "argument": "a", "context": {"lang": 1}
        })),
        "mcp_features completion context is invalid or too large."
    );
}

#[test]
fn a_turn_with_no_runtime_and_a_runtime_with_no_features_read_differently() {
    let input = decode(&json!({"action": "prompt_list", "server": "files"})).expect("a well formed listing");
    let Err(ToolError::Failed(missing)) = run(FeatureSupport::NoRuntime, &input) else {
        panic!("expected a failure");
    };
    assert_eq!(missing, "No MCP runtime is available.");
    let Err(ToolError::Failed(unsupported)) = run(FeatureSupport::Unsupported, &input) else {
        panic!("expected a failure");
    };
    assert_eq!(unsupported, "MCP resources and prompts are unavailable.");
}

#[test]
fn a_server_that_answered_hands_the_answer_straight_back() {
    let server = Server::answering("two prompts");
    let input = decode(&json!({
        "action": "prompt_complete", "server": "files", "prompt": "review",
        "argument": "path", "context": {"lang": "rust"}
    }))
    .expect("a well formed completion");
    let outcome = run(FeatureSupport::Available(&server), &input).expect("an answer");
    assert_eq!(outcome.content, "two prompts");
    assert_eq!(
        server.seen.borrow().as_deref(),
        Some("prompt_complete/files/review/path/{}/lang=rust")
    );
}

#[test]
fn a_feature_answer_delivers_images_beside_its_text() {
    let server = Server {
        answer: Some(Ok(FeatureResult {
            model_output: "resource image".to_owned(),
            images: vec![ToolImage {
                data: PNG.to_owned(),
                mime_type: "image/png".to_owned(),
            }],
        })),
        seen: std::cell::RefCell::new(None),
    };
    let input = decode(&json!({
        "action": "resource_read", "server": "files", "uri": "memory://image"
    }))
    .expect("a well formed resource read");

    let outcome = run(FeatureSupport::Available(&server), &input).expect("an image answer");

    assert_eq!(outcome.content, "resource image");
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.images[0].mime_type, "image/png");
    assert!(!outcome.is_error);
}

#[test]
fn a_server_waiting_on_an_answer_comes_back_as_the_one_body_that_says_so() {
    let server = Server::failing(FeatureCallError::InputRequired);
    let input = decode(&json!({"action": "prompt_list", "server": "files"})).expect("a well formed listing");
    let Err(ToolError::Failed(body)) = run(FeatureSupport::Available(&server), &input) else {
        panic!("expected a failure");
    };
    assert!(is_input_required_failure(&body));
}

#[test]
fn a_call_that_failed_reads_back_as_an_execution_failure() {
    let server = Server::failing(FeatureCallError::failed("ConnectionRefused"));
    let input = decode(&json!({"action": "prompt_list", "server": "files"})).expect("a well formed listing");
    let Err(ToolError::Failed(body)) = run(FeatureSupport::Available(&server), &input) else {
        panic!("expected a failure");
    };
    assert!(!is_input_required_failure(&body));
    assert_eq!(
        body,
        ExecutionFailure::from_error_name(
            ToolName::new(MCP_FEATURES).expect("a static tool name"),
            "ConnectionRefused",
        )
        .to_json()
    );
}
