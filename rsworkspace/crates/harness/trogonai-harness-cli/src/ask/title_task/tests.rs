//! Unit tests for the `ask::title_task` module.

use async_trait::async_trait;
use futures_util::stream;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent};
use trogonai_harness_types::{FinishReason, ProviderCompletion};

use super::*;

struct TitleProvider;

#[async_trait]
impl StreamProvider for TitleProvider {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                content: Some("\"Generated title\"\nignored".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            },
        )))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn spawned_ask_title_task_owns_the_session_and_generated_title() {
    let task = spawn_title_task(
        Arc::new(TitleProvider),
        "session-a".to_owned(),
        ModelId::new("title-model").expect("a valid model"),
        "first prompt".to_owned(),
    )
    .expect("the worker spawns");

    assert_eq!(task.session_id, "session-a");
    assert_eq!(
        task.worker.join().expect("the worker joins").as_deref(),
        Some("Generated title")
    );
}
