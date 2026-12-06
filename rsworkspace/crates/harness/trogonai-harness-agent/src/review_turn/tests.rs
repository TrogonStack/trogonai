use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn a_call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a call id"),
        ToolName::new("run_command").expect("a tool name"),
        "{}".to_owned(),
    )
}

fn asking(calls: Vec<ToolCall>) -> Message {
    Message::Assistant {
        content: None,
        tool_calls: calls,
        provider_replay: None,
        standalone_response: false,
    }
}

/// A root turn's reviews, weighed against "clean up the build".
pub(crate) const ROOT: ReviewRoot<'static> = ReviewRoot {
    source: RootRequestSource {
        origin: ReviewOrigin::Root,
        current_prompt_is_root_authority: false,
        root_context: None,
        root_user_messages: &[],
    },
    current_prompt: "clean up the build",
    trusted_root_context: "context",
    calls: ReviewCalls::unrecorded(),
};

#[test]
fn a_call_is_shown_with_the_assistant_message_that_asked_for_it() {
    let model = ModelId::new("openai/gpt-5").expect("a model id");
    let first = asking(vec![a_call("first")]);
    let second = asking(vec![a_call("second"), a_call("third")]);
    let messages = vec![first.clone(), second.clone()];
    let step = StepReviewTurn {
        root: ROOT,
        model: &model,
        messages: &messages,
    };

    let turn = step.for_call(&a_call("third")).expect("the call was asked for");

    assert_eq!(turn.pending_assistant, &second);
    assert_eq!(turn.target_call_id.as_str(), "third");
    assert_eq!(turn.model, &model);
    assert_eq!(turn.current_root_request, "clean up the build");
    assert_eq!(turn.trusted_root_context, "context");
    assert!(matches!(turn.origin, ReviewOrigin::Root));
    assert_eq!(turn.current_turn_untrusted_messages.len(), 2);
    assert_eq!(
        step.for_call(&a_call("first"))
            .expect("asked for earlier")
            .pending_assistant,
        &first
    );
}

#[test]
fn a_call_no_assistant_message_asked_for_has_no_turn_to_be_reviewed_against() {
    let model = ModelId::new("openai/gpt-5").expect("a model id");
    let messages = vec![asking(vec![a_call("first")])];
    let step = StepReviewTurn {
        root: ROOT,
        model: &model,
        messages: &messages,
    };

    assert!(step.for_call(&a_call("first:script:1")).is_none());
}
