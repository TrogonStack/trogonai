use super::*;
use crate::model_catalog::{CatalogFailureError, CatalogSource, CatalogView};
use async_trait::async_trait;
use futures_executor::block_on;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::Mutex;
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_auth::credentials::{CatalogPublicOnly, catalog_access_for_credential};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::HttpStatus;
use trogonai_harness_types::{Credential, CredentialSource};

/// What a scripted catalog answers with next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Cancelled,
    Unavailable,
    RejectedThenReady,
    Ready,
}

/// A catalog that answers as a test tells it to and counts the asking.
struct FakeCatalog {
    outcome: Mutex<Outcome>,
    calls: Mutex<usize>,
    saw_authenticated: Mutex<bool>,
    saw_public_retry: Mutex<bool>,
}

impl FakeCatalog {
    fn new(outcome: Outcome) -> Self {
        Self {
            outcome: Mutex::new(outcome),
            calls: Mutex::new(0),
            saw_authenticated: Mutex::new(false),
            saw_public_retry: Mutex::new(false),
        }
    }

    fn becomes_ready(&self) {
        *self.outcome.lock().expect("no panicking test") = Outcome::Ready;
    }

    fn calls(&self) -> usize {
        *self.calls.lock().expect("no panicking test")
    }
}

fn catalog_entry() -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new("rust/provider-model").expect("a model id"),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: false,
        has_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_fast_mode: false,
        has_vision: true,
        has_file_input: true,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 256_000,
        max_tokens: 32_000,
        web_search_price: None,
    }
}

#[async_trait]
impl CatalogSource for FakeCatalog {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let call = {
            let mut calls = self.calls.lock().expect("no panicking test");
            *calls += 1;
            *calls
        };
        let outcome = *self.outcome.lock().expect("no panicking test");
        if outcome == Outcome::RejectedThenReady {
            if call == 1 {
                *self.saw_authenticated.lock().expect("no panicking test") = request
                    .access
                    .authorization_credential()
                    .is_some_and(|credential| credential.expose() == "rust-fixture-key")
                    && request.access.team_context() == Some("rust-fixture-team");
                return Err(CatalogFailureError {
                    category: FailureCategory::Authentication,
                    http_status: Some(HttpStatus::new(401)),
                    retryable: false,
                });
            }
            *self.saw_public_retry.lock().expect("no panicking test") =
                request.access.authorization_credential().is_none() && request.access.team_context().is_none();
            self.becomes_ready();
            return Ok(vec![catalog_entry()]);
        }
        match outcome {
            Outcome::Cancelled => Err(CatalogFailureError::new(FailureCategory::Cancellation)),
            Outcome::Unavailable => Err(CatalogFailureError::new(FailureCategory::Transport)),
            Outcome::Ready => Ok(vec![catalog_entry()]),
            Outcome::RejectedThenReady => unreachable!("handled above"),
        }
    }
}

fn anonymous() -> CatalogAccess<'static> {
    CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential)
}

