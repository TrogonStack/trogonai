use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use trogonai_harness_auth::credentials::{catalog_access_after_refresh_failure, catalog_access_for_credential};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{HttpStatus, ReasoningEffort};

use super::*;
use crate::compaction_trace::SessionTraceJournal;
use crate::diagnostics::SessionDiagnostics;

fn model(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a model id")
}

fn entry(raw: &str) -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: model(raw),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: false,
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

fn public() -> CatalogAccess<'static> {
    CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential)
}

fn runtime(clock: &Arc<FixedClock>) -> ModelCacheRuntime {
    ModelCacheRuntime::new("/v1/models", Arc::clone(clock) as Arc<dyn Clock>)
}

#[derive(Clone)]
enum Answer {
    Catalog(Vec<CatalogEntry>),
    Failure(CatalogFailure),
}

struct ScriptedSource {
    answers: Mutex<Vec<Answer>>,
    calls: AtomicUsize,
    accesses: Mutex<Vec<AccessMetadata>>,
}

impl ScriptedSource {
    fn new(answers: impl IntoIterator<Item = Answer>) -> Self {
        let mut answers: Vec<_> = answers.into_iter().collect();
        answers.reverse();
        Self {
            answers: Mutex::new(answers),
            calls: AtomicUsize::new(0),
            accesses: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }
}

impl ModelCatalogSource for ScriptedSource {
    fn fetch(&self, request: &CatalogRequest<'_>, _cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        self.accesses
            .lock()
            .expect("access probe poisoned")
            .push(AccessMetadata::of(request.access));
        match self
            .answers
            .lock()
            .expect("answer probe poisoned")
            .pop()
            .expect("a scripted answer")
        {
            Answer::Catalog(catalog) => Ok(catalog),
            Answer::Failure(failure) => Err(failure),
        }
    }
}

fn ready_with_public_catalog(runtime: &mut ModelCacheRuntime, id: &str, failure: Option<CatalogFailure>) {
    let (lock, _) = &*runtime.shared;
    let mut shared = lock.lock().expect("cache poisoned");
    shared.catalog = vec![entry(id)];
    shared.outcome = CacheOutcome {
        loaded: Some(Provenance {
            access: AccessMetadata::of(public()),
            anonymous_fallback_used: false,
            fallback_failure: None,
        }),
        last_failure: failure.map(|failure| FailedOutcome {
            access: AccessMetadata::of(public()),
            anonymous_fallback_used: false,
            failure,
        }),
    };
    shared.state = ModelCacheState::Ready;
    shared.requested_access = Some(AccessMetadata::of(public()));
}

fn transport_failure() -> CatalogFailure {
    CatalogFailure {
        category: FailureCategory::Transport,
        http_status: None,
        retryable: true,
    }
}

#[test]
fn a_clean_empty_refresh_clears_an_old_failure_and_keeps_the_catalog() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    ready_with_public_catalog(&mut cache, "public/original", Some(transport_failure()));
    cache.reset();

    let source = ScriptedSource::new([Answer::Catalog(Vec::new())]);
    cache.load_cooperative(&source, public());

    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/original")]));
    assert!(cache.outcome().last_failure.is_none());
}

#[test]
fn a_ready_catalog_retries_after_a_retryable_fallback_failure() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    ready_with_public_catalog(&mut cache, "public/original", Some(transport_failure()));
    clock.advance(RETRY_DELAY);
    let source = ScriptedSource::new([Answer::Catalog(vec![entry("public/refreshed")])]);

    cache.load_cooperative(&source, public());

    assert_eq!(source.calls(), 1);
    assert_eq!(
        cache.catalog_model_completion("public/refreshed"),
        Some(model("public/refreshed"))
    );
    assert!(cache.outcome().last_failure.is_none());
}

#[test]
fn rejected_credentials_project_anonymous_fallback_provenance() {
    for status in [401, 403] {
        let clock = Arc::new(FixedClock::new());
        let mut cache = runtime(&clock);
        let source = ScriptedSource::new([
            Answer::Failure(CatalogFailure {
                category: FailureCategory::Authentication,
                http_status: Some(HttpStatus::new(status)),
                retryable: false,
            }),
            Answer::Catalog(vec![entry("public/fallback")]),
        ]);
        let credential = Credential::new("r-rejected01").expect("credential");
        let access = catalog_access_for_credential(
            Some(CredentialSource::AiGatewayApiKey),
            &credential,
            Some("rust-fixture-team"),
        );

        cache.load_cooperative(&source, access);
        cache.open_menu();

        assert_eq!(source.calls(), 2);
        assert_eq!(
            cache.menu.catalog_state.public_only_reason,
            Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected)
        );
        assert!(cache.menu.catalog_state.private_models_hidden);
        assert_eq!(
            cache.menu.catalog_state.failure,
            Some(ModelMenuFailure {
                category: FailureCategory::Authentication,
                retryable: false,
            })
        );
    }
}

#[test]
fn configured_profile_catalog_source_survives_picker_projection() {
    let credential = Credential::new("configured-provider-credential").expect("credential");
    let access = catalog_access_for_credential(Some(CredentialSource::Configured), &credential, None);
    let state = model_menu_catalog_state(CacheOutcome {
        loaded: Some(Provenance {
            access: AccessMetadata::of(access),
            anonymous_fallback_used: false,
            fallback_failure: None,
        }),
        last_failure: None,
    });

    assert_eq!(state.source, Some(CredentialSource::Configured));
    assert_eq!(state.access_level, Some(AccessLevel::Authenticated));
    assert!(!state.private_models_hidden);
}

