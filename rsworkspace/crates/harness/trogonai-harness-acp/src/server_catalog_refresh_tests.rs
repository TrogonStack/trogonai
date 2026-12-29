use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_auth::{CatalogAccess, CatalogPublicOnly};
use trogonai_harness_gateway::model_catalog::{
    CatalogEntry, CatalogFailure, CatalogRequest, CatalogSource, CatalogView, FailureCategory,
};
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::{Credential, CredentialSource, ModelId, ProviderId, ReasoningEffort};

use super::*;
use crate::fixture::Collected;
use crate::hosted::HostedRoute;

struct StubHostCatalog {
    provider: ProviderId,
    refresh_interval: Option<Duration>,
    answers: Mutex<std::collections::VecDeque<Result<Vec<CatalogEntry>, FailureCategory>>>,
    seen_access: Mutex<Vec<trogonai_harness_gateway::model_catalog::AccessMetadata>>,
    seen_views: Mutex<Vec<CatalogView>>,
    reads: AtomicUsize,
}

impl StubHostCatalog {
    fn answering(entries: Vec<CatalogEntry>) -> Arc<Self> {
        Arc::new(Self {
            provider: ProviderId::Gateway,
            refresh_interval: None,
            answers: Mutex::new(std::collections::VecDeque::from([Ok(entries)])),
            seen_access: Mutex::default(),
            seen_views: Mutex::default(),
            reads: AtomicUsize::new(0),
        })
    }

    fn sequence(
        refresh_interval: Option<Duration>,
        answers: impl IntoIterator<Item = Result<Vec<CatalogEntry>, FailureCategory>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            provider: ProviderId::Gateway,
            refresh_interval,
            answers: Mutex::new(answers.into_iter().collect()),
            seen_access: Mutex::default(),
            seen_views: Mutex::default(),
            reads: AtomicUsize::new(0),
        })
    }

    fn for_provider(provider: ProviderId, entries: Vec<CatalogEntry>) -> Arc<Self> {
        Arc::new(Self {
            provider,
            refresh_interval: None,
            answers: Mutex::new(std::collections::VecDeque::from([Ok(entries)])),
            seen_access: Mutex::default(),
            seen_views: Mutex::default(),
            reads: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl CatalogSource for StubHostCatalog {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.seen_access
            .lock()
            .expect("access")
            .push(trogonai_harness_gateway::model_catalog::AccessMetadata::of(
                request.access,
            ));
        self.seen_views.lock().expect("views").push(request.view);
        let next = self
            .answers
            .lock()
            .expect("answers")
            .pop_front()
            .unwrap_or(Err(FailureCategory::GatewayUnavailable));
        next.map_err(CatalogFailure::new)
    }

    fn provider_id(&self) -> ProviderId {
        self.provider
    }

    fn refresh_interval(&self) -> Option<Duration> {
        self.refresh_interval
    }
}

fn catalog_entry(model: &str, efforts: &[&str], fast: bool) -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new(model).expect("model"),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: true,
        has_reasoning: !efforts.is_empty(),
        reasoning_efforts: efforts
            .iter()
            .map(|level| level.parse::<ReasoningEffort>().expect("effort"))
            .collect(),
        supports_fast_mode: fast,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 128_000,
        max_tokens: 8_192,
        web_search_price: None,
    }
}

fn gateway_catalog_reply(model: &str) -> ScriptedReply {
    let body = serde_json::json!({
        "data": [{
            "id": model,
            "type": "language",
            "tags": ["tool-use", "fast"],
            "reasoning_options": [{"type": "effort", "values": ["low", "high"]}],
            "fast_options": [{"type": "toggle"}],
            "context_window": 128000,
            "max_tokens": 8192
        }]
    })
    .to_string();
    ScriptedReply::json(&body)
}

