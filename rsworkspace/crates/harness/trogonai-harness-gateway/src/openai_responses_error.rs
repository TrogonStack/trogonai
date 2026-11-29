//! Why a configured OpenAI Responses request failed.

use crate::chat_completions_protocol::ChatCompletionsProtocolError;
use crate::responses_protocol::ResponsesInputError;
use crate::responses_reducer::ReducerError;

/// Why a configured OpenAI Responses request could not be written or its
/// stream read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenaiResponsesProtocolError {
    /// Validation this route shares with the chat-completions route refused.
    #[error(transparent)]
    Request(#[from] ChatCompletionsProtocolError),
    /// The conversation could not be written as Responses input items.
    #[error(transparent)]
    Input(#[from] ResponsesInputError),
    /// The stream reducer rejected the response.
    #[error(transparent)]
    Stream(#[from] ReducerError),
}
