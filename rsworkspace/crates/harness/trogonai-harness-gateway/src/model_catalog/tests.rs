use super::*;
use futures_executor::block_on;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::Mutex;
use trogonai_harness_auth::credentials::catalog_access_for_credential;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::Credential;

fn entry(id: &str, released: i64, has_tool_use: bool) -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new(id).expect("a non-empty model id"),
        model_type: "language".to_owned(),
        released,
        has_tool_use,
        has_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_fast_mode: false,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    }
}

fn ids(entries: &[CatalogEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.id.as_str()).collect()
}

/// A source that fails the way a test asks it to, and remembers how it was called.
struct Probe {
    failures: Mutex<Vec<Option<CatalogFailureError>>>,
    calls: Mutex<Vec<Option<CatalogPublicOnlyReason>>>,
}

impl Probe {
    fn new(failures: [Option<CatalogFailureError>; 2]) -> Self {
        Self {
            failures: Mutex::new(failures.into_iter().rev().collect()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<Option<CatalogPublicOnlyReason>> {
        self.calls.lock().expect("no panic held the probe").clone()
    }
}

#[async_trait]
impl CatalogSource for Probe {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        self.calls
            .lock()
            .expect("no panic held the probe")
            .push(request.access.public_only_reason());
        let failure = self.failures.lock().expect("no panic held the probe").pop().flatten();
        match failure {
            Some(failure) => Err(failure),
            None => Ok(vec![entry("anthropic/claude-opus-4.6", 10, true)]),
        }
    }
}

fn rejection(code: u16) -> CatalogFailureError {
    CatalogFailureError {
        category: FailureCategory::Authentication,
        http_status: Some(HttpStatus::new(code)),
        retryable: false,
    }
}

#[test]
fn a_status_code_carries_the_evidence_a_retry_policy_needs() {
    for (code, category, retryable) in [
        (401, FailureCategory::Authentication, false),
        (403, FailureCategory::Authentication, false),
        (429, FailureCategory::RateLimited, true),
        (500, FailureCategory::GatewayUnavailable, true),
        (501, FailureCategory::GatewayUnavailable, false),
        (400, FailureCategory::HttpStatus, false),
    ] {
        let failure = failure_for_http_status(HttpStatus::new(code));
        assert_eq!(failure.category, category, "{code}");
        assert_eq!(failure.http_status, Some(HttpStatus::new(code)), "{code}");
        assert_eq!(failure.retryable, retryable, "{code}");
    }
}

#[test]
fn a_refused_credential_is_dropped_once_and_the_answer_says_so() {
    let credential = Credential::new("rust-fixture-key").expect("a non-empty credential");
    let access = catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );
    let probe = Probe::new([Some(rejection(401)), None]);
    let loader = CatalogLoader::new(&probe);

    let outcome = block_on(loader.load(&CatalogRequest {
        access,
        endpoint: "/v1/models",
        view: CatalogView::Full,
    }));

    let CatalogOutcome::Loaded { provenance, .. } = outcome else {
        panic!("the public catalog answers a refused credential");
    };
    assert_eq!(provenance.access.level, AccessLevel::PublicOnly);
    assert_eq!(provenance.access.source, Some(CredentialSource::AiGatewayApiKey));
    assert_eq!(
        provenance.access.public_only_reason,
        Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected)
    );
    assert!(provenance.access.private_models_may_be_hidden);
    assert!(provenance.anonymous_fallback_used);
    assert_eq!(provenance.fallback_failure, Some(rejection(401)));
    assert_eq!(
        probe.calls(),
        [None, Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected)],
        "the credential is dropped exactly once"
    );
}

