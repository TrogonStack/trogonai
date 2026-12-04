use super::*;
use futures_util::StreamExt;
struct Provider(Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::Content("hello from the provider".to_owned())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("hello from the provider".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                usage: ProviderUsage {
                    input_tokens: Some(4),
                    output_tokens: Some(5),
                    ..ProviderUsage::default()
                },
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

pub(super) struct ChildProvider(pub(super) Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for ChildProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        if self.0.load(Ordering::SeqCst) == 0 {
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            self.0.fetch_add(1, Ordering::SeqCst);
            let call = trogonai_harness_types::ToolCall::local(
                trogonai_harness_types::ToolCallId::new("delegate-child").expect("id"),
                trogonai_harness_types::ToolName::new("subagent").expect("tool"),
                serde_json::json!({"request":{"action":"run","task":"Return hello from the provider"}}).to_string(),
            );
            return Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                ProviderCompletion {
                    tool_calls: vec![call],
                    finish_reason: Some(FinishReason::ToolCalls),
                    ..ProviderCompletion::default()
                },
            )))])));
        }
        for message in &request.messages {
            if let trogonai_harness_types::chat::Message::ToolResult {
                tool_call_id, content, ..
            } = message
                && tool_call_id.as_str() == "delegate-child"
            {
                assert!(
                    content.contains("hello from the provider"),
                    "child execution must complete before parent continuation: {content}"
                );
            }
        }
        Provider(Arc::clone(&self.0)).stream_admitted(request, admission).await
    }
}
struct NativeChildProvider(Arc<AtomicUsize>);
#[async_trait]
impl HostProviderBackend for NativeChildProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        ChildProvider(Arc::clone(&self.0)).models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let synthetic_call = self.0.load(Ordering::SeqCst) == 0;
        let events = ChildProvider(Arc::clone(&self.0))
            .stream_admitted(request, admission)
            .await?;
        Ok(Box::pin(events.map(move |event| {
            event.map(|mut event| {
                if synthetic_call && let StreamEvent::Finished(reply) = &mut event {
                    // The scripted tool-call reply has known zero usage; omission makes the turn estimated.
                    reply.usage.input_tokens = Some(0);
                    reply.usage.output_tokens = Some(0);
                }
                event
            })
        })))
    }
}

pub(super) struct SensitiveChildProvider {
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) path: String,
    pub(super) deny: bool,
}
#[async_trait]
impl HostProviderBackend for SensitiveChildProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        ChildProvider(self.calls.clone()).models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let count = self.calls.load(Ordering::SeqCst);
        if count == 1 {
            admission
                .admit()
                .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            return Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                ProviderCompletion {
                    tool_calls: vec![trogonai_harness_types::ToolCall::local(
                        trogonai_harness_types::ToolCallId::new("child-sensitive-read").unwrap(),
                        trogonai_harness_types::ToolName::new("read_file").unwrap(),
                        serde_json::json!({"path":self.path}).to_string(),
                    )],
                    finish_reason: Some(FinishReason::ToolCalls),
                    usage: ProviderUsage {
                        input_tokens: Some(0),
                        output_tokens: Some(0),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )))])));
        }
        if count == 2 {
            let results: Vec<_> = request
                .messages
                .iter()
                .filter_map(|m| match m {
                    trogonai_harness_types::chat::Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        ..
                    } if tool_call_id.as_str() == "child-sensitive-read" => Some((content, status)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 1);
            if self.deny {
                assert_ne!(*results[0].1, trogonai_harness_types::ToolStatus::Success);
            } else {
                assert!(
                    results[0].0.contains("APPROVED_CHILD_READ"),
                    "child tool result: {:?}",
                    results[0]
                );
            }
        }
        NativeChildProvider(self.calls.clone())
            .stream_admitted(request, admission)
            .await
    }
}