fn request(access: CatalogAccess<'_>) -> CatalogRequest<'_> {
    CatalogRequest {
        access,
        endpoint: "/v1/models",
        view: CatalogView::Full,
    }
}

fn model(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a model id")
}

/// A catalog that always answers, and says which route it speaks for.
struct RouteCatalog {
    provider: ProviderId,
    interval: Option<Duration>,
    calls: Mutex<usize>,
}

impl RouteCatalog {
    fn new(provider: ProviderId, interval: Option<Duration>) -> Self {
        Self {
            provider,
            interval,
            calls: Mutex::new(0),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().expect("no panicking test")
    }
}

#[async_trait]
impl CatalogSource for RouteCatalog {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        *self.calls.lock().expect("no panicking test") += 1;
        Ok(vec![catalog_entry()])
    }

    fn provider_id(&self) -> ProviderId {
        self.provider
    }

    fn refresh_interval(&self) -> Option<Duration> {
        self.interval
    }
}

use crate::catalog_journal::{CatalogEvent, CatalogEventKind, ModelCatalogJournal};

#[derive(Default)]
struct RecordingJournal {
    events: Mutex<Vec<(CatalogEventKind, bool, String)>>,
}

impl RecordingJournal {
    fn events(&self) -> Vec<(CatalogEventKind, bool, String)> {
        self.events.lock().expect("no panicking test").clone()
    }
}

impl ModelCatalogJournal for RecordingJournal {
    fn record_model_catalog(&self, event: CatalogEvent<'_>) {
        self.events
            .lock()
            .expect("no panicking test")
            .push((event.kind, event.failed, event.detail.to_owned()));
    }
}

fn traced(journal: &Arc<RecordingJournal>, clock: &Arc<FixedClock>) -> CatalogCapabilities {
    CatalogCapabilities::new().with_trail(CatalogTrail::new(
        Arc::clone(journal) as Arc<dyn ModelCatalogJournal>,
        Arc::clone(clock) as Arc<dyn trogonai_harness_host::Clock>,
    ))
}

#[test]
fn a_catalog_load_and_a_capability_lookup_are_recorded_for_the_trace_report() {
    let journal = Arc::new(RecordingJournal::default());
    let clock = Arc::new(FixedClock::new());
    let mut cache = traced(&journal, &clock);
    let source = FakeCatalog::new(Outcome::Ready);

    block_on(cache.refresh_if_due(&CatalogLoader::new(&source), &request(anonymous()), &*clock)).expect("a catalog");
    cache.resolve(&model("rust/provider-model")).expect("resolves");
    cache.resolve(&model("provider/unlisted")).expect("resolves");

    let events = journal.events();
    assert_eq!(events.len(), 2, "a hit is the unremarkable case: {events:?}");
    assert_eq!(events[0].0, CatalogEventKind::Load);
    assert!(!events[0].1);
    assert!(events[0].2.starts_with("outcome=ready entries=1"));
    assert_eq!(events[1].0, CatalogEventKind::Lookup);
}

#[test]
fn a_lookup_for_a_model_the_catalog_does_not_list_is_informational_not_a_failure() {
    let journal = Arc::new(RecordingJournal::default());
    let clock = Arc::new(FixedClock::new());
    let mut cache = traced(&journal, &clock);
    let source = FakeCatalog::new(Outcome::Ready);
    block_on(cache.refresh_if_due(&CatalogLoader::new(&source), &request(anonymous()), &*clock)).expect("a catalog");

    cache.resolve(&model("provider/unlisted")).expect("resolves");

    let (kind, failed, detail) = journal.events().pop().expect("a lookup event");
    assert_eq!(kind, CatalogEventKind::Lookup);
    assert!(!failed);
    assert_eq!(detail, "outcome=missing_entry model=provider/unlisted");
}

#[test]
fn a_failed_catalog_load_and_the_lookups_it_leaves_unanswered_are_recorded_as_failures() {
    let journal = Arc::new(RecordingJournal::default());
    let clock = Arc::new(FixedClock::new());
    let mut cache = traced(&journal, &clock);
    let source = FakeCatalog::new(Outcome::Unavailable);

    block_on(cache.refresh_if_due(&CatalogLoader::new(&source), &request(anonymous()), &*clock))
        .expect("a failed load still settles");
    cache.resolve(&model("rust/provider-model")).expect("resolves");

    let events = journal.events();
    assert_eq!(events[0].0, CatalogEventKind::Load);
    assert!(events[0].1);
    assert!(events[0].2.starts_with("outcome=failed category="));
    assert_eq!(events[1].0, CatalogEventKind::Lookup);
    assert!(events[1].1);
    assert!(events[1].2.starts_with("outcome=cache_failed"));
}

#[test]
fn an_image_gate_with_unconfirmed_support_is_recorded_as_failed_and_native_support_is_not() {
    let journal = Arc::new(RecordingJournal::default());
    let clock = Arc::new(FixedClock::new());
    let cache = traced(&journal, &clock);
    let id = model("rust/provider-model");

    cache.note_image_admission(&id, ImageInputSupport::Native);
    assert!(journal.events().is_empty());

    cache.note_image_admission(&id, ImageInputSupport::NonNative);
    cache.note_image_admission(&id, ImageInputSupport::Unknown);
    let events = journal.events();
    assert_eq!(
        events,
        vec![
            (
                CatalogEventKind::ImageGate,
                false,
                "model=rust/provider-model image_support=non_native".to_owned()
            ),
            (
                CatalogEventKind::ImageGate,
                true,
                "model=rust/provider-model image_support=unknown".to_owned()
            ),
        ]
    );
}

#[test]
fn a_catalog_another_route_answered_with_is_never_reused() {
    let gateway = RouteCatalog::new(ProviderId::Gateway, None);
    let codex = RouteCatalog::new(ProviderId::Codex, None);
    let clock = FixedClock::new();
    let mut cache = CatalogCapabilities::new();

    block_on(cache.refresh_if_due(&CatalogLoader::new(&gateway), &request(anonymous()), &clock)).expect("a catalog");
    block_on(cache.refresh_if_due(&CatalogLoader::new(&codex), &request(anonymous()), &clock)).expect("a catalog");

    assert_eq!(gateway.calls(), 1);
    assert_eq!(codex.calls(), 1, "another route describes other models");
}

#[test]
fn a_list_that_moves_is_asked_again_and_a_fixed_one_never_is() {
    let moving = RouteCatalog::new(ProviderId::Gateway, Some(Duration::from_secs(60)));
    let fixed = RouteCatalog::new(ProviderId::Gateway, None);
    let clock = FixedClock::new();

    for (source, expected) in [(&moving, 2), (&fixed, 1)] {
        let loader = CatalogLoader::new(source);
        let mut cache = CatalogCapabilities::new();
        block_on(cache.refresh_if_due(&loader, &request(anonymous()), &clock)).expect("a catalog");
        block_on(cache.refresh_if_due(&loader, &request(anonymous()), &clock)).expect("a catalog");
        assert_eq!(source.calls(), 1, "nothing has expired yet");

        clock.advance(Duration::from_secs(60));
        block_on(cache.refresh_if_due(&loader, &request(anonymous()), &clock)).expect("a catalog");
        assert_eq!(source.calls(), expected);
    }
}

#[test]
fn a_catalog_somebody_else_fetched_is_taken_at_its_word() {
    let source = RouteCatalog::new(ProviderId::Gateway, None);
    let loader = CatalogLoader::new(&source);
    let clock = FixedClock::new();
    let mut cache = CatalogCapabilities::new();

    cache.adopt(vec![catalog_entry()], ProviderId::Gateway, anonymous(), &clock);
    block_on(cache.refresh_if_due(&loader, &request(anonymous()), &clock)).expect("a catalog");

    assert_eq!(source.calls(), 0, "it was already fetched");
    assert!(
        CapabilityResolver::available(&cache, &model("rust/provider-model"))
            .features()
            .vision
    );
}

#[test]
fn a_catalog_fetched_for_another_credential_is_dropped_rather_than_left_answering() {
    let sink = Arc::new(CapturingTraceSink::new());
    let source = FakeCatalog::new(Outcome::Ready);
    let loader = CatalogLoader::new(&source);
    let clock = FixedClock::new();
    let mut cache = CatalogCapabilities::new().with_tracer(Tracer::disabled().with_sink(sink.clone()));
    block_on(cache.refresh_if_due(&loader, &request(anonymous()), &clock)).expect("a catalog");
    assert!(cache.entries().is_some());

    *source.outcome.lock().expect("no panicking test") = Outcome::Unavailable;
    let credential = Credential::new("rust-fixture-key").expect("a credential");
    let access = catalog_access_for_credential(Some(CredentialSource::AiGatewayApiKey), &credential, None);
    block_on(cache.refresh_if_due(&loader, &request(access), &clock)).expect("the name answers");

    assert!(
        cache.entries().is_none(),
        "a public list must not answer for an authenticated one"
    );
    let written = sink.written();
    assert!(
        written.contains("dropping model catalog after access changed entries=1"),
        "{written}"
    );
}

#[test]
fn asking_what_is_already_known_never_reaches_the_gateway() {
    let source = FakeCatalog::new(Outcome::Ready);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new();
    let clock = FixedClock::new();

    let cold = CapabilityResolver::available(&cache, &model("rust/provider-model"));
    assert_eq!(source.calls(), 0);
    assert_eq!(cold.context_window(), None);
    assert_eq!(cold.max_output_tokens(), None);

    block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("rust/provider-model"))).expect("a catalog");

    let warm = CapabilityResolver::available(&cache, &model("rust/provider-model"));
    assert_eq!(source.calls(), 1);
    assert_eq!(warm.context_window().map(NonZero::get), Some(256_000));
    assert_eq!(warm.max_output_tokens().map(NonZero::get), Some(32_000));
}