#[test]
fn authentication_refresh_failure_preserves_the_last_public_catalog() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    ready_with_public_catalog(&mut cache, "public/original", None);
    cache.reset();
    let source = ScriptedSource::new([
        Answer::Failure(CatalogFailure {
            category: FailureCategory::Authentication,
            http_status: Some(HttpStatus::new(403)),
            retryable: false,
        }),
        Answer::Catalog(Vec::new()),
    ]);
    let credential = Credential::new("r-rejected01").expect("credential");
    let access = catalog_access_for_credential(
        Some(CredentialSource::AiGatewayApiKey),
        &credential,
        Some("rust-fixture-team"),
    );

    cache.load_cooperative(&source, access);

    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/original")]));
    assert_eq!(
        cache.outcome().last_failure.map(|failed| failed.failure.category),
        Some(FailureCategory::Authentication)
    );
}

#[test]
fn effective_access_changes_refetch_the_catalog() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let source = ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Catalog(vec![entry("private/team-a")]),
        Answer::Catalog(vec![entry("private/team-b")]),
    ]);
    let credential = Credential::new("r-team01").expect("credential");

    cache.load_cooperative(&source, public());
    cache.reset();
    cache.load_cooperative(
        &source,
        catalog_access_for_credential(Some(CredentialSource::AiGatewayApiKey), &credential, Some("team_a")),
    );
    cache.reset();
    cache.load_cooperative(
        &source,
        catalog_access_for_credential(Some(CredentialSource::AiGatewayApiKey), &credential, Some("team_b")),
    );

    assert_eq!(source.calls(), 3);
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("private/team-b")]));
}

#[test]
fn authenticated_catalog_is_replaced_after_access_downgrades() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let source = ScriptedSource::new([
        Answer::Catalog(vec![entry("private/team-model")]),
        Answer::Catalog(vec![entry("public/base-model")]),
    ]);
    let credential = Credential::new("login-token").expect("credential");
    let authenticated = catalog_access_for_credential(
        Some(CredentialSource::TrogonaiLogin),
        &credential,
        Some("rust-fixture-team"),
    );

    cache.load_cooperative(&source, authenticated);
    cache.load_cooperative(
        &source,
        CatalogAccess::PublicOnly(CatalogPublicOnly::TrogonaiLoginRefreshRequired),
    );

    assert!(cache.catalog_model_completion("private/team-model").is_none());
    assert_eq!(
        cache.catalog_model_completion("public/base-model"),
        Some(model("public/base-model"))
    );
}

#[test]
fn a_public_catalog_is_reused_when_only_its_reason_changes() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let source = ScriptedSource::new([Answer::Catalog(vec![entry("public/base-model")])]);

    cache.load_cooperative(
        &source,
        CatalogAccess::PublicOnly(CatalogPublicOnly::TrogonaiLoginRefreshRequired),
    );
    cache.load_cooperative(
        &source,
        catalog_access_after_refresh_failure(CredentialSource::TrogonaiLogin),
    );

    assert_eq!(source.calls(), 1);
    assert_eq!(
        cache
            .outcome()
            .loaded
            .and_then(|loaded| loaded.access.public_only_reason),
        Some(CatalogPublicOnlyReason::CredentialRefreshFailed)
    );
}

struct StaleSource {
    started: AtomicBool,
    cancelled: AtomicBool,
}

impl ModelCatalogSource for StaleSource {
    fn fetch(&self, _request: &CatalogRequest<'_>, cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        self.started.store(true, Ordering::Release);
        while !cancel.is_cancelled() {
            std::thread::yield_now();
        }
        self.cancelled.store(true, Ordering::Release);
        Ok(vec![entry("public/stale")])
    }
}

struct DelayedSource {
    release: AtomicBool,
}

impl ModelCatalogSource for DelayedSource {
    fn fetch(&self, _request: &CatalogRequest<'_>, _cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        while !self.release.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let mut catalog_entry = entry("provider/new-reasoning-model");
        catalog_entry.has_reasoning = true;
        catalog_entry.reasoning_efforts = vec!["future-tier".parse().expect("a reasoning effort")];
        Ok(vec![catalog_entry])
    }
}

#[test]
fn an_access_change_joins_a_stale_load_before_new_publication() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let stale = Arc::new(StaleSource {
        started: AtomicBool::new(false),
        cancelled: AtomicBool::new(false),
    });
    cache.start_warmup(stale.clone(), public());
    while !stale.started.load(Ordering::Acquire) {
        std::thread::yield_now();
    }

    cache.reset();

    assert!(stale.cancelled.load(Ordering::Acquire));
    let current = ScriptedSource::new([Answer::Catalog(vec![entry("private/current")])]);
    let credential = Credential::new("current-key").expect("credential");
    cache.load_cooperative(
        &current,
        catalog_access_for_credential(
            Some(CredentialSource::AiGatewayApiKey),
            &credential,
            Some("team_current"),
        ),
    );
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("private/current")]));
}

#[test]
fn menu_filters_without_changing_catalog_order() {
    let mut menu = ModelMenu {
        active: true,
        load_state: ModelMenuLoadState::Ready,
        items: [
            "openai/gpt-5",
            "anthropic/claude-opus-4.8",
            "private/blue-hornbill",
            "standalone",
        ]
        .into_iter()
        .map(|id| ModelMenuItem {
            id: model(id),
            capabilities: Capabilities::for_model(id),
        })
        .collect(),
        ..ModelMenu::default()
    };

    menu.set_query("BLUE");
    assert_eq!(menu.filtered_item_count(), 1);
    assert_eq!(
        menu.item_at(0).map(|item| item.id.as_str()),
        Some("private/blue-hornbill")
    );
    menu.set_query("");
    assert!(menu.move_provider(MenuStep::Next));
    assert_eq!(menu.provider_filter(), ModelProviderFilter::Anthropic);
    assert!(menu.move_provider(MenuStep::Previous));
    menu.provider_index = ModelProviderFilter::Others as usize;
    assert_eq!(menu.filtered_item_count(), 2);
    menu.provider_index = ModelProviderFilter::All as usize;
    assert!(menu.move_visible_items(MenuStep::Previous, 2));
    assert_eq!(menu.selected_index, 3);
    assert_eq!(menu.window_start, 2);
    assert_eq!(menu.selected_model(), Some(model("standalone")));
}