#[test]
fn a_failure_the_public_catalog_cannot_answer_is_not_retried_without_the_credential() {
    let credential = Credential::new("rust-fixture-key").expect("a non-empty credential");
    let access = catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );

    for failure in [
        CatalogFailureError::new(FailureCategory::Authentication),
        CatalogFailureError::new(FailureCategory::Cancellation),
        CatalogFailureError {
            category: FailureCategory::Transport,
            http_status: None,
            retryable: true,
        },
    ] {
        let probe = Probe::new([Some(failure), None]);
        let loader = CatalogLoader::new(&probe);

        let outcome = block_on(loader.load(&CatalogRequest {
            access,
            endpoint: "/v1/models",
            view: CatalogView::Full,
        }));

        let CatalogOutcome::Failed(failed) = outcome else {
            panic!("nothing answers a failure the public catalog cannot answer");
        };
        assert_eq!(failed.failure.category, failure.category);
        assert_eq!(failed.access.level, AccessLevel::Authenticated);
        assert!(!failed.anonymous_fallback_used);
        assert_eq!(probe.calls().len(), 1);
    }
}

#[test]
fn a_public_catalog_that_is_also_refused_is_not_asked_a_third_time() {
    let credential = Credential::new("rust-fixture-key").expect("a non-empty credential");
    let access = catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );
    let probe = Probe::new([Some(rejection(401)), Some(rejection(401))]);
    let loader = CatalogLoader::new(&probe);

    let outcome = block_on(loader.load(&CatalogRequest {
        access,
        endpoint: "/v1/models",
        view: CatalogView::Full,
    }));

    let CatalogOutcome::Failed(failed) = outcome else {
        panic!("a public catalog that was also refused loads nothing");
    };
    assert_eq!(failed.access.level, AccessLevel::PublicOnly);
    assert!(failed.anonymous_fallback_used);
    assert_eq!(failed.failure.http_status, Some(HttpStatus::new(401)));
    assert_eq!(probe.calls().len(), 2);
}

#[test]
fn a_request_that_never_had_a_credential_has_none_to_drop() {
    let probe = Probe::new([Some(rejection(401)), None]);
    let loader = CatalogLoader::new(&probe);

    let outcome = block_on(loader.load(&CatalogRequest {
        access: CatalogAccess::PublicOnly(trogonai_harness_auth::credentials::CatalogPublicOnly::NoCredential),
        endpoint: "/v1/models",
        view: CatalogView::Full,
    }));

    assert!(matches!(outcome, CatalogOutcome::Failed(_)));
    assert_eq!(probe.calls().len(), 1);
}

#[test]
fn the_trace_says_what_was_given_up_without_saying_what_was_sent() {
    let sink = Arc::new(CapturingTraceSink::new());
    let credential = Credential::new("rust-fixture-key").expect("a non-empty credential");
    let access = catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );

    let fallback = Probe::new([Some(rejection(401)), None]);
    block_on(
        CatalogLoader::new(&fallback)
            .with_tracer(Tracer::disabled().with_sink(sink.clone()))
            .load(&CatalogRequest {
                access,
                endpoint: "/v1/models",
                view: CatalogView::Full,
            }),
    );

    let transport = Probe::new([
        Some(CatalogFailureError {
            category: FailureCategory::Transport,
            http_status: None,
            retryable: true,
        }),
        None,
    ]);
    block_on(
        CatalogLoader::new(&transport)
            .with_tracer(Tracer::disabled().with_sink(sink.clone()))
            .load(&CatalogRequest {
                access,
                endpoint: "/v1/models",
                view: CatalogView::Full,
            }),
    );

    let written = sink.written();
    assert_eq!(written.matches("event=model_catalog_load ").count(), 2);
    assert!(written.contains(
        "requested_access=authenticated credential_source=ai_gateway_api_key \
             effective_access=public_only public_only_reason=authenticated_credential_rejected \
             anonymous_fallback=true outcome=loaded failure_category=authentication \
             http_status=401 retryable=false"
    ));
    assert!(written.contains(
        "requested_access=authenticated credential_source=ai_gateway_api_key \
             effective_access=authenticated public_only_reason=none anonymous_fallback=false \
             outcome=failed failure_category=transport http_status=none retryable=true"
    ));
    assert!(!written.contains("rust-fixture-key"));
    assert!(!written.contains("rust-fixture-team"));
    assert!(!written.contains("/v1/models"));
}