#[test]
fn a_lookup_the_caller_walked_away_from_is_asked_again_next_time() {
    let source = FakeCatalog::new(Outcome::Cancelled);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new();
    let clock = FixedClock::new();

    assert_eq!(
        block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("rust/provider-model"))),
        Err(CancelledError)
    );
    assert!(cache.entries().is_none());

    source.becomes_ready();
    let capabilities = block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("rust/provider-model")))
        .expect("a catalog");
    assert!(capabilities.features().vision);
}

#[test]
fn what_the_catalog_says_beats_what_the_name_suggests() {
    let source = FakeCatalog::new(Outcome::Ready);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new();
    let clock = FixedClock::new();

    let capabilities = block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("rust/provider-model")))
        .expect("a catalog");
    assert!(capabilities.features().vision);
    assert!(capabilities.features().file_input);
    assert_eq!(capabilities.context_window().map(NonZero::get), Some(256_000));
    assert_eq!(capabilities.max_output_tokens().map(NonZero::get), Some(32_000));

    let missing =
        block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("zai/glm-4.6"))).expect("a catalog");
    assert!(!missing.features().fast_mode);
    assert!(!missing.features().vision);
}

#[test]
fn a_refused_credential_still_yields_a_catalog_to_answer_from() {
    let source = FakeCatalog::new(Outcome::RejectedThenReady);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new();
    let clock = FixedClock::new();
    let credential = Credential::new("rust-fixture-key").expect("a credential");
    let access = catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );

    let capabilities =
        block_on(cache.lookup(&loader, &request(access), &clock, &model("rust/provider-model"))).expect("a catalog");

    assert_eq!(source.calls(), 2);
    assert!(*source.saw_authenticated.lock().expect("no panicking test"));
    assert!(*source.saw_public_retry.lock().expect("no panicking test"));
    assert!(capabilities.features().vision);
}