fn staged_item(id: &str, efforts: &[&str], fast_mode: bool) -> ModelMenuItem {
    let metadata = trogonai_harness_gateway::GatewayMetadata {
        reasoning: trogonai_harness_gateway::Reasoning::declared(
            !efforts.is_empty(),
            trogonai_harness_gateway::ReasoningEfforts::new(
                efforts.iter().map(|effort| effort.parse().expect("an effort name")),
            ),
        ),
        features: trogonai_harness_gateway::ModelFeatures {
            fast_mode,
            ..trogonai_harness_gateway::ModelFeatures::default()
        },
        ..trogonai_harness_gateway::GatewayMetadata::default()
    };
    ModelMenuItem {
        id: model(id),
        capabilities: Capabilities::resolve(id, Some(&metadata)),
    }
}

fn open_menu_on(items: Vec<ModelMenuItem>) -> ModelMenu {
    ModelMenu {
        active: true,
        load_state: ModelMenuLoadState::Ready,
        items,
        ..ModelMenu::default()
    }
}

fn named(effort: &str) -> ReasoningEffort {
    effort.parse().expect("an effort name")
}

fn showing_labels(menu: &ModelMenu) -> (ModelPickerStage, Vec<String>, usize) {
    let view = menu.options_view().expect("an option question is showing");
    (
        view.stage,
        view.labels.iter().map(|label| (*label).to_owned()).collect(),
        view.selected_index,
    )
}

#[test]
fn effort_only_accepts_the_filtered_highlight_while_staged_models_keep_exact_queries() {
    for (query, expected) in [("high", "xhigh"), ("default", "provider-default")] {
        let mut menu = ModelMenu::default();
        menu.open_effort(
            model("vendor/current"),
            vec![
                ReasoningEffort::Auto,
                named("high"),
                named("xhigh"),
                named("provider-default"),
            ],
            ReasoningEffort::Auto,
            true,
        );
        menu.set_query(query);
        assert!(menu.move_visible_items(MenuStep::Next, 20));
        let view = menu.options_view().unwrap();
        assert_eq!(view.labels[view.selected_index], expected);
        assert_eq!(view.current, Some("default"));
        assert_eq!(
            menu.accept(),
            ModelMenuStep::Chosen(ModelMenuChoice::EffortOnly {
                model: model("vendor/current"),
                effort: named(expected),
            })
        );
    }
    let mut menu = open_menu_on(vec![staged_item("vendor/staged", &["high", "xhigh"], false)]);
    assert_eq!(menu.accept(), ModelMenuStep::Advanced);
    menu.set_query("high");
    assert!(menu.move_visible_items(MenuStep::Next, 20));
    assert_eq!(menu.options_view().unwrap().selected_index, 1);
    assert_eq!(
        menu.accept(),
        ModelMenuStep::Chosen(ModelMenuChoice::WithOptions {
            model: model("vendor/staged"),
            effort: Some(named("high")),
            fast_mode: None,
        })
    );
}

#[test]
fn a_model_with_effort_and_fast_choices_asks_both_before_anything_is_chosen() {
    let mut menu = open_menu_on(vec![staged_item("vendor/staged", &["high", "xhigh"], true)]);

    assert_eq!(menu.accept(), ModelMenuStep::Advanced);
    assert_eq!(menu.stage(), ModelPickerStage::Effort);
    assert_eq!(
        showing_labels(&menu),
        (
            ModelPickerStage::Effort,
            vec!["default".to_owned(), "high".to_owned(), "xhigh".to_owned()],
            0
        )
    );
    assert!(menu.move_visible_items(MenuStep::Previous, 20));
    assert_eq!(menu.accept(), ModelMenuStep::Advanced);

    assert_eq!(
        showing_labels(&menu),
        (ModelPickerStage::Fast, vec!["normal".to_owned(), "fast".to_owned()], 1),
        "Fast opens highlighted, as the /model stage does"
    );
    assert!(menu.move_visible_items(MenuStep::Next, 20));
    assert_eq!(
        menu.accept(),
        ModelMenuStep::Chosen(ModelMenuChoice::WithOptions {
            model: model("vendor/staged"),
            effort: Some(named("xhigh")),
            fast_mode: Some(false),
        })
    );
}

#[test]
fn a_model_without_choices_is_chosen_in_one_step() {
    let mut menu = open_menu_on(vec![staged_item("vendor/plain", &[], false)]);

    assert_eq!(
        menu.accept(),
        ModelMenuStep::Chosen(ModelMenuChoice::ModelOnly(model("vendor/plain")))
    );
    assert!(menu.options_view().is_none());
}

#[test]
fn a_fast_only_model_skips_the_effort_question_and_an_effort_only_model_skips_fast() {
    let mut fast_only = open_menu_on(vec![staged_item("vendor/quick", &[], true)]);
    assert_eq!(fast_only.accept(), ModelMenuStep::Advanced);
    assert_eq!(fast_only.stage(), ModelPickerStage::Fast);
    assert_eq!(
        fast_only.accept(),
        ModelMenuStep::Chosen(ModelMenuChoice::WithOptions {
            model: model("vendor/quick"),
            effort: None,
            fast_mode: Some(true),
        })
    );

    let mut effort_only = open_menu_on(vec![staged_item("vendor/deep", &["high"], false)]);
    assert_eq!(effort_only.accept(), ModelMenuStep::Advanced);
    effort_only.set_query("high");
    assert_eq!(
        effort_only.accept(),
        ModelMenuStep::Chosen(ModelMenuChoice::WithOptions {
            model: model("vendor/deep"),
            effort: Some(named("high")),
            fast_mode: None,
        })
    );
}

