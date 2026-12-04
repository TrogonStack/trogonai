use trogonai_harness_contracts::provider::{Delivery, NetworkFailureCause, ProviderError};

use super::provider_error;
use crate::anthropic_messages_protocol::AnthropicMessagesProtocolError;
use crate::anthropic_messages_reducer::AnthropicReducerError;
use crate::chat_completions_protocol::ChatCompletionsProtocolError;
use crate::chat_completions_reducer::ReducerError;
use crate::chat_stream_types::ChatStreamError;
use crate::openai_responses_error::OpenaiResponsesProtocolError;

#[test]
fn a_stream_that_ends_before_finishing_is_an_interrupted_connection_on_every_protocol() {
    let incomplete = [
        ChatStreamError::Protocol(ChatCompletionsProtocolError::Reducer(ReducerError::IncompleteStream)),
        ChatStreamError::AnthropicProtocol(AnthropicMessagesProtocolError::Stream(
            AnthropicReducerError::IncompleteStream,
        )),
        ChatStreamError::ResponsesProtocol(OpenaiResponsesProtocolError::Stream(
            crate::responses_reducer::ReducerError::StreamIncomplete,
        )),
    ];
    for error in incomplete {
        let named = error.to_string();
        match provider_error(error) {
            ProviderError::Transport { message, failure } => {
                assert_eq!(message, named);
                assert_eq!(failure.delivery, Delivery::PossiblySent, "{named}");
                assert_eq!(failure.cause, NetworkFailureCause::TransportInterrupted, "{named}");
            }
            other => panic!("{named} became {other:?}"),
        }
    }
}

#[test]
fn an_answer_that_will_not_parse_is_still_malformed() {
    let error = ChatStreamError::ResponsesProtocol(OpenaiResponsesProtocolError::Stream(
        crate::responses_reducer::ReducerError::InvalidEvent,
    ));
    assert!(matches!(provider_error(error), ProviderError::Malformed(_)));
}