fn effort_labels(capabilities: &trogonai_harness_gateway::capabilities::Capabilities) -> Vec<String> {
    crate::sessions::effort_config_state(capabilities, &ReasoningEffort::Auto)
        .map(|state| {
            state
                .efforts
                .into_iter()
                .map(|effort| effort.label().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn state_with_session(
    transport: Arc<ScriptedTransport>,
    catalog: Option<Arc<dyn CatalogSource>>,
    provider: ProviderId,
    model: &str,
    api_key: Option<&str>,
) -> (ServerState<SharedScript>, FixedClock) {
    let clock = FixedClock::new();
    let mut host = crate::fixture::server_host();
    host.clock = Arc::new(clock.clone());
    let mut cfg = crate::fixture::launch_config_over(SharedScript(transport));
    if let Some(source) = catalog {
        cfg = cfg.with_model_catalog(source);
    }
    let mut state = ServerState::new(cfg, Box::new(Collected::default()), host);
    state.connection.borrow_mut().initialized = true;
    state.connection.borrow_mut().provider = provider;
    let fixture = crate::fixture::active_session();
    let mut settings = fixture.settings().clone();
    settings.provider = provider;
    settings.model = ModelId::new(model).expect("model");
    settings.api_key = api_key.map(|key| Credential::new(key).expect("key"));
    settings.credential_source = api_key.map(|_| CredentialSource::AiGatewayApiKey);
    state.active_session = Some(ActiveSessionState::libtrogonai(
        fixture.session_id.clone(),
        settings,
        trogonai_harness_session::runtime::SessionRuntime::new(8),
        Rc::new(crate::history_turn_committer::NoCommitter),
    ));
    (state, clock)
}

#[test]
fn wasm_refreshes_explicitly_granted_host_catalog_with_host_managed_access_and_ttl() {
    let transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
    let host_catalog = StubHostCatalog::sequence(
        Some(Duration::from_secs(60)),
        [
            Ok(vec![catalog_entry("acme/model", &["low"], false)]),
            Ok(vec![catalog_entry("acme/model", &["low", "high"], true)]),
        ],
    );
    let (mut state, clock) = state_with_session(
        transport.clone(),
        Some(host_catalog.clone()),
        ProviderId::Gateway,
        "acme/model",
        Some("ignored-local-key"),
    );

    // Even if startup previously adopted a PublicOnly catalog, WASM refresh
    // re-asks the explicitly granted host catalog under CatalogAccess::HostManaged.
    state.connection.borrow_mut().capability_resolver.adopt(
        Vec::new(),
        ProviderId::Gateway,
        CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );

    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::WasmHostOnly,
    ))
    .expect("host catalog refresh succeeds");

    assert_eq!(host_catalog.reads.load(Ordering::SeqCst), 1);
    assert!(
        transport.sent().is_empty(),
        "WASM host catalog refresh must never hit local HTTP transport"
    );
    assert_eq!(
        *host_catalog.seen_access.lock().expect("access"),
        vec![trogonai_harness_gateway::model_catalog::AccessMetadata::of(
            CatalogAccess::HostManaged
        )]
    );
    assert_eq!(*host_catalog.seen_views.lock().expect("views"), vec![CatalogView::Full]);
    let model = ModelId::new("acme/model").expect("model");
    let first = state
        .connection
        .borrow()
        .available_capabilities(ProviderId::Gateway, &model);
    assert!(!first.features().fast_mode);
    assert_eq!(effort_labels(&first), vec!["low"]);

    // Before TTL expires, no second fetch occurs.
    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::WasmHostOnly,
    ))
    .expect("cached");
    assert_eq!(host_catalog.reads.load(Ordering::SeqCst), 1);

    // After TTL elapses, the host catalog refreshes with updated capabilities.
    clock.advance(Duration::from_secs(60));
    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::WasmHostOnly,
    ))
    .expect("refreshed after TTL");
    assert_eq!(host_catalog.reads.load(Ordering::SeqCst), 2);
    assert!(transport.sent().is_empty());

    let refreshed = state
        .connection
        .borrow()
        .available_capabilities(ProviderId::Gateway, &model);
    assert!(refreshed.features().fast_mode);
    assert_eq!(effort_labels(&refreshed), vec!["low", "high"]);
    assert_eq!(state.connection.borrow().provider, ProviderId::Gateway);
    assert_eq!(
        state.active_session.as_ref().expect("active").settings().provider,
        ProviderId::Gateway
    );
}

