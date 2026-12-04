use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::stream;
use trogonai_harness_contracts::provider::EventStream;
use trogonai_harness_types::FinishReason;

use super::*;

#[test]
fn originless_nonempty_legacy_titles_block_generation() {
    assert!(title_blocks_generation(
        Some("Untitled session"),
        None,
        "A useful prompt"
    ));
    assert!(!title_blocks_generation(None, None, "A useful prompt"));
    assert!(!title_blocks_generation(Some("  "), None, "A useful prompt"));
}

type ProviderResponse = Result<Vec<Result<StreamEvent, ProviderError>>, ProviderError>;

struct Provider {
    response: Mutex<Option<ProviderResponse>>,
    request: Mutex<Option<ProviderRequest>>,
}

impl Provider {
    fn completing(content: Option<&str>) -> Self {
        Self {
            response: Mutex::new(Some(Ok(vec![Ok(StreamEvent::Finished(Box::new(
                trogonai_harness_types::ProviderCompletion {
                    content: content.map(str::to_owned),
                    finish_reason: Some(FinishReason::Stop),
                    ..trogonai_harness_types::ProviderCompletion::default()
                },
            )))]))),
            request: Mutex::new(None),
        }
    }

    fn failing(error: ProviderError) -> Self {
        Self {
            response: Mutex::new(Some(Err(error))),
            request: Mutex::new(None),
        }
    }
}