#[test]
fn option_queries_filter_their_own_choices_and_leave_the_model_filter_alone() {
    let mut menu = open_menu_on(vec![
        staged_item("vendor/other", &[], false),
        staged_item("vendor/staged", &["high", "xhigh"], true),
    ]);
    menu.set_query("staged");
    assert_eq!(menu.accept(), ModelMenuStep::Advanced);
    assert_eq!(menu.query(), "");

    menu.set_query("xh");
    assert_eq!(
        showing_labels(&menu),
        (ModelPickerStage::Effort, vec!["xhigh".to_owned()], 0)
    );
    menu.set_query("nothing");
    assert_eq!(menu.accept(), ModelMenuStep::NothingSelected);
    assert_eq!(menu.stage(), ModelPickerStage::Effort);
    menu.set_query("xhigh");
    assert_eq!(menu.accept(), ModelMenuStep::Advanced);

    menu.set_query("norm");
    assert_eq!(
        showing_labels(&menu),
        (ModelPickerStage::Fast, vec!["normal".to_owned()], 0)
    );
    assert!(!menu.move_provider(MenuStep::Next));

    assert!(menu.step_back());
    assert_eq!(
        showing_labels(&menu),
        (
            ModelPickerStage::Effort,
            vec!["default".to_owned(), "high".to_owned(), "xhigh".to_owned()],
            2
        ),
        "stepping back lands on the effort already answered"
    );
    assert!(menu.step_back());
    assert_eq!(menu.stage(), ModelPickerStage::Model);
    assert_eq!(menu.query(), "staged");
    assert_eq!(menu.selected_model(), Some(model("vendor/staged")));
    assert!(!menu.step_back());
}

#[test]
fn closing_the_menu_part_way_forgets_the_pending_choice() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let mut staged = entry("vendor/staged");
    staged.has_reasoning = true;
    staged.reasoning_efforts = vec![named("high")];
    staged.supports_fast_mode = true;
    cache.adopt_owned_catalog(public(), vec![staged]);
    cache.open_menu();
    assert_eq!(cache.menu.accept(), ModelMenuStep::Advanced);
    assert_eq!(cache.menu.accept(), ModelMenuStep::Advanced);
    assert_eq!(cache.menu.stage(), ModelPickerStage::Fast);

    cache.close_menu();
    cache.open_menu();

    assert_eq!(cache.menu.stage(), ModelPickerStage::Model);
    assert!(cache.menu.options_view().is_none());
}

#[test]
fn completion_hydrates_an_open_menu_and_reports_once() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let source = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("openai/gpt-5")])]));
    cache.start_warmup(source, public());
    cache.open_menu();

    while cache.is_loading() {
        std::thread::yield_now();
    }

    assert!(cache.poll_load_transition());
    assert_eq!(cache.menu.load_state, ModelMenuLoadState::Ready);
    assert_eq!(cache.menu.items.len(), 1);
    assert!(!cache.poll_load_transition());
}

#[test]
fn a_warm_catalog_publishes_metadata_snapshot_and_filtered_completions() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let mut openai = entry("openai/gpt-5");
    openai.has_tool_use = true;
    openai.has_reasoning = true;
    openai.has_vision = true;
    openai.has_file_input = true;
    openai.has_web_search = true;
    openai.has_explicit_caching = true;
    openai.has_implicit_caching = true;
    openai.context_window = 256_000;
    openai.max_tokens = 32_000;
    let source = ScriptedSource::new([Answer::Catalog(vec![
        openai,
        entry("anthropic/claude-opus-4"),
        entry("private/blue-hornbill"),
    ])]);

    cache.load_cooperative(&source, public());

    assert_eq!(
        cache.snapshot_cached_model_ids(),
        Some(vec![
            model("openai/gpt-5"),
            model("anthropic/claude-opus-4"),
            model("private/blue-hornbill"),
        ])
    );
    let metadata = cache
        .metadata_for_model(&model("openai/gpt-5"))
        .expect("catalog metadata");
    assert!(metadata.features.tool_use);
    assert!(metadata.features.vision);
    assert_eq!(metadata.context_window.map(|limit| limit.get()), Some(256_000));
    assert_eq!(
        cache.model_completions("OPUS", 2),
        vec![model("anthropic/claude-opus-4")]
    );
    assert_eq!(
        cache.catalog_model_completion("private/blue-hornbill"),
        Some(model("private/blue-hornbill"))
    );
    assert!(cache.catalog_model_completion("private/blue").is_none());
}

#[test]
fn a_failed_load_marks_the_cache_and_open_menu_failed() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let source = ScriptedSource::new([Answer::Failure(transport_failure())]);

    cache.load_cooperative(&source, public());
    cache.open_menu();

    assert!(cache.is_failed());
    assert_eq!(cache.menu.load_state, ModelMenuLoadState::Failed);
    assert_eq!(
        cache.menu.catalog_state.failure,
        Some(ModelMenuFailure {
            category: FailureCategory::Transport,
            retryable: true,
        })
    );
}

#[test]
fn request_resolution_distinguishes_ready_miss_failure_idle_and_cancellation() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let mut catalog_entry = entry("provider/new-reasoning-model");
    catalog_entry.has_reasoning = true;
    catalog_entry.reasoning_efforts = vec!["future-tier".parse().expect("a reasoning effort")];
    let source = ScriptedSource::new([Answer::Catalog(vec![catalog_entry])]);
    cache.load_cooperative(&source, public());

    let ready = CapabilityResolver::resolve(&cache, &model("provider/new-reasoning-model")).expect("ready");
    let future_tier: ReasoningEffort = "future-tier".parse().expect("a reasoning effort");
    assert!(ready.reasoning().allows(&future_tier));
    let missing = CapabilityResolver::resolve(&cache, &model("zai/glm-5.2")).expect("a miss uses local policy");
    assert!(!missing.features().fast_mode);

    cache.reset();
    assert!(CapabilityResolver::resolve(&cache, &model("zai/glm-5.2")).is_ok());

    let (lock, _) = &*cache.shared;
    lock.lock().expect("cache poisoned").state = ModelCacheState::Loading;
    cache.cancel.cancel();
    assert_eq!(
        CapabilityResolver::resolve(&cache, &model("provider/new-reasoning-model")),
        Err(CancelledError)
    );
}