#[test]
fn wasm_without_host_catalog_fails_closed_even_when_credential_is_present() {
    let transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
    let (mut state, _) = state_with_session(
        transport.clone(),
        None,
        ProviderId::Gateway,
        "acme/model",
        Some("local-gateway-key"),
    );

    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::WasmHostOnly,
    ))
    .expect("absent host catalog is a fail-closed no-op");

    assert!(
        transport.sent().is_empty(),
        "WASM must never use local credentials or HTTP transport when no host catalog is granted"
    );
    let model = ModelId::new("acme/model").expect("model");
    let capabilities = state
        .connection
        .borrow()
        .available_capabilities(ProviderId::Gateway, &model);
    assert!(!capabilities.features().fast_mode);
    assert!(effort_labels(&capabilities).is_empty());
    assert_eq!(state.connection.borrow().provider, ProviderId::Gateway);
}

#[test]
fn wasm_denied_or_cancelled_host_catalog_fails_closed_without_credential_fallback() {
    for category in [FailureCategory::Authentication, FailureCategory::GatewayUnavailable] {
        let transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
        let denied = StubHostCatalog::sequence(None, [Err(category)]);
        let (mut state, _) = state_with_session(
            transport.clone(),
            Some(denied.clone()),
            ProviderId::Gateway,
            "acme/model",
            Some("local-gateway-key"),
        );

        block_on(refresh_model_catalog_for_options_with_policy(
            &mut state,
            CatalogRefreshPolicy::WasmHostOnly,
        ))
        .expect("denied catalog records failed state without panicking");

        assert_eq!(
            denied.reads.load(Ordering::SeqCst),
            1,
            "HostManaged denial must not retry public fallback ({category:?})"
        );
        assert!(
            transport.sent().is_empty(),
            "denied host catalog must never fall back to local gateway transport ({category:?})"
        );
        assert!(state.connection.borrow().capability_resolver.is_catalog_unavailable());
        let model = ModelId::new("acme/model").expect("model");
        let capabilities = state
            .connection
            .borrow()
            .available_capabilities(ProviderId::Gateway, &model);
        assert!(!capabilities.features().fast_mode);
        assert!(effort_labels(&capabilities).is_empty());
        assert_eq!(state.connection.borrow().provider, ProviderId::Gateway);
    }

    let transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
    let cancelled = StubHostCatalog::sequence(None, [Err(FailureCategory::Cancellation)]);
    let (mut state, _) = state_with_session(
        transport.clone(),
        Some(cancelled.clone()),
        ProviderId::Gateway,
        "acme/model",
        Some("local-gateway-key"),
    );
    let result = block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::WasmHostOnly,
    ));
    assert!(result.is_err());
    assert!(transport.sent().is_empty());
    assert!(!state.connection.borrow().capability_resolver.is_catalog_unavailable());
}

#[test]
fn host_catalog_refresh_does_not_cross_providers_or_touch_configured_routes_in_wasm() {
    let configured = ProviderId::parse("openrouter").expect("configured provider");
    for provider in [ProviderId::Codex, ProviderId::Grok, configured] {
        let transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
        let host_catalog = StubHostCatalog::answering(vec![catalog_entry("acme/model", &["high"], true)]);
        let (mut state, _) = state_with_session(
            transport.clone(),
            Some(host_catalog.clone()),
            provider,
            "acme/model",
            Some("local-key"),
        );

        block_on(refresh_model_catalog_for_options_with_policy(
            &mut state,
            CatalogRefreshPolicy::WasmHostOnly,
        ))
        .expect("non-gateway route skips host gateway catalog");

        assert_eq!(host_catalog.reads.load(Ordering::SeqCst), 0);
        assert!(transport.sent().is_empty());
        assert_eq!(state.connection.borrow().provider, provider);
        assert_eq!(
            state.active_session.as_ref().expect("active").settings().provider,
            provider
        );
    }

    // Even on Gateway, a host catalog bound to a different provider ID fails closed.
    let transport = Arc::new(ScriptedTransport::new());
    let mismatched =
        StubHostCatalog::for_provider(ProviderId::Codex, vec![catalog_entry("acme/model", &["high"], true)]);
    let (mut state, _) = state_with_session(
        transport.clone(),
        Some(mismatched.clone()),
        ProviderId::Gateway,
        "acme/model",
        None,
    );
    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::WasmHostOnly,
    ))
    .expect("mismatched catalog provider fails closed");
    assert_eq!(mismatched.reads.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
    assert_eq!(state.connection.borrow().provider, ProviderId::Gateway);
}