#[async_trait]
impl StreamProvider for Provider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        *self.request.lock().expect("request lock") = Some(request);
        match self.response.lock().expect("response lock").take() {
            Some(Ok(events)) => Ok(Box::pin(stream::iter(events))),
            Some(Err(error)) => Err(error),
            None => panic!("provider called more than once"),
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn model() -> ModelId {
    ModelId::new("test/title").expect("model")
}

#[test]
fn should_generate_requires_an_enabled_supported_untitled_first_submit() {
    let open = Gate {
        setting_enabled: true,
        provider_supports_titles: true,
        session_untitled: true,
        recovery_replay: false,
        task_running: false,
    };
    assert!(should_generate(open));

    for blocked in [
        Gate {
            setting_enabled: false,
            provider_supports_titles: true,
            session_untitled: true,
            recovery_replay: false,
            task_running: false,
        },
        Gate {
            setting_enabled: true,
            provider_supports_titles: false,
            session_untitled: true,
            recovery_replay: false,
            task_running: false,
        },
        Gate {
            setting_enabled: true,
            provider_supports_titles: true,
            session_untitled: false,
            recovery_replay: false,
            task_running: false,
        },
        Gate {
            setting_enabled: true,
            provider_supports_titles: true,
            session_untitled: true,
            recovery_replay: true,
            task_running: false,
        },
        Gate {
            setting_enabled: true,
            provider_supports_titles: true,
            session_untitled: true,
            recovery_replay: false,
            task_running: true,
        },
    ] {
        assert!(!should_generate(blocked));
    }
}

#[test]
fn prompt_excerpt_trims_and_bounds_usable_text() {
    assert_eq!(prompt_excerpt("  fix the renderer  "), Some("fix the renderer"));
    assert_eq!(prompt_excerpt("   \n\t "), None);
    assert_eq!(prompt_excerpt("/compact"), None);
    assert_eq!(prompt_excerpt("/compact extra"), Some("/compact extra"));

    let long = "x".repeat(MAX_PROMPT_EXCERPT_BYTES + 100);
    assert_eq!(prompt_excerpt(&long).map(str::len), Some(MAX_PROMPT_EXCERPT_BYTES));
}

#[test]
fn prompt_excerpt_caps_on_a_utf8_boundary() {
    let mut wide = vec![0u8; MAX_PROMPT_EXCERPT_BYTES + 2];
    for index in 0..wide.len() / 2 {
        wide[index * 2] = 0xc3;
        wide[index * 2 + 1] = 0xa9;
    }
    let text = std::str::from_utf8(&wide).expect("valid utf8");
    let excerpt = prompt_excerpt(text).expect("usable excerpt");
    assert!(excerpt.len() <= MAX_PROMPT_EXCERPT_BYTES);
    assert!(excerpt.is_char_boundary(excerpt.len()));
}

#[test]
fn sanitize_generated_title_normalizes_model_output() {
    assert_eq!(
        sanitize_generated_title("Fix renderer\n"),
        Some("Fix renderer".to_owned())
    );
    assert_eq!(
        sanitize_generated_title("\"Fix renderer\""),
        Some("Fix renderer".to_owned())
    );
    assert_eq!(
        sanitize_generated_title("Fix renderer\nExtra explanation"),
        Some("Fix renderer".to_owned())
    );
    assert_eq!(
        sanitize_generated_title("Fix\u{7} renderer\u{1b}[0m"),
        Some("Fix renderer[0m".to_owned())
    );
    assert_eq!(sanitize_generated_title(""), None);
    assert_eq!(sanitize_generated_title(" \n \" \" "), None);
}

#[test]
fn sanitize_generated_title_enforces_the_byte_cap_on_a_utf8_boundary() {
    let long = sanitize_generated_title(&"word ".repeat(40)).expect("a title");
    assert!(long.len() <= MAX_GENERATED_TITLE_BYTES);
    assert!(long.is_char_boundary(long.len()));

    let wide = "é".repeat(MAX_GENERATED_TITLE_BYTES);
    let capped = sanitize_generated_title(&wide).expect("a capped title");
    assert!(capped.len() <= MAX_GENERATED_TITLE_BYTES);
    assert!(capped.is_char_boundary(capped.len()));
}

#[test]
fn sanitize_generated_title_bounds_oversized_single_line_model_output() {
    let capped = sanitize_generated_title(&"x".repeat(4096)).expect("a capped title");
    assert_eq!(capped.len(), MAX_GENERATED_TITLE_BYTES);

    let stripped = sanitize_generated_title(&"ab\u{7}".repeat(1024)).expect("a stripped title");
    assert!(stripped.len() <= MAX_GENERATED_TITLE_BYTES);
    assert!(!stripped.contains('\u{7}'));
}

#[test]
fn run_sends_a_bounded_tool_free_title_request_and_sanitizes_the_answer() {
    let provider = Provider::completing(Some("\"Fix the renderer\"\n"));
    let cancel = CancelToken::new();
    let outcome = block_on(run(Request::new(&provider, model(), "fix the renderer", &cancel)));
    assert_eq!(outcome, Outcome::Generated("Fix the renderer".to_owned()));

    let request = provider.request.lock().expect("request lock").take().expect("request");
    assert_eq!(request.model, model());
    assert_eq!(
        request.messages,
        vec![Message::system(INSTRUCTIONS_TEXT), Message::user("fix the renderer")]
    );
    assert!(request.tools.is_empty());
    assert_eq!(request.tool_choice, ToolChoice::None);
    assert_eq!(request.options.max_output_tokens, Some(MAX_OUTPUT_TOKENS));
    assert_eq!(
        request.options.deadline,
        Some(Duration::from_millis(u64::from(DEFAULT_TIMEOUT_MS)))
    );
}

#[test]
fn run_classifies_provider_transport_and_empty_content_failures() {
    let cancel = CancelToken::new();
    let provider = Provider::failing(ProviderError::RateLimited { retry_after: None });
    assert_eq!(
        block_on(run(Request::new(&provider, model(), "fix it", &cancel))),
        unavailable(FailureReason::ProviderFailure, "rate_limited")
    );

    let provider = Provider::failing(ProviderError::Malformed("bad stream".to_owned()));
    assert_eq!(
        block_on(run(Request::new(&provider, model(), "fix it", &cancel))),
        unavailable(FailureReason::TransportError, "malformed")
    );

    let provider = Provider::completing(None);
    assert_eq!(
        block_on(run(Request::new(&provider, model(), "fix it", &cancel))),
        unavailable(FailureReason::EmptyContent, "")
    );
}

#[test]
fn run_honors_an_already_cancelled_attempt_without_calling_the_provider() {
    let provider = Provider::completing(Some("unreachable"));
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        block_on(run(Request::new(&provider, model(), "fix it", &cancel))),
        unavailable(FailureReason::Cancelled, "")
    );
    assert!(provider.request.lock().expect("request lock").is_none());
}