#[test]
fn request_resolution_waits_for_a_loading_catalog_to_become_ready() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let source = Arc::new(DelayedSource {
        release: AtomicBool::new(false),
    });
    cache.start_warmup(source.clone(), public());

    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(5));
            source.release.store(true, Ordering::Release);
        });

        let resolved = CapabilityResolver::resolve(&cache, &model("provider/new-reasoning-model"))
            .expect("the loading catalog becomes ready");
        let future_tier: ReasoningEffort = "future-tier".parse().expect("a reasoning effort");
        assert!(resolved.reasoning().allows(&future_tier));
    });
}

#[test]
fn provider_tabs_hide_when_the_catalog_has_only_one_named_provider() {
    let items = [ModelMenuItem {
        id: model("anthropic/claude-opus-4"),
        capabilities: Capabilities::for_model("anthropic/claude-opus-4"),
    }];
    assert!(model_provider_filter_available(&items, ModelProviderFilter::All));
    assert!(!model_provider_filter_available(&items, ModelProviderFilter::Anthropic));
    assert!(!model_provider_filter_available(&items, ModelProviderFilter::OpenAi));
}

#[test]
fn provider_tab_moves_skip_empty_tabs() {
    let mut menu = ModelMenu {
        active: true,
        load_state: ModelMenuLoadState::Ready,
        items: [ModelMenuItem {
            id: model("anthropic/claude-opus-4"),
            capabilities: Capabilities::for_model("anthropic/claude-opus-4"),
        }]
        .into_iter()
        .collect(),
        ..ModelMenu::default()
    };
    assert!(!menu.move_provider(MenuStep::Next));
    menu.items.push(ModelMenuItem {
        id: model("openai/gpt-5"),
        capabilities: Capabilities::for_model("openai/gpt-5"),
    });
    assert!(menu.move_provider(MenuStep::Next));
    assert_eq!(menu.provider_filter(), ModelProviderFilter::Anthropic);
}

#[test]
fn provider_changes_discard_public_catalog_fallback() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    ready_with_public_catalog(&mut cache, "public/original", None);
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/original")]));

    cache.reset();
    {
        let (lock, _) = &*cache.shared;
        let shared = lock.lock().expect("cache poisoned");
        assert_eq!(shared.catalog.len(), 1);
    }
    assert!(cache.outcome().loaded.is_some());

    cache.reset_for_provider_change();
    {
        let (lock, _) = &*cache.shared;
        let shared = lock.lock().expect("cache poisoned");
        assert!(shared.catalog.is_empty());
    }
    assert!(cache.outcome().loaded.is_none());
    assert!(!cache.is_loading());
}

#[test]
fn adopt_owned_catalog_publishes_without_fetching() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    cache.adopt_owned_catalog(public(), vec![entry("private/adopted")]);

    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("private/adopted")]));
    assert!(cache.outcome().loaded.is_some());
    assert!(!cache.is_failed());
    assert!(cache.poll_load_transition());
}

