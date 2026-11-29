//! Checking that an answer's tool calls were all answered.
//!
//! The rule is positional: every answer that asked for tools is followed
//! immediately by exactly one result per call, each naming a distinct call and
//! the tool that call was made to, and nothing else may sit in between.
//!
//! Asking a reviewer whether one pending call is safe means showing it that
//! conversation with the calls already answered, because a model that is shown
//! calls nobody answered reads the turn as unfinished rather than as pending.
//! Building that view belongs beside the rule it has to satisfy, so it lives
//! here.
//!
//! [`ToolCallId`]: trogonai_harness_types::ToolCallId
//! [`ToolName`]: trogonai_harness_types::ToolName

use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::chat::{ArgumentIntegrity, Message, ToolCall, ToolStatus};

mod constants;
pub use constants::PENDING_TOOL_REVIEW_RESULT;

/// A conversation a provider would refuse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrokenHistoryError {
    /// A result arrived where no call was waiting to be answered.
    #[error("the result for `{id}` answers a call that was not just made")]
    UnexpectedResult {
        /// The call the stray result named.
        id: String,
    },
    /// An answer asked for tools and the conversation ends before they are all
    /// answered, or something that is not a result interrupts them.
    #[error("{missing} of the calls in one answer were never answered")]
    UnansweredCalls {
        /// How many results are still owed.
        missing: usize,
    },
    /// A result in the block names a call the answer did not make.
    #[error("the result for `{id}` answers a call that answer did not make")]
    UnknownResult {
        /// The call the result named.
        id: String,
    },
    /// Two results in the block answer the same call.
    #[error("the call `{id}` was answered twice")]
    RepeatedResult {
        /// The call answered twice.
        id: String,
    },
    /// A result answers the right call but names a different tool.
    #[error("the call `{id}` was made to `{called}` but its result names `{answered}`")]
    MismatchedTool {
        /// The call.
        id: String,
        /// The tool the call was made to.
        called: String,
        /// The tool the result claims to be from.
        answered: String,
    },
    /// One answer made the same call twice, so no result can name one of them.
    #[error("one answer made the call `{id}` more than once")]
    RepeatedCall {
        /// The repeated call.
        id: String,
    },
    /// A call carries arguments that are not one JSON document.
    #[error("the call `{id}` to `{name}` carries arguments that are not JSON")]
    UnreadableArguments {
        /// The call.
        id: String,
        /// The tool it named.
        name: String,
    },
}

/// The name this type had before it carried the `Error` suffix.
pub type BrokenHistory = BrokenHistoryError;

/// Checks that every call in the conversation was answered where it had to be.
///
/// # Errors
///
/// Returns [`BrokenHistoryError`] naming the first place the calls and the results
/// stop lining up.
pub fn validate_tool_message_history(messages: &[Message]) -> Result<(), BrokenHistoryError> {
    let mut index = 0;
    while index < messages.len() {
        let calls = match &messages[index] {
            Message::ToolResult { tool_call_id, .. } => {
                return Err(BrokenHistoryError::UnexpectedResult {
                    id: tool_call_id.as_str().to_owned(),
                });
            }
            Message::Assistant { tool_calls, .. } if !tool_calls.is_empty() => tool_calls,
            _ => {
                index += 1;
                continue;
            }
        };
        validate_calls(calls)?;
        index = validate_results(messages, index + 1, calls)?;
    }
    Ok(())
}

/// Checks the calls one answer made against each other.
fn validate_calls(calls: &[ToolCall]) -> Result<(), BrokenHistoryError> {
    for (position, call) in calls.iter().enumerate() {
        if call.argument_integrity() == ArgumentIntegrity::MalformedJson {
            return Err(BrokenHistoryError::UnreadableArguments {
                id: call.id.as_str().to_owned(),
                name: call.name.as_str().to_owned(),
            });
        }
        if calls[position + 1..].iter().any(|other| other.id == call.id) {
            return Err(BrokenHistoryError::RepeatedCall {
                id: call.id.as_str().to_owned(),
            });
        }
    }
    Ok(())
}

