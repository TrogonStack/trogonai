//! Managed Messages exposes only text from the pinned model. Relay EOF
//! confirms the journal outcome, even after the provider sent message_stop.

use futures_util::{StreamExt, stream};
use serde_json::Value;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamEvent};
use trogonai_harness_gateway::{PRIMARY_MAX_OUTPUT_TOKENS, PRIMARY_MAX_TEXT_BYTES, primary_relay_sse};
use trogonai_harness_host::http::ResponseBody;
use trogonai_harness_types::{FinishReason, ProviderCompletion};

pub(crate) fn events(body: ResponseBody, model: &str) -> EventStream {
    let message = Message {
        model: model.to_owned(),
        phase: Phase::Start,
        text: String::new(),
        usage: Value::Null,
    };
    Box::pin(stream::try_unfold(
        Some((Box::pin(primary_relay_sse(body)), message)),
        |state| async move {
            let Some((mut frames, mut message)) = state else {
                return Ok::<_, ProviderError>(None);
            };
            while let Some(event) = frames.next().await {
                if let Some(delta) = message.apply(&event?)? {
                    return Ok(Some((StreamEvent::Content(delta), Some((frames, message)))));
                }
            }
            Ok(Some((StreamEvent::Finished(Box::new(message.finish()?)), None)))
        },
    ))
}

struct Invalid;

impl From<Invalid> for ProviderError {
    fn from(_: Invalid) -> Self {
        Self::OutcomeUnknown("managed Messages response did not complete".into())
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    Start,
    Message,
    Text,
    BlockClosed,
    Stopping,
    Complete,
}

struct Message {
    model: String,
    phase: Phase,
    text: String,
    usage: Value,
}

impl Message {
    fn apply(&mut self, event: &Value) -> Result<Option<String>, Invalid> {
        if !event["error"].is_null() || self.phase == Phase::Complete {
            return Err(Invalid);
        }
        let kind = event["type"].as_str().ok_or(Invalid)?;
        let first_block = event["index"].as_u64() == Some(0);
        match (self.phase, kind) {
            (_, "ping") => {}
            (Phase::Start, "message_start") => {
                let message = &event["message"];
                if message["type"] != "message"
                    || message["role"] != "assistant"
                    || message["model"] != self.model
                    || !message["content"].as_array().is_some_and(Vec::is_empty)
                    || !message["stop_reason"].is_null()
                    || !message["stop_sequence"].is_null()
                    || !message["error"].is_null()
                    || !message["usage"]["input_tokens"].is_u64()
                {
                    return Err(Invalid);
                }
                self.merge_usage(&message["usage"])?;
                self.phase = Phase::Message;
            }
            (Phase::Message, "content_block_start") if first_block && event["content_block"]["type"] == "text" => {
                self.phase = Phase::Text;
                return self.append(&event["content_block"]["text"]);
            }
            (Phase::Text, "content_block_delta") if first_block && event["delta"]["type"] == "text_delta" => {
                return self.append(&event["delta"]["text"]);
            }
            (Phase::Text, "content_block_stop") if first_block => self.phase = Phase::BlockClosed,
            (Phase::BlockClosed, "message_delta") => {
                if event["delta"]["stop_reason"] != "end_turn"
                    || !event["delta"]["stop_sequence"].is_null()
                    || !event["usage"]["output_tokens"].is_u64()
                {
                    return Err(Invalid);
                }
                self.merge_usage(&event["usage"])?;
                self.phase = Phase::Stopping;
            }
            (Phase::Stopping, "message_stop") => self.phase = Phase::Complete,
            _ => return Err(Invalid),
        }
        Ok(None)
    }

    fn append(&mut self, value: &Value) -> Result<Option<String>, Invalid> {
        let text = value.as_str().ok_or(Invalid)?;
        if text.len() > PRIMARY_MAX_TEXT_BYTES - self.text.len() {
            return Err(Invalid);
        }
        self.text.push_str(text);
        Ok((!text.is_empty()).then(|| text.to_owned()))
    }

    // The provider repeats cumulative counts and may omit unchanged fields.
    fn merge_usage(&mut self, usage: &Value) -> Result<(), Invalid> {
        for key in [
            "input_tokens",
            "output_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ] {
            if let Some(value) = usage.get(key) {
                let count = value.as_u64().ok_or(Invalid)?;
                if self.usage[key].as_u64().is_some_and(|prior| count < prior)
                    || (key == "output_tokens" && count > PRIMARY_MAX_OUTPUT_TOKENS)
                {
                    return Err(Invalid);
                }
                self.usage[key] = Value::from(count);
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<ProviderCompletion, Invalid> {
        if self.phase != Phase::Complete || self.text.trim().is_empty() {
            return Err(Invalid);
        }
        Ok(ProviderCompletion {
            content: Some(self.text),
            finish_reason: Some(FinishReason::Stop),
            usage: super::usage(&self.usage).ok_or(Invalid)?,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests;