#[test]
fn model_cache_records_loads_and_lookup_misses_for_the_trace_report() {
    let clock = Arc::new(FixedClock::new());
    let journal = SessionTraceJournal::new(SessionDiagnostics::new());
    let cache = runtime(&clock).with_trail(CatalogTrail::new(
        Arc::clone(&journal) as Arc<dyn trogonai_harness_gateway::ModelCatalogJournal>,
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let mut cache = cache;
    cache.adopt_owned_catalog(public(), vec![entry("private/adopted")]);
    cache.resolve(&model("private/adopted")).expect("resolves");
    cache.resolve(&model("private/missing")).expect("resolves");

    let diagnostics = journal.lock();
    let events = diagnostics.model_catalog_events();
    assert_eq!(events.len(), 2, "a hit records nothing");
    assert_eq!(events[0].detail(), "outcome=adopted entries=1");
    assert_eq!(events[1].detail(), "outcome=missing_entry model=private/missing");
    assert!(!events[1].failed());
}

#[test]
fn model_cache_trace_snapshot_names_state_entries_and_the_last_failure() {
    let clock = Arc::new(FixedClock::new());
    let cache = runtime(&clock);
    assert_eq!(cache.trace_snapshot().state, "idle");

    cache.mark_failed(FailedOutcome {
        access: AccessMetadata::of(public()),
        anonymous_fallback_used: true,
        failure: CatalogFailure {
            category: FailureCategory::Transport,
            http_status: Some(HttpStatus::new(503)),
            retryable: true,
        },
    });

    let snapshot = cache.trace_snapshot();
    assert_eq!(snapshot.state, "failed");
    assert_eq!(snapshot.entries, 0);
    let failure = snapshot.failure.expect("the failure is kept");
    assert_eq!(failure.category, FailureCategory::Transport);
    assert!(failure.retryable && failure.anonymous_fallback);
    assert_eq!(failure.http_status, Some(HttpStatus::new(503)));
}

const CATALOG_STALE_AFTER: Duration = Duration::from_secs(300);

struct Expiring<S>(Arc<S>);

impl<S: ModelCatalogSource> ModelCatalogSource for Expiring<S> {
    fn fetch(&self, request: &CatalogRequest<'_>, cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        self.0.fetch(request, cancel)
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(CATALOG_STALE_AFTER)
    }
}

struct GatedSource {
    calls: AtomicUsize,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl ModelCatalogSource for GatedSource {
    fn fetch(&self, _request: &CatalogRequest<'_>, _cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        let _ = self.release.lock().expect("gate poisoned").recv();
        Ok(vec![entry("public/refreshed")])
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(CATALOG_STALE_AFTER)
    }
}

fn settle(cache: &mut ModelCacheRuntime) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !cache.poll_load_transition() {
        assert!(std::time::Instant::now() < deadline, "no load settled");
        std::thread::yield_now();
    }
}

fn warmed(clock: &Arc<FixedClock>, source: &Arc<ScriptedSource>) -> ModelCacheRuntime {
    let mut cache = runtime(clock);
    cache.start_warmup(Arc::new(Expiring(Arc::clone(source))), public());
    settle(&mut cache);
    cache
}

#[test]
fn load_status_tracks_a_ready_refresh_after_notifications_are_consumed() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    cache.adopt_owned_catalog(public(), vec![entry("public/original")]);
    assert!(cache.poll_load_transition());
    assert!(!cache.in_flight());
    clock.advance(CATALOG_STALE_AFTER);
    let (release, gate) = std::sync::mpsc::channel();
    let source = Arc::new(GatedSource {
        calls: AtomicUsize::new(0),
        release: Mutex::new(gate),
    });
    cache.revalidate(source.clone(), public());
    assert!(cache.in_flight());
    assert!(!cache.is_loading());
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/original")]));
    assert!(!cache.poll_load_transition());
    release.send(()).unwrap();
    settle(&mut cache);
    assert_eq!(source.calls.load(Ordering::Acquire), 1);
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/refreshed")]));
    assert!(!cache.poll_load_transition());
    assert!(!cache.in_flight());
}

#[test]
fn a_failed_catalog_retry_keeps_its_failed_state_until_it_settles() {
    let clock = Arc::new(FixedClock::new());
    let mut cache = runtime(&clock);
    let failed = Arc::new(ScriptedSource::new([Answer::Failure(transport_failure())]));
    cache.start_warmup(failed, public());
    settle(&mut cache);
    assert!(cache.is_failed());
    clock.advance(BACKOFF_BASE);
    let (release, gate) = std::sync::mpsc::channel();
    let gated = Arc::new(GatedSource {
        calls: AtomicUsize::new(0),
        release: Mutex::new(gate),
    });
    cache.start_warmup(gated, public());
    let remains_failed = cache.is_failed();
    drop(release);
    settle(&mut cache);
    assert!(remains_failed, "a retry must not masquerade as a first catalog load");
}

struct ObservedClock {
    fixed: FixedClock,
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Clock for ObservedClock {
    fn now(&self) -> std::time::SystemTime {
        self.fixed.now()
    }
    fn elapsed(&self) -> Duration {
        let elapsed = self.fixed.elapsed();
        if let Some(entered) = self.entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        elapsed
    }
}

struct LimitedSource(GatedSource);

impl ModelCatalogSource for LimitedSource {
    fn fetch(&self, request: &CatalogRequest<'_>, cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        let mut entries = self.0.fetch(request, cancel)?;
        entries[0].context_window = 65_536;
        entries[0].max_tokens = 65_536;
        Ok(entries)
    }
}

fn retrying_catalog(clock: Arc<ObservedClock>) -> (ModelCacheRuntime, std::sync::mpsc::Sender<()>) {
    let mut cache = ModelCacheRuntime::new("/v1/models", Arc::clone(&clock) as Arc<dyn Clock>);
    cache.start_warmup(
        Arc::new(ScriptedSource::new([Answer::Failure(transport_failure())])),
        public(),
    );
    settle(&mut cache);
    clock.fixed.advance(BACKOFF_BASE);
    let (release, gate) = std::sync::mpsc::channel();
    cache.start_warmup(
        Arc::new(LimitedSource(GatedSource {
            calls: AtomicUsize::new(0),
            release: Mutex::new(gate),
        })),
        public(),
    );
    (cache, release)
}

#[test]
fn a_request_uses_a_failed_catalog_retry_that_finishes_within_its_wait() {
    let clock = Arc::new(ObservedClock {
        fixed: FixedClock::new(),
        entered: Mutex::new(None),
    });
    let (cache, release) = retrying_catalog(Arc::clone(&clock));
    let (entered, observed) = std::sync::mpsc::channel();
    *clock.entered.lock().unwrap() = Some(entered);
    let capabilities = cache.request_capabilities();
    std::thread::scope(|scope| {
        let resolving =
            scope.spawn(|| capabilities.resolve_for_request(&model("public/refreshed"), &CancelToken::new()));
        let did_wait = observed.recv_timeout(Duration::from_secs(2));
        drop(release);
        let answer = resolving.join().unwrap().unwrap();
        assert!(did_wait.is_ok());
        assert_eq!(answer.context_window().map(std::num::NonZeroU32::get), Some(65_536));
    });
}

#[test]
fn a_slow_failed_catalog_retry_cannot_hold_a_request_past_its_clock_bound() {
    let clock = Arc::new(ObservedClock {
        fixed: FixedClock::new(),
        entered: Mutex::new(None),
    });
    let (cache, release) = retrying_catalog(Arc::clone(&clock));
    let (entered, observed) = std::sync::mpsc::channel();
    *clock.entered.lock().unwrap() = Some(entered);
    let (answered, answers) = std::sync::mpsc::channel();
    let capabilities = cache.request_capabilities();
    std::thread::scope(|scope| {
        let resolving = scope.spawn(|| {
            let answer = capabilities.resolve_for_request(&model("public/refreshed"), &CancelToken::new());
            answered.send(answer).unwrap();
        });
        let did_wait = observed.recv_timeout(Duration::from_secs(2));
        clock.fixed.advance(FAILED_CATALOG_RETRY_WAIT);
        let answer = answers.recv_timeout(Duration::from_secs(2));
        drop(release);
        resolving.join().unwrap();
        assert!(did_wait.is_ok());
        assert_eq!(answer.unwrap().unwrap().context_window(), None);
    });
}

#[test]
fn a_failed_catalog_retry_wait_observes_the_request_cancellation() {
    let clock = Arc::new(ObservedClock {
        fixed: FixedClock::new(),
        entered: Mutex::new(None),
    });
    let (cache, release) = retrying_catalog(clock);
    let cancel = CancelToken::new();
    cancel.cancel();
    let answer = cache.resolve_for_request(&model("public/refreshed"), &cancel);
    drop(release);
    assert_eq!(answer, Err(CancelledError));
}

#[test]
fn a_pending_catalog_retry_wait_observes_caller_cancellation_before_publication() {
    let clock = Arc::new(ObservedClock {
        fixed: FixedClock::new(),
        entered: Mutex::new(None),
    });
    let (cache, release) = retrying_catalog(Arc::clone(&clock));
    let capabilities = cache.request_capabilities();
    let cancel = CancelToken::new();
    let (entered, observed) = std::sync::mpsc::channel();
    *clock.entered.lock().unwrap() = Some(entered);
    let (answered, answers) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let resolving = scope.spawn(|| {
            answered
                .send(capabilities.resolve_for_request(&model("public/refreshed"), &cancel))
                .unwrap();
        });
        let did_wait = observed.recv_timeout(Duration::from_secs(2));
        cancel.cancel();
        let answer = answers.recv_timeout(Duration::from_secs(2));
        drop(release);
        resolving.join().unwrap();
        assert!(
            did_wait.is_ok(),
            "the request must enter its pending wait before cancellation"
        );
        assert_eq!(answer.unwrap(), Err(CancelledError));
    });
}

