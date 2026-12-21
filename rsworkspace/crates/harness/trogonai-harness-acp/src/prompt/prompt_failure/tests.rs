use super::*;

#[test]
fn selected_model_image_capability_failures_share_one_stable_message() {
    for failure in [
        PromptExecutionFailure::ModelImageCapabilityUnavailable,
        PromptExecutionFailure::SubscriptionNativeImageUnavailable,
    ] {
        let outcome = prompt_execution_failure(failure);
        let TerminalOutcome::RpcError(error) = outcome else {
            panic!("expected an rpc error, not a stop reason");
        };
        assert_eq!(error_code::INVALID_PARAMS, error.code);
        assert_eq!("Image prompts are unavailable for the selected model", error.message);
    }
}

#[test]
fn unsupported_image_blocks_are_a_parameter_fault() {
    let outcome = prompt_input_failure(PromptInputFailure::UnsupportedPromptImage);
    let TerminalOutcome::RpcError(error) = outcome else {
        panic!("expected an rpc error, not a stop reason");
    };
    assert_eq!(error_code::INVALID_PARAMS, error.code);
    assert_eq!("Image prompt blocks are not supported in this runtime", error.message);
}

#[test]
fn a_blank_prompt_is_a_parameter_fault_that_says_the_prompt_is_empty() {
    let TerminalOutcome::RpcError(error) = prompt_input_failure(PromptInputFailure::BlankPrompt) else {
        panic!("expected an rpc error, not a stop reason");
    };
    assert_eq!(error_code::INVALID_PARAMS, error.code);
    assert_eq!("The prompt is empty", error.message);
}
