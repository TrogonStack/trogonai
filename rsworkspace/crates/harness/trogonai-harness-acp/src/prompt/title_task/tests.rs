use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{EventStream, ProviderError};

use super::*;

#[derive(Default)]
struct TitleProvider {
    requests: Mutex<Vec<ProviderRequest>>,
    chunks: Vec<String>,
}

#[async_trait]
impl StreamProvider for TitleProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().expect("title requests not poisoned").push(request);
        let events = self.chunks.clone().into_iter().map(StreamEvent::Content).map(Ok);
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn title_generation_uses_a_bounded_tool_free_request_and_sanitizes_output() {
    let provider = TitleProvider {
        chunks: vec!["\"Fix ".to_owned(), "renderer\"\nignored".to_owned()],
        ..TitleProvider::default()
    };

    let title = futures_executor::block_on(generate_title(
        &provider,
        ModelId::new("title-model").expect("valid model"),
        "the first prompt".to_owned(),
    ));

    assert_eq!(title.as_deref(), Some("Fix renderer"));
    let requests = provider.requests.lock().expect("requests not poisoned");
    let request = requests.first().expect("one title request");
    assert_eq!(request.model.as_str(), "title-model");
    assert_eq!(request.messages.len(), 2);
    assert_eq!(request.messages[0].content(), Some(TITLE_INSTRUCTIONS));
    assert_eq!(request.messages[1].content(), Some("the first prompt"));
    assert!(request.tools.is_empty());
    assert_eq!(request.tool_choice, ToolChoice::None);
    assert_eq!(request.options.max_output_tokens, Some(MAX_OUTPUT_TOKENS));
    assert_eq!(
        request.options.deadline,
        Some(Duration::from_millis(u64::from(DEFAULT_TIMEOUT_MS)))
    );
}

#[test]
fn spawned_title_task_owns_the_session_it_will_update() {
    let provider = Arc::new(TitleProvider {
        chunks: vec!["A concise title".to_owned()],
        ..TitleProvider::default()
    });
    let session_id = SessionId::new("session-a").expect("valid session");

    let task = spawn_title_task(
        provider,
        session_id.clone(),
        ModelId::new("title-model").expect("valid model"),
        "prompt".to_owned(),
    )
    .expect("worker spawned");

    assert_eq!(task.session_id, session_id);
    assert_eq!(
        task.worker.join().expect("worker joined").as_deref(),
        Some("A concise title")
    );
}

#[test]
fn generated_title_replaces_only_the_event_logs_automatic_title() {
    let derived = DisplayMetadata::Present {
        title: "the first prompt".to_owned(),
        preview: Some("the first prompt".to_owned()),
        origin_workspace_root: Some("/workspace".to_owned()),
    };

    let replaced = generated_event_log_metadata(&derived, &derived, "Generated title".to_owned())
        .expect("automatic title may be replaced");

    assert_eq!(replaced.title(), "Generated title");
    assert_eq!(replaced.preview(), Some("the first prompt"));
    assert_eq!(replaced.origin_workspace_root(), Some("/workspace"));

    let user_title = DisplayMetadata::Present {
        title: "My own title".to_owned(),
        preview: None,
        origin_workspace_root: None,
    };
    assert!(generated_event_log_metadata(&user_title, &derived, "Generated title".to_owned()).is_none());
}