#[test]
fn a_request_view_cannot_adopt_a_catalog_after_its_authority_is_reset() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("public/original")])]));
    let mut cache = warmed(&clock, &source);
    let capabilities = cache.request_capabilities();
    assert_eq!(capabilities.catalog_ids(), Some(vec![model("public/original")]));
    cache.reset();
    assert_eq!(
        capabilities.resolve_for_request(&model("public/original"), &CancelToken::new()),
        Err(CancelledError)
    );
    assert!(capabilities.catalog_ids().is_none());
}

#[test]
fn a_stale_ready_catalog_refetches_in_the_background_on_user_activity() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("public/original")])]));
    let mut cache = warmed(&clock, &source);
    clock.advance(CATALOG_STALE_AFTER);
    // Drop the sender before the cache joins its worker, including on panic.
    let (release, gate) = std::sync::mpsc::channel();
    let gated = Arc::new(GatedSource {
        calls: AtomicUsize::new(0),
        release: Mutex::new(gate),
    });

    cache.start_warmup(Arc::clone(&gated) as Arc<dyn ModelCatalogSource>, public());
    assert!(!cache.is_loading());
    assert_eq!(
        cache.catalog_model_completion("public/original"),
        Some(model("public/original"))
    );
    drop(release);
    settle(&mut cache);

    assert_eq!(source.calls(), 1);
    assert_eq!(gated.calls.load(Ordering::Acquire), 1);
    assert_eq!(
        cache.catalog_model_completion("public/refreshed"),
        Some(model("public/refreshed"))
    );
}

#[test]
fn a_fresh_catalog_does_not_refetch() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("public/original")])]));
    let mut cache = warmed(&clock, &source);
    clock.advance(CATALOG_STALE_AFTER - Duration::from_secs(1));

    cache.start_warmup(Arc::new(Expiring(Arc::clone(&source))), public());

    assert_eq!(source.calls(), 1);
}

#[test]
fn concurrent_triggers_coalesce_into_one_fetch() {
    let clock = Arc::new(FixedClock::new());
    let first = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("public/original")])]));
    let mut cache = warmed(&clock, &first);
    clock.advance(CATALOG_STALE_AFTER);
    let (release, gate) = std::sync::mpsc::channel();
    let gated = Arc::new(GatedSource {
        calls: AtomicUsize::new(0),
        release: Mutex::new(gate),
    });

    cache.start_warmup(Arc::clone(&gated) as Arc<dyn ModelCatalogSource>, public());
    clock.advance(CATALOG_STALE_AFTER);
    cache.start_warmup(Arc::clone(&gated) as Arc<dyn ModelCatalogSource>, public());
    cache.start_warmup(Arc::clone(&gated) as Arc<dyn ModelCatalogSource>, public());
    release.send(()).expect("gate open");
    settle(&mut cache);

    assert_eq!(gated.calls.load(Ordering::Acquire), 1);
}

#[test]
fn a_failed_refetch_keeps_the_old_catalog() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Failure(transport_failure()),
    ]));
    let mut cache = warmed(&clock, &source);
    clock.advance(CATALOG_STALE_AFTER);

    cache.start_warmup(Arc::new(Expiring(Arc::clone(&source))), public());
    settle(&mut cache);

    assert_eq!(source.calls(), 2);
    assert!(!cache.is_failed());
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/original")]));
}

#[test]
fn failed_refetches_back_off_from_five_seconds_doubling_to_five_minutes() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Failure(transport_failure()),
        Answer::Failure(transport_failure()),
        Answer::Failure(transport_failure()),
    ]));
    let mut cache = warmed(&clock, &source);
    clock.advance(CATALOG_STALE_AFTER);

    let mut expected_calls = 1;
    for wait in [5_u64, 10, 20] {
        cache.revalidate(Arc::new(Expiring(Arc::clone(&source))), public());
        expected_calls += 1;
        settle(&mut cache);
        assert_eq!(source.calls(), expected_calls);

        clock.advance(Duration::from_secs(wait - 1));
        cache.revalidate(Arc::new(Expiring(Arc::clone(&source))), public());
        assert_eq!(source.calls(), expected_calls, "still inside {wait}s");
        clock.advance(Duration::from_secs(1));
    }
    assert_eq!(failure_backoff(7), BACKOFF_CAP);
    assert_eq!(failure_backoff(u32::MAX), BACKOFF_CAP);
}