#[test]
fn a_gateway_that_could_not_be_reached_is_not_asked_again_every_turn() {
    let source = FakeCatalog::new(Outcome::Unavailable);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new();
    let clock = FixedClock::new();

    let capabilities = block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("zai/glm-4.6")))
        .expect("the name still answers");
    assert!(!capabilities.features().fast_mode);

    source.becomes_ready();
    let cached = block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("rust/provider-model")))
        .expect("the name still answers");
    assert!(!cached.features().vision);
    assert_eq!(source.calls(), 1, "a failed catalog is remembered as failed");
}

#[test]
fn every_way_a_lookup_can_end_says_which_one_it_was() {
    let sink = Arc::new(CapturingTraceSink::new());
    let source = FakeCatalog::new(Outcome::Unavailable);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new().with_tracer(Tracer::disabled().with_sink(sink.clone()));
    let clock = FixedClock::new();

    block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("zai/glm-4.6")))
        .expect("the name still answers");
    block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("zai/glm-4.6")))
        .expect("the name still answers");

    let written = sink.written();
    assert!(
        written.contains("model catalog refresh failed category=transport retained=false"),
        "{written}"
    );
    assert!(
        written.contains("model catalog lookup outcome=cache_failed model=zai/glm-4.6"),
        "{written}"
    );
}

#[test]
fn a_cache_handed_out_as_a_resolver_answers_without_fetching() {
    let source = FakeCatalog::new(Outcome::Ready);
    let loader = CatalogLoader::new(&source);
    let mut cache = CatalogCapabilities::new();
    let clock = FixedClock::new();
    block_on(cache.lookup(&loader, &request(anonymous()), &clock, &model("rust/provider-model"))).expect("a catalog");

    let resolver: &dyn CapabilityResolver = &cache;
    assert!(
        resolver
            .resolve(&model("rust/provider-model"))
            .expect("a cached catalog cannot be cancelled")
            .features()
            .vision
    );
    assert_eq!(source.calls(), 1);
}
