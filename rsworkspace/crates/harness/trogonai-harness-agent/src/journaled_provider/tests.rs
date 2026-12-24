use std::time::Duration;

use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{RequestOptions, ToolChoice, VerifiedImages};
use trogonai_harness_gateway::TracedNetworkCall;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{FinishReason, Message};

use super::*;

use crate::compaction_trace::SessionTraceJournal;
use crate::diagnostics::SessionDiagnostics;

fn journal() -> Arc<SessionTraceJournal> {
    SessionTraceJournal::new(SessionDiagnostics::new())
}

fn calls(journal: &SessionTraceJournal) -> Vec<TracedNetworkCall> {
    journal.lock().network_calls().to_vec()
}

type Script = fn() -> Result<Vec<Result<StreamEvent, ProviderError>>, ProviderError>;

/// Answers every request with the events its script makes.
struct Scripted(Script);

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        let events = (self.0)()?;
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("anthropic/claude-opus-5").expect("valid model"),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::None,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn journaled(scripted: Scripted, journal: &Arc<SessionTraceJournal>, purpose: ModelPurpose) -> JournaledProvider {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_secs(1_700_000_000));
    JournaledProvider::new(
        Arc::new(scripted),
        Arc::clone(journal) as Arc<dyn NetworkJournal>,
        clock,
        purpose,
    )
}

fn drain(provider: &JournaledProvider) -> Result<(), ProviderError> {
    futures_executor::block_on(async {
        let mut stream = provider.stream(request()).await?;
        while stream.next().await.is_some() {}
        Ok(())
    })
}

#[test]
fn a_settled_side_call_is_journaled_once_with_its_purpose() {
    let journal = journal();
    let provider = journaled(
        Scripted(|| {
            Ok(vec![
                Ok(StreamEvent::Content("Fix the parser".to_owned())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                }))),
            ])
        }),
        &journal,
        ModelPurpose::Title,
    );

    drain(&provider).expect("the title call settled");

    let calls = calls(&journal);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].purpose(), Some(ModelPurpose::Title));
    assert!(!calls[0].is_error(), "{calls:?}");
    assert_eq!(calls[0].model().text(), "anthropic/claude-opus-5");
}

#[test]
fn a_refused_side_call_is_journaled_as_a_failed_call() {
    let journal = journal();
    let provider = journaled(
        Scripted(|| Err(ProviderError::RateLimited { retry_after: None })),
        &journal,
        ModelPurpose::PermissionReview,
    );

    assert!(drain(&provider).is_err());

    let calls = calls(&journal);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].purpose(), Some(ModelPurpose::PermissionReview));
    assert!(calls[0].is_error(), "{calls:?}");
}

#[test]
fn a_side_call_abandoned_mid_stream_is_journaled_as_cancelled() {
    let journal = journal();
    let provider = journaled(
        Scripted(|| Ok(vec![Ok(StreamEvent::Content("partial".to_owned()))])),
        &journal,
        ModelPurpose::Title,
    );

    futures_executor::block_on(async {
        let mut stream = provider.stream(request()).await.expect("accepted");
        let _first = stream.next().await;
        drop(stream);
    });

    let calls = calls(&journal);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].failure().map(trogonai_harness_text::Capped::text),
        Some("cancelled")
    );
}

#[test]
fn a_stream_that_ends_without_finishing_is_journaled_as_malformed() {
    let journal = journal();
    let provider = journaled(
        Scripted(|| Ok(vec![Ok(StreamEvent::Content("cut".to_owned()))])),
        &journal,
        ModelPurpose::Title,
    );

    drain(&provider).expect("the stream itself did not error");

    let calls = calls(&journal);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].failure().map(trogonai_harness_text::Capped::text),
        Some("malformed")
    );
}
