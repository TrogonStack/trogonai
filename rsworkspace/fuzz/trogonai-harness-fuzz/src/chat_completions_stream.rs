//! Chat Completions stream properties: the turn that comes out is the turn that
//! was sent, however the provider cuts it into events and the socket cuts it
//! into reads.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice, VerifiedImages,
};
use trogonai_harness_contracts::tool::{ToolRisk, ToolSpec};
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredProtocol, ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming,
    SystemMessages, ToolChoiceMode, UnknownOutcome, bundle,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{Message, ModelId, ToolName};

use crate::provider_turn::{Turn, assert_turn_matches};

pub type Input = Turn;

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

#[derive(Clone)]
struct ScriptedTransport {
    body: Vec<u8>,
    read_size: usize,
}

#[async_trait]
impl HttpTransport for ScriptedTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        let reads: Vec<Result<Bytes, HttpError>> = self
            .body
            .chunks(self.read_size)
            .map(|read| Ok(Bytes::copy_from_slice(read)))
            .collect();
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(reads)),
        })
    }
}

fn spec() -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        id: "local".to_owned(),
        base_url: "http://localhost:1234/v1".to_owned(),
        auth: ConfiguredAuth::None,
        protocol: ConfiguredProtocol::OpenaiChatCompletions {
            tool_choice_mode: ToolChoiceMode::Send,
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [1; 32],
        model_metadata: Vec::new(),
        min_request_interval: None,
        session_header: None,
        unknown_outcome: UnknownOutcome::Retry,
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("model").expect("model"),
        messages: vec![Message::user("hello")],
        tools: vec![ToolSpec {
            name: ToolName::new("read_file").expect("tool"),
            description: "Read".to_owned(),
            input_schema: serde_json::json!({"type":"object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: Default::default(),
            permission_category: None,
        }],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn consume(body: &[u8], read_size: usize) -> Vec<StreamEvent> {
    let transport = ScriptedTransport {
        body: body.to_vec(),
        read_size,
    };
    let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer));
    let provider = ConfiguredStreamProvider::new(bundle(&spec()), transport, None, timing);
    futures_executor::block_on(async move {
        let mut stream = provider.stream(request()).await.expect("accepted");
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("a well-formed stream"));
        }
        events
    })
}

/// The completion, the streamed deltas, and the tool call match what was
/// generated exactly, and reading in pieces gives the events reading whole does.
pub fn turn_survives_event_and_read_splits(turn: &Turn) {
    let wire = turn.chat_completions();
    let body = turn.with_heartbeats(&wire.events);
    let split = consume(body.as_bytes(), turn.read_size());
    assert_turn_matches(&split, &wire.expected);
    assert_eq!(split, consume(body.as_bytes(), body.len().max(1)));
}

pub fn check(input: &Input) {
    turn_survives_event_and_read_splits(input);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("chat_completions_stream", check);
    }
}