#[test]
fn hosted_pinned_route_never_refreshes_catalog_or_touches_transport() {
    let registry = trogonai_harness_config::Registry::parse(&serde_json::json!({
        "localproxy": {
            "protocol": "openai-chat-completions",
            "base_url": "http://127.0.0.1:8123/v1",
            "auth": {"type": "bearer", "env": "TROGONAI_HOSTED_PROXY_KEY"},
            "model_metadata": {
                "hosted-model": {
                    "context_window": 128000,
                    "max_output_tokens": 4096,
                    "supports_tool_use": true
                }
            }
        }
    }))
    .expect("registry");
    let route = HostedRoute::new(registry, Credential::new("proxy-token").expect("token")).expect("hosted route");
    let transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("hosted-model")));
    let mut state = route.server(
        SharedScript(transport.clone()),
        Box::new(Collected::default()),
        crate::fixture::server_host(),
    );
    let host_catalog = StubHostCatalog::answering(vec![catalog_entry("hosted-model", &["high"], true)]);
    Rc::get_mut(&mut state.cfg).expect("unique cfg").model_catalog = Some(host_catalog.clone());
    let fixture = crate::fixture::active_session();
    let mut settings = fixture.settings().clone();
    settings.provider = ProviderId::Gateway;
    settings.model = ModelId::new("hosted-model").expect("model");
    state.active_session = Some(ActiveSessionState::libtrogonai(
        fixture.session_id.clone(),
        settings,
        trogonai_harness_session::runtime::SessionRuntime::new(8),
        Rc::new(crate::history_turn_committer::NoCommitter),
    ));

    for policy in [CatalogRefreshPolicy::WasmHostOnly, CatalogRefreshPolicy::Native] {
        block_on(refresh_model_catalog_for_options_with_policy(&mut state, policy))
            .expect("hosted pinned route is never altered");
    }

    assert_eq!(host_catalog.reads.load(Ordering::SeqCst), 0);
    assert!(transport.sent().is_empty());
}

#[test]
fn native_defaults_remain_fail_closed_without_credentials_and_preserve_credential_and_host_catalog_paths() {
    // Native without host catalog and without credential: fail closed, 0 requests.
    let no_cred_transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
    let (mut state, _) = state_with_session(no_cred_transport.clone(), None, ProviderId::Gateway, "acme/model", None);
    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::Native,
    ))
    .expect("no credential is a fail-closed no-op");
    assert!(no_cred_transport.sent().is_empty());

    // Native with credential and no host catalog: uses gateway provider route.
    let cred_transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
    let (mut state, _) = state_with_session(
        cred_transport.clone(),
        None,
        ProviderId::Gateway,
        "acme/model",
        Some("native-gateway-key"),
    );
    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::Native,
    ))
    .expect("native gateway credential refresh succeeds");
    assert_eq!(cred_transport.sent().len(), 1);
    let model = ModelId::new("acme/model").expect("model");
    assert!(
        state
            .connection
            .borrow()
            .available_capabilities(ProviderId::Gateway, &model)
            .features()
            .fast_mode
    );

    // Native with explicitly denied host catalog: fails closed without falling back to credential transport.
    let fallback_transport = Arc::new(ScriptedTransport::new().answering(gateway_catalog_reply("acme/model")));
    let denied = StubHostCatalog::sequence(None, [Err(FailureCategory::Authentication)]);
    let (mut state, _) = state_with_session(
        fallback_transport.clone(),
        Some(denied.clone()),
        ProviderId::Gateway,
        "acme/model",
        Some("native-gateway-key"),
    );
    block_on(refresh_model_catalog_for_options_with_policy(
        &mut state,
        CatalogRefreshPolicy::Native,
    ))
    .expect("denied host catalog fails closed");
    assert_eq!(denied.reads.load(Ordering::SeqCst), 1);
    assert!(fallback_transport.sent().is_empty());
    assert!(state.connection.borrow().capability_resolver.is_catalog_unavailable());
}
