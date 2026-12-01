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

#[test]
fn each_route_is_titled_with_a_model_its_own_provider_serves() {
    let configured = ProviderId::parse("staging-gateway").expect("a configured id");
    assert!(matches!(configured, ProviderId::Configured(_)));
    for (provider, expected) in [
        (ProviderId::Gateway, trogonai_harness_gateway::TITLE_MODEL),
        (ProviderId::Codex, trogonai_harness_gateway::CODEX_TITLE_MODEL),
        (ProviderId::Grok, trogonai_harness_gateway::GROK_TITLE_MODEL),
        (configured, "session/model"),
    ] {
        assert_eq!(
            title_model(provider, "session/model").map(|model| model.as_str().to_owned()),
            Some(expected.to_owned()),
            "{provider:?}"
        );
    }
}
