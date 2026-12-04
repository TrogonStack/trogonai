use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName};
use trogonai_harness_wasmtime_host::HostProviderBackend;

#[derive(Default)]
pub struct MutationProvider {
    pub calls: AtomicUsize,
    pub results: Mutex<Vec<(String, String)>>,
    repeat: bool,
}
impl MutationProvider {
    pub fn shared(repeat: bool) -> Arc<Self> {
        Arc::new(Self {
            repeat,
            ..Self::default()
        })
    }
}
#[async_trait]
impl HostProviderBackend for MutationProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![
            ModelId::new("rust/test1").unwrap(),
            ModelId::new("openai/gpt-5").unwrap(),
        ])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
        // An embedded build in auto mode puts the sensitive write to the
        // reviewer through this provider. A cautious verdict leaves it for the
        // person, as these journeys expect, and the review is not a turn.
        if crate::support::automatic_review::is_review(&request) {
            return Ok(crate::support::automatic_review::cautious_verdict());
        }
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        let completion = if index == 0 {
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("retained-write").unwrap(),
                    ToolName::new("write_file").unwrap(),
                    r#"{"path":".git/config","content":"approved contents"}"#.into(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }
        } else {
            for message in &request.messages {
                if let trogonai_harness_types::Message::ToolResult {
                    tool_call_id, content, ..
                } = message
                    && tool_call_id.as_str().starts_with("retained-write")
                {
                    let mut results = self.results.lock().unwrap();
                    if !results.iter().any(|(id, _)| id == tool_call_id.as_str()) {
                        results.push((tool_call_id.as_str().into(), content.clone()));
                    }
                }
            }
            if self.repeat && index == 1 {
                ProviderCompletion {
                    tool_calls: vec![ToolCall::local(
                        ToolCallId::new("retained-write-next").unwrap(),
                        ToolName::new("write_file").unwrap(),
                        r#"{"path":".git/config","content":"second approved contents"}"#.into(),
                    )],
                    finish_reason: Some(FinishReason::ToolCalls),
                    ..ProviderCompletion::default()
                }
            } else {
                ProviderCompletion {
                    content: Some("mutation observed".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                }
            }
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}
