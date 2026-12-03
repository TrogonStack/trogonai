//! A configured stream whose body ended before its protocol's terminal event.

use crate::anthropic_messages_reducer::AnthropicReducerError;
use crate::chat_completions_reducer::ReducerError as ChatReducerError;
use crate::responses_reducer::ReducerError as ResponsesReducerError;

/// The body ended before the protocol's terminal event, so nobody can say
/// whether the provider finished serving the request. Each protocol names
/// itself, so a person reading the failure knows which wire was cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamEndedEarly {
    /// An OpenAI Chat Completions stream.
    #[error("{}", ChatReducerError::IncompleteStream)]
    ChatCompletions,
    /// An Anthropic Messages stream.
    #[error("{}", AnthropicReducerError::IncompleteStream)]
    AnthropicMessages,
    /// An OpenAI Responses stream.
    #[error("{}", ResponsesReducerError::StreamIncomplete)]
    OpenaiResponses,
}