#[test]
fn a_full_listing_leads_with_tool_use_then_tier_then_provider_then_recency() {
    let mut entries = vec![
        entry("mistral/large-x", 100, false),
        entry("anthropic/claude-haiku-4.5", 99, true),
        entry("xai/grok-flash", 90, true),
        entry("openai/gpt-5", 10, true),
        entry("anthropic/claude-opus-4.5", 3, true),
        entry("anthropic/claude-opus-4.6", 5, true),
    ];

    sort_catalog(&mut entries);

    assert_eq!(
        ids(&entries),
        [
            "anthropic/claude-opus-4.6",
            "anthropic/claude-opus-4.5",
            "openai/gpt-5",
            "xai/grok-flash",
            "anthropic/claude-haiku-4.5",
            "mistral/large-x",
        ]
    );
}

#[test]
fn the_picker_leads_with_the_model_a_family_is_named_for_but_keeps_the_rest() {
    let candidates = [
        entry("zai/glm-5.2", 100, true),
        entry("zai/glm-5.2-fast", 100, true),
        entry("zai/glm-5.1", 90, true),
    ];

    let curated = picker_catalog(&candidates);

    assert_eq!(ids(&curated), ["zai/glm-5.2", "zai/glm-5.1", "zai/glm-5.2-fast"]);
}

#[test]
fn a_family_shipping_variants_the_same_day_leads_with_the_stronger_one() {
    let candidates = [
        entry("deepseek/deepseek-v4", 110, true),
        entry("deepseek/deepseek-v4-flash", 110, true),
        entry("deepseek/deepseek-v4-pro", 110, true),
    ];

    let curated = picker_catalog(&candidates);

    assert_eq!(
        ids(&curated),
        [
            "deepseek/deepseek-v4-pro",
            "deepseek/deepseek-v4",
            "deepseek/deepseek-v4-flash",
        ]
    );
}

#[test]
fn every_model_reaches_the_picker_even_when_no_slot_wanted_it() {
    let candidates = [
        entry("openai/gpt-5-mini", 100, true),
        entry("anthropic/claude-sonnet-4.5", 100, true),
    ];

    let curated = picker_catalog(&candidates);

    assert_eq!(
        ids(&curated),
        ["openai/gpt-5-mini", "anthropic/claude-sonnet-4.5"],
        "a model no slot wanted is still one a person is entitled to"
    );
}

#[test]
fn what_the_catalog_says_about_a_model_becomes_what_trogonai_knows_about_it() {
    let mut candidate = entry("rust/provider-model", 1, true);
    candidate.has_reasoning = true;
    candidate.reasoning_efforts = vec!["future-tier".parse().expect("a well-formed effort name")];
    candidate.supports_fast_mode = true;
    candidate.has_vision = true;
    candidate.has_file_input = true;
    candidate.has_web_search = true;
    candidate.has_explicit_caching = true;
    candidate.has_implicit_caching = true;
    candidate.context_window = 256_000;
    candidate.max_tokens = 32_000;

    let metadata = candidate.gateway_metadata();

    assert!(metadata.reasoning.is_supported());
    assert_eq!(metadata.reasoning.option_at(1).label(), "future-tier");
    assert_eq!(
        metadata.features,
        ModelFeatures {
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            fast_mode: true,
            tool_use: true,
            vision: true,
            file_input: true,
            web_search: true,
            explicit_caching: true,
            implicit_caching: true,
        }
    );
    assert_eq!(metadata.context_window, NonZeroU32::new(256_000));
    assert_eq!(metadata.max_output_tokens, NonZeroU32::new(32_000));
}

#[test]
fn a_limit_the_catalog_did_not_state_is_absent_rather_than_zero() {
    let metadata = entry("rust/provider-model", 1, false).gateway_metadata();
    assert_eq!(metadata.context_window, None);
    assert_eq!(metadata.max_output_tokens, None);
}

#[test]
fn model_ids_keep_the_order_they_were_given_in() {
    let candidates = [entry("alpha/one", 1, true), entry("beta/two", 2, true)];
    assert_eq!(
        model_ids(&candidates),
        [
            ModelId::new("alpha/one").expect("a non-empty model id"),
            ModelId::new("beta/two").expect("a non-empty model id"),
        ]
    );
}