/// Walks the block of results that answers one set of calls.
///
/// Returns where the conversation resumes, which is the message after the last
/// result, so the caller reads a whole block rather than one message at a time.
fn validate_results(messages: &[Message], start: usize, calls: &[ToolCall]) -> Result<usize, BrokenHistoryError> {
    let mut answered = vec![false; calls.len()];
    let mut index = start;
    for _ in calls {
        let Some(Message::ToolResult {
            tool_call_id,
            tool_name,
            ..
        }) = messages.get(index)
        else {
            return Err(BrokenHistoryError::UnansweredCalls {
                missing: answered.iter().filter(|done| !**done).count(),
            });
        };
        let Some(position) = calls.iter().position(|call| call.id == *tool_call_id) else {
            return Err(BrokenHistoryError::UnknownResult {
                id: tool_call_id.as_str().to_owned(),
            });
        };
        if answered[position] {
            return Err(BrokenHistoryError::RepeatedResult {
                id: tool_call_id.as_str().to_owned(),
            });
        }
        if calls[position].name != *tool_name {
            return Err(BrokenHistoryError::MismatchedTool {
                id: tool_call_id.as_str().to_owned(),
                called: calls[position].name.as_str().to_owned(),
                answered: tool_name.as_str().to_owned(),
            });
        }
        answered[position] = true;
        index += 1;
    }
    Ok(index)
}

/// A turn that cannot be put to a reviewer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnreviewableTurnError {
    /// There is no answer under review, or nothing asking for it to be reviewed.
    #[error("a review needs the answer under review and the instruction to review it by")]
    TooShort,
    /// The message under review is not an answer that asked for tools.
    #[error("the message under review asked for no tools")]
    NothingToReview,
    /// The conversation does not end with the instruction the reviewer follows.
    #[error("a review needs the instruction that asks for it to come last")]
    NoInstruction,
    /// The conversation leading up to the answer is itself one a provider would
    /// refuse.
    #[error("the conversation the review is about does not line up: {0}")]
    Broken(#[from] BrokenHistoryError),
    /// The call the review is about is not one the answer under review made.
    #[error("the call `{id}` under review is not one that answer made")]
    UnknownTarget {
        /// The call nobody made.
        id: String,
    },
}

/// The name this type had before it carried the `Error` suffix.
pub type UnreviewableTurn = UnreviewableTurnError;

/// Answers every call in the turn under review with the same standing result,
/// so a reviewer sees the conversation the way the model that made the calls
/// would see it once they had run.
///
/// Here the block is built from the calls themselves, one result each in the order they were
/// made, so it lines up by construction and the second walk would only ever agree with the
/// first.
///
/// An instruction carries its text as a value, so one without any cannot be built, and a call
/// under review that matched more than once is a repeated call, which the answer is refused for
/// before anything looks for the target.
///
/// # Errors
///
/// Returns [`UnreviewableTurnError`] naming what about the turn a reviewer could not
/// be asked about.
pub fn pending_tool_review_history(
    messages: &[Message],
    target: &ToolCallId,
) -> Result<Vec<Message>, UnreviewableTurnError> {
    if messages.len() < 2 {
        return Err(UnreviewableTurnError::TooShort);
    }
    let (head, turn) = messages.split_at(messages.len() - 2);
    let Message::Assistant { tool_calls, .. } = &turn[0] else {
        return Err(UnreviewableTurnError::NothingToReview);
    };
    if tool_calls.is_empty() {
        return Err(UnreviewableTurnError::NothingToReview);
    }
    if !matches!(turn[1], Message::System { .. }) {
        return Err(UnreviewableTurnError::NoInstruction);
    }
    validate_tool_message_history(head)?;
    validate_calls(tool_calls)?;
    if !tool_calls.iter().any(|call| call.id == *target) {
        return Err(UnreviewableTurnError::UnknownTarget {
            id: target.as_str().to_owned(),
        });
    }

    let mut expanded = Vec::with_capacity(messages.len() + tool_calls.len());
    expanded.extend_from_slice(head);
    expanded.push(turn[0].clone());
    expanded.extend(tool_calls.iter().map(|call| Message::ToolResult {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: PENDING_TOOL_REVIEW_RESULT.to_owned(),
        status: ToolStatus::Cancelled,
        memory: None,
        created_at: None,
    }));
    expanded.push(turn[1].clone());
    Ok(expanded)
}

#[cfg(test)]
mod tests;