#[test]
fn a_cancelled_refetch_does_not_extend_the_backoff() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Failure(CatalogFailure::new(FailureCategory::Cancellation)),
    ]));
    let mut cache = warmed(&clock, &source);
    clock.advance(CATALOG_STALE_AFTER);

    cache.revalidate(Arc::new(Expiring(Arc::clone(&source))), public());
    settle(&mut cache);

    let (lock, _) = &*cache.shared;
    assert_eq!(lock.lock().expect("cache poisoned").failure_streak, 0);
}

#[test]
fn activity_never_replaces_the_access_of_a_cached_catalog() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("public/original")])]));
    let mut cache = warmed(&clock, &source);
    clock.advance(CATALOG_STALE_AFTER);
    let credential = Credential::new("r-team01").expect("credential");

    cache.revalidate(
        Arc::new(Expiring(Arc::clone(&source))),
        catalog_access_for_credential(Some(CredentialSource::AiGatewayApiKey), &credential, Some("team_a")),
    );

    assert_eq!(source.calls(), 1);
    assert_eq!(cache.snapshot_cached_model_ids(), Some(vec![model("public/original")]));
}

#[test]
fn a_revalidation_keeps_the_open_picker_on_its_tab_and_model() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("anthropic/a"), entry("openai/b"), entry("openai/c")]),
        Answer::Catalog(vec![
            entry("anthropic/new"),
            entry("anthropic/a"),
            entry("openai/b"),
            entry("openai/c"),
        ]),
    ]));
    let mut cache = warmed(&clock, &source);
    cache.open_menu();
    assert!(cache.menu.move_provider(MenuStep::Next));
    assert!(cache.menu.move_provider(MenuStep::Next));
    assert!(cache.menu.move_visible_items(MenuStep::Next, 8));
    assert_eq!(cache.menu.selected_model(), Some(model("openai/c")));
    clock.advance(CATALOG_STALE_AFTER);

    cache.revalidate(Arc::new(Expiring(Arc::clone(&source))), public());
    settle(&mut cache);

    assert_eq!(cache.menu.items.len(), 4);
    assert_eq!(cache.menu.provider_filter(), ModelProviderFilter::OpenAi);
    assert_eq!(cache.menu.selected_model(), Some(model("openai/c")));
}

const PICKER_REOPEN_FLOOR: Duration = Duration::from_secs(5);

#[test]
fn opening_the_picker_revalidates_a_fresh_catalog_once_the_reopen_floor_has_passed() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Catalog(vec![entry("public/refreshed")]),
    ]));
    let mut cache = warmed(&clock, &source);
    clock.advance(PICKER_REOPEN_FLOOR);

    cache.revalidate_for_picker(Arc::new(Expiring(Arc::clone(&source))), public());
    settle(&mut cache);

    assert_eq!(source.calls(), 2);
    assert_eq!(
        cache.catalog_model_completion("public/refreshed"),
        Some(model("public/refreshed"))
    );
}

#[test]
fn reopening_the_picker_inside_the_floor_reuses_the_catalog_just_fetched() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Catalog(vec![entry("public/refreshed")]),
    ]));
    let mut cache = warmed(&clock, &source);
    clock.advance(PICKER_REOPEN_FLOOR - Duration::from_millis(1));

    cache.revalidate_for_picker(Arc::new(Expiring(Arc::clone(&source))), public());

    assert_eq!(source.calls(), 1);
}

#[test]
fn opening_the_picker_revalidates_even_when_the_provider_names_no_refresh_interval() {
    let clock = Arc::new(FixedClock::new());
    let source = Arc::new(ScriptedSource::new([
        Answer::Catalog(vec![entry("public/original")]),
        Answer::Catalog(vec![entry("public/refreshed")]),
    ]));
    let mut cache = runtime(&clock);
    cache.start_warmup(Arc::clone(&source) as Arc<dyn ModelCatalogSource>, public());
    settle(&mut cache);
    clock.advance(PICKER_REOPEN_FLOOR);

    cache.revalidate_for_picker(Arc::clone(&source) as Arc<dyn ModelCatalogSource>, public());
    settle(&mut cache);
    assert_eq!(source.calls(), 2);

    clock.advance(CATALOG_STALE_AFTER);
    cache.revalidate(Arc::clone(&source) as Arc<dyn ModelCatalogSource>, public());
    assert_eq!(source.calls(), 2, "activity still waits on the interval");
}

#[test]
fn opening_the_picker_never_starts_a_second_fetch_while_one_is_running() {
    let clock = Arc::new(FixedClock::new());
    let first = Arc::new(ScriptedSource::new([Answer::Catalog(vec![entry("public/original")])]));
    let mut cache = warmed(&clock, &first);
    clock.advance(CATALOG_STALE_AFTER);
    let (release, gate) = std::sync::mpsc::channel();
    let gated = Arc::new(GatedSource {
        calls: AtomicUsize::new(0),
        release: Mutex::new(gate),
    });

    cache.revalidate_for_picker(Arc::clone(&gated) as Arc<dyn ModelCatalogSource>, public());
    clock.advance(PICKER_REOPEN_FLOOR);
    cache.revalidate_for_picker(Arc::clone(&gated) as Arc<dyn ModelCatalogSource>, public());
    release.send(()).expect("gate open");
    settle(&mut cache);

    assert_eq!(gated.calls.load(Ordering::Acquire), 1);
}
