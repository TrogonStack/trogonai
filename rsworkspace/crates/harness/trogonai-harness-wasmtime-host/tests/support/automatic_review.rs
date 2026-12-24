//! Telling an automatic permission review apart from a turn, and answering it.
//!
//! A guest running in auto mode puts calls a rule does not settle to a
//! reviewer, as an ordinary model turn through the same provider that serves
//! its turns. A scripted provider has to recognize that turn, or it answers
//! the review with the next scripted turn and the scenario falls out of step.

use futures_util::stream;
use trogonai_harness_contracts::provider::{EventStream, ProviderRequest, StreamEvent, ToolChoice};
use trogonai_harness_permissions::REVIEW_TOOL_NAME;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{FinishReason, ProviderCompletion, ToolCall, ToolCallId, ToolName};

/// Whether `request` is a permission review rather than a turn.
pub fn is_review(request: &ProviderRequest) -> bool {
    request.tool_choice == ToolChoice::Required
        && matches!(request.tools.as_slice(), [tool] if tool.name.as_str() == REVIEW_TOOL_NAME)
}

/// The tool calls a review asks about.
pub fn reviewed_calls(review: &ProviderRequest) -> Vec<&ToolCall> {
    review
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::Assistant { tool_calls, .. } => Some(tool_calls),
            _ => None,
        })
        .flatten()
        .collect()
}

/// A reviewer that will not clear the call on its own, so a person is asked.
pub fn cautious_verdict() -> EventStream {
    verdict(r#"{"decision":"caution","rationale":"this call is for the person to approve"}"#)
}

/// A reviewer that clears the call, so it goes ahead without a person.
pub fn allowing_verdict() -> EventStream {
    verdict(r#"{"risk":"low","decision":"clear","rationale":"the change stays inside the workspace"}"#)
}

fn verdict(arguments: &str) -> EventStream {
    let call = ToolCall::local(
        ToolCallId::new("review-verdict").expect("call id"),
        ToolName::new(REVIEW_TOOL_NAME).expect("tool"),
        arguments.to_owned(),
    );
    Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
        ProviderCompletion {
            tool_calls: vec![call],
            finish_reason: Some(FinishReason::ToolCalls),
            ..ProviderCompletion::default()
        },
    )))]))
}
