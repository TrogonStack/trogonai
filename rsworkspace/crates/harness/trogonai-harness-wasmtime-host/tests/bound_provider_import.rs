//! Bound-world linking/query and generated host implementation proofs.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

mod support;

use std::collections::VecDeque;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::Stream;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, RequestData, RequestOptions, StreamEvent,
    ToolChoice, ToolSelection, VerifiedImages,
};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{
    ContentHash, FinishReason, HostProviderBinding, Message, ModelId, ProviderCompletion, ProviderId,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    config_store, host_tools, prompt_history, result_store, session_store, workspace,
};
use trogonai_harness_wasmtime_host::durable_bound_embed::trogonstack::trogonai_provider::host_provider_binding as binding;
use trogonai_harness_wasmtime_host::durable_embed::exports::trogonstack::trogonai::agent::{
    CommandResult, Disposition, Observation, SessionError, SessionEvent, TextOrigin, TurnOutcome,
};
use trogonai_harness_wasmtime_host::host_provider_service::DurableProviderRegistration;
use trogonai_harness_wasmtime_host::provider_component::trogonstack::trogonai_provider::types as wit;
use trogonai_harness_wasmtime_host::provider_conversion::request_to_wit;
use trogonai_harness_wasmtime_host::{
    Capability, HostPolicy, HostProviderBackend, HostProviderLease, HostProviderService, HostState, LeaseGeneration,
    ProviderLeaseBinding, StoreScope, durable_bound_embed_linker, durable_embed, durable_embed_linker, engine, store,
};
use wasmtime::component::{Component, HasSelf, Source, StreamConsumer, StreamResult};
use wasmtime::{Store, StoreContextMut};

type WireBinding = (u64, u64, u64, u64);

const ARTIFACT: &str = "trogonai-durable-bound-embed.wasm";
const OPEN: &[u8] = br#"{"defaultModel":"rust/test1"}"#;

fn admitted_a() -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::from_bytes([
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
        30, 31,
    ]))
}
fn words_a() -> WireBinding {
    (
        0x0706050403020100,
        0x0f0e0d0c0b0a0908,
        0x1716151413121110,
        0x1f1e1d1c1b1a1918,
    )
}
fn other_words() -> WireBinding {
    (9, 8, 7, 6)
}
fn request() -> wit::TurnRequest {
    request_to_wit(&RequestData {
        model: ModelId::new("rust/test1").unwrap(),
        instructions: Vec::new(),
        messages: vec![Message::user("actual bound host import request")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    })
    .unwrap()
}
fn component(path: &Path) -> &'static (wasmtime::Engine, Component) {
    static COMPONENT: OnceLock<(wasmtime::Engine, Component)> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        assert_ne!(std::env::var(support::ALLOW_STALE_ENV).ok().as_deref(), Some("1"));
        // The Cargo flow records the build task as a source input; a Bazel-built
        // component is hermetic and has no checkout to map.
        if !support::built_by_bazel(path) {
            let sources = support::recorded_source_inputs(path, ARTIFACT)
                .expect("official bound-world source provenance mapping is required");
            assert!(sources.contains_key("../.config/mise/tasks/harness/component-durable-bound-embed"));
        }
        let engine = engine().unwrap();
        let component = Component::from_file(&engine, path).unwrap();
        (engine, component)
    })
}

#[derive(Default)]
struct Policy {
    tool_reads: AtomicUsize,
    deny_sessions: AtomicBool,
}
impl HostPolicy for Policy {
    fn config_access(&self) -> Result<(), config_store::ConfigError> {
        Ok(())
    }
    fn session_access(&self) -> Result<(), session_store::SessionError> {
        if self.deny_sessions.load(Ordering::SeqCst) {
            Err(session_store::SessionError::Unavailable)
        } else {
            Ok(())
        }
    }
    fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
        Ok(())
    }
    fn result_store_access(&self) -> Result<(), result_store::ResultStoreError> {
        Ok(())
    }
    fn list_tools(&self) -> Result<Vec<host_tools::Definition>, host_tools::ToolError> {
        self.tool_reads.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        Ok(Some(workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/test".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: workspace::CommandPermission::Prompt,
        }))
    }
}
#[derive(Default)]
struct Backend {
    interrupt_after_delta: AtomicBool,
    withdraw_on_completion: OnceLock<Arc<Policy>>,
    model_reads: AtomicUsize,
    starts: AtomicUsize,
    admissions: AtomicUsize,
    observations: Arc<StreamObservations>,
}
#[derive(Default)]
struct StreamObservations {
    yielded: AtomicUsize,
    stop_yields: AtomicUsize,
    eof: AtomicUsize,
    drops: AtomicUsize,
}
struct BackendEvents {
    events: VecDeque<Result<StreamEvent, ProviderError>>,
    withdraw_on_completion: Option<Arc<Policy>>,
    observations: Arc<StreamObservations>,
}
impl Stream for BackendEvents {
    type Item = Result<StreamEvent, ProviderError>;
    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let event = self.events.pop_front();
        if matches!(&event, Some(Ok(StreamEvent::Finished(completion)))
            if matches!(completion.finish_reason.as_ref(), Some(FinishReason::Stop)))
        {
            self.observations.stop_yields.fetch_add(1, Ordering::SeqCst);
            if let Some(policy) = self.withdraw_on_completion.take() {
                policy.deny_sessions.store(true, Ordering::SeqCst);
            }
        }
        if event.is_some() {
            self.observations.yielded.fetch_add(1, Ordering::SeqCst);
        } else {
            self.observations.eof.fetch_add(1, Ordering::SeqCst);
        }
        Poll::Ready(event)
    }
}
impl Drop for BackendEvents {
    fn drop(&mut self) {
        self.observations.drops.fetch_add(1, Ordering::SeqCst);
    }
}
#[async_trait]
impl HostProviderBackend for Backend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.model_reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        self.admissions.fetch_add(1, Ordering::SeqCst);
        let terminal = if self.interrupt_after_delta.load(Ordering::SeqCst) {
            Err(ProviderError::OutcomeUnknown("internal delivery diagnostic".into()))
        } else {
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("actual bound backend event".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            })))
        };
        Ok(Box::pin(BackendEvents {
            withdraw_on_completion: self.withdraw_on_completion.get().cloned(),
            events: VecDeque::from([
                Ok(StreamEvent::Content("actual bound backend event".to_owned())),
                terminal,
            ]),
            observations: self.observations.clone(),
        }))
    }
}
struct Fixture {
    store: Store<HostState>,
    instance: durable_embed::DurableEmbed,
    backend: Arc<Backend>,
    policy: Arc<Policy>,
    service: Arc<HostProviderService>,
}
fn state(bound: bool) -> (HostState, Arc<Backend>, Arc<Policy>, Arc<HostProviderService>) {
    let policy = Arc::new(Policy::default());
    let backend = Arc::new(Backend::default());
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let lease = HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        None,
    ));
    let mut service =
        HostProviderService::new(ProviderId::Gateway, backend.clone(), lease, Arc::new(FixedClock::new()));
    if bound {
        service = service.with_durable_registration(DurableProviderRegistration::new(
            admitted_a(),
            scope.clone(),
            ModelId::new("rust/test1").unwrap(),
        ));
    }
    struct PolicyOwner(Arc<Policy>);
    impl HostPolicy for PolicyOwner {
        fn config_access(&self) -> Result<(), config_store::ConfigError> {
            self.0.config_access()
        }
        fn session_access(&self) -> Result<(), session_store::SessionError> {
            self.0.session_access()
        }
        fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
            self.0.history_access()
        }
        fn result_store_access(&self) -> Result<(), result_store::ResultStoreError> {
            self.0.result_store_access()
        }
        fn list_tools(&self) -> Result<Vec<host_tools::Definition>, host_tools::ToolError> {
            self.0.list_tools()
        }
        fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
            self.0.workspace_info()
        }
    }
    let service = Arc::new(service);
    let state = HostState::with_policy(PolicyOwner(policy.clone()))
        .with_store_scope(scope)
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::SessionStore,
            Capability::PromptHistory,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(service.clone());
    (state, backend, policy, service)
}
impl Fixture {
    fn withdraw_on_completion(&self) {
        assert!(self.backend.withdraw_on_completion.set(self.policy.clone()).is_ok());
    }

    async fn new(bound: bool, artifact: &Path) -> Self {
        let (engine, component) = component(artifact);
        let (state, backend, policy, service) = state(bound);
        let mut store = store(engine, state);
        let instance = durable_embed::DurableEmbed::instantiate_async(
            &mut store,
            component,
            &durable_bound_embed_linker(engine).unwrap(),
        )
        .await
        .expect("actual official additive world must link before runtime proof");
        Self {
            store,
            instance,
            backend,
            policy,
            service,
        }
    }
    async fn metadata(&mut self) -> Result<Option<WireBinding>, wit::ProviderError> {
        self.store
            .run_concurrent(async |accessor| {
                <HasSelf<HostState> as binding::HostWithStore<HostState>>::current_binding(accessor).await
            })
            .await
            .unwrap()
    }
    fn no_backend_delivery(&self) {
        assert_eq!(self.backend.starts.load(Ordering::SeqCst), 0);
        assert_eq!(self.backend.admissions.load(Ordering::SeqCst), 0);
    }
}

struct Collect {
    events: Arc<Mutex<Vec<Result<wit::StreamEvent, wit::ProviderError>>>>,
    done: Option<tokio::sync::oneshot::Sender<()>>,
    cancellations: Arc<AtomicUsize>,
}
impl StreamConsumer<HostState> for Collect {
    type Item = Result<wit::StreamEvent, wit::ProviderError>;
    fn poll_consume(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, Self::Item>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(2);
        source.read(store, &mut buffer)?;
        let received = !buffer.is_empty();
        self.events.lock().unwrap().extend(buffer);
        if finish {
            self.cancellations.fetch_add(1, Ordering::SeqCst);
        }
        Poll::Ready(Ok(if finish && !received {
            StreamResult::Cancelled
        } else {
            StreamResult::Completed
        }))
    }
}
impl Drop for Collect {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }
}

async fn read_bound_reply(fixture: &mut Fixture) -> Vec<Result<wit::StreamEvent, wit::ProviderError>> {
    assert_eq!(fixture.metadata().await.unwrap(), Some(words_a()));
    fixture.no_backend_delivery();
    let result = fixture
        .store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as binding::HostWithStore<HostState>>::stream_bound(accessor, words_a(), request())
                .await
        })
        .await
        .unwrap();
    let reader = match result {
        Ok(reader) => reader,
        Err(error) => panic!(
            "linked real bound host implementation refused delivery: {error:?}; backend_starts={}; admissions={}",
            fixture.backend.starts.load(Ordering::SeqCst),
            fixture.backend.admissions.load(Ordering::SeqCst)
        ),
    };
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1);
    let events = Arc::new(Mutex::new(Vec::new()));
    let (done, receive) = tokio::sync::oneshot::channel();
    let cancellations = Arc::new(AtomicUsize::new(0));
    reader
        .pipe(
            &mut fixture.store,
            Collect {
                events: events.clone(),
                done: Some(done),
                cancellations: cancellations.clone(),
            },
        )
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(15),
        fixture.store.run_concurrent(async |_accessor| receive.await.unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(cancellations.load(Ordering::SeqCst), 0);
    std::mem::take(&mut *events.lock().unwrap())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn bound_import_withholds_the_completion_when_session_access_ends_during_poll() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let mut fixture = Fixture::new(true, &artifact).await;
    fixture.withdraw_on_completion();
    let events = read_bound_reply(&mut fixture).await;
    assert!(matches!(events.as_slice(), [
        Ok(wit::StreamEvent::Content(text)),
        Err(wit::ProviderError::Malformed(code)),
    ] if text == "actual bound backend event" && code == ProviderError::WIT_OUTCOME_UNKNOWN));
    assert_eq!(fixture.backend.observations.stop_yields.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.observations.drops.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn generated_host_implementation_requires_delivery_after_real_bound_world_links() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let mut fixture = Fixture::new(true, &artifact).await;
    let events = read_bound_reply(&mut fixture).await;
    match events.as_slice() {
        [
            Ok(wit::StreamEvent::Content(text)),
            Ok(wit::StreamEvent::Finished(outcome)),
        ] => {
            assert_eq!(text, "actual bound backend event");
            assert_eq!(outcome.content.as_deref(), Some("actual bound backend event"));
            assert!(matches!(outcome.finish_reason.as_ref(), Some(wit::FinishReason::Stop)));
        }
        other => panic!("expected exact Content then Finished, got {other:?}"),
    }
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.observations.yielded.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.backend.observations.eof.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.observations.drops.load(Ordering::SeqCst), 1);

    let probe = fixture
        .service
        .stream(ProviderRequest {
            model: ModelId::new("rust/test1").unwrap(),
            messages: vec![Message::user(
                "distinct request solely to verify released lease capacity",
            )],
            tools: Vec::new(),
            selected_dynamic: Vec::new(),
            tool_choice: ToolChoice::Auto,
            options: RequestOptions::default(),
            images: VerifiedImages::none(),
        })
        .await
        .expect("completed owned stream must release the same single-flight lease");
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 2);
    drop(probe);
    assert_eq!(fixture.backend.observations.yielded.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.backend.observations.eof.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.observations.drops.load(Ordering::SeqCst), 2);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn real_bound_world_with_augmented_linker_opens_using_fresh_metadata() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let mut fixture = Fixture::new(true, &artifact).await;
    assert_eq!(fixture.metadata().await.unwrap(), Some(words_a()));
    let agent = fixture.instance.trogonstack_trogonai_agent();
    let session = fixture
        .store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let id = fixture
        .store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await
        .unwrap()
        .unwrap();
    assert!(!id.is_empty());
    fixture.no_backend_delivery();
    session.resource_drop_async(&mut fixture.store).await.unwrap();
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn absent_metadata_is_not_an_implicit_bound_factory_fallback() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let mut fixture = Fixture::new(false, &artifact).await;
    assert_eq!(fixture.metadata().await.unwrap(), None);
    let agent = fixture.instance.trogonstack_trogonai_agent();
    let opened = fixture
        .store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&opened, Err(SessionError::Failed(_))),
        "required-bound open must refuse absent metadata: {opened:?}"
    );
    assert_eq!(fixture.policy.tool_reads.load(Ordering::SeqCst), 0);
    fixture.no_backend_delivery();
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn mismatched_expected_metadata_refuses_in_the_actual_generated_host_implementation() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let mut fixture = Fixture::new(true, &artifact).await;
    assert_eq!(fixture.metadata().await.unwrap(), Some(words_a()));
    let result = fixture
        .store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as binding::HostWithStore<HostState>>::stream_bound(accessor, other_words(), request())
                .await
        })
        .await
        .unwrap();
    assert!(
        matches!(result, Err(wit::ProviderError::Unauthorized(message)) if message.contains("does not match current host registration"))
    );
    fixture.no_backend_delivery();
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn real_bound_world_missing_import_is_a_link_failure_not_runtime_red() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let (engine, component) = component(&artifact);
    let (state, backend, _, _) = state(true);
    let mut store = store(engine, state);
    let result =
        durable_embed::DurableEmbed::instantiate_async(&mut store, component, &durable_embed_linker(engine).unwrap())
            .await;
    let error = match result {
        Ok(_) => panic!("old linker unexpectedly supplied the new required import"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("host-provider-binding"));
    assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
}

struct GuestCollect {
    events: Arc<Mutex<Vec<SessionEvent>>>,
    done: Option<tokio::sync::oneshot::Sender<()>>,
}
impl StreamConsumer<HostState> for GuestCollect {
    type Item = SessionEvent;
    fn poll_consume(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, Self::Item>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        let received = !buffer.is_empty();
        self.events.lock().unwrap().extend(buffer);
        Poll::Ready(Ok(if finish && !received {
            StreamResult::Cancelled
        } else {
            StreamResult::Completed
        }))
    }
}
impl Drop for GuestCollect {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn real_bound_guest_prompt_requires_provider_answer_and_completed_turn() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let (events, status) = run_bound_prompt(&artifact, Delivery::Completed).await;
    let diagnostic = format!("status={status:?}; events={events:?}");
    assert!(
        !events.iter().any(|event| matches!(&event.event, Observation::Error(_))),
        "guest delivery reported an error: {diagnostic}"
    );
    let answer: String = events
        .iter()
        .filter_map(|event| match &event.event {
            Observation::TextChunk(chunk) if matches!(&chunk.origin, TextOrigin::Assistant) => {
                Some(chunk.text.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        answer, "actual bound backend event",
        "actual guest must deliver the exact backend answer: {diagnostic}"
    );
    let outcomes: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.event {
            Observation::TurnFinished(outcome) => Some(outcome),
            _ => None,
        })
        .collect();
    assert!(
        matches!(outcomes.as_slice(), [TurnOutcome::Completed]),
        "exactly one completed turn is required: {diagnostic}"
    );
    assert!(
        matches!(
            events.last().map(|event| &event.event),
            Some(Observation::TurnFinished(TurnOutcome::Completed))
        ),
        "completed turn must be the final observation: {diagnostic}"
    );
    assert_eq!(status.disposition, Disposition::Accepted, "{diagnostic}");
    assert!(status.message.is_none(), "{diagnostic}");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn real_bound_guest_does_not_redispatch_uncertain_delivery() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let (events, status) = run_bound_prompt(&artifact, Delivery::Uncertain).await;
    assert_uncertain(&events, &status);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn real_bound_guest_cannot_confirm_a_reply_after_session_access_ends() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let (events, status) = run_bound_prompt(&artifact, Delivery::Withdrawn).await;
    assert_uncertain(&events, &status);
}

fn assert_uncertain(events: &[SessionEvent], status: &CommandResult) {
    let diagnostic = format!("status={status:?}; events={events:?}");
    assert!(!diagnostic.contains("internal delivery diagnostic"));
    assert!(!diagnostic.contains(ProviderError::WIT_OUTCOME_UNKNOWN));
    assert!(
        matches!(
            events.last().map(|event| &event.event),
            Some(Observation::TurnFinished(TurnOutcome::Failed))
        ),
        "{diagnostic}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.event, Observation::TurnFinished(TurnOutcome::Completed))),
        "{diagnostic}"
    );
}

#[derive(Clone, Copy)]
enum Delivery {
    Completed,
    Uncertain,
    Withdrawn,
}

async fn run_bound_prompt(artifact: &Path, delivery: Delivery) -> (Vec<SessionEvent>, CommandResult) {
    let mut fixture = Fixture::new(true, artifact).await;
    if matches!(delivery, Delivery::Withdrawn) {
        fixture.withdraw_on_completion();
    }
    fixture
        .backend
        .interrupt_after_delta
        .store(matches!(delivery, Delivery::Uncertain), Ordering::SeqCst);
    assert_eq!(fixture.metadata().await.unwrap(), Some(words_a()));
    fixture.no_backend_delivery();
    let agent = fixture.instance.trogonstack_trogonai_agent();
    let session = fixture
        .store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await
        .unwrap()
        .unwrap()
        .expect("official bound guest must open before delivery proof");
    let session_id = fixture
        .store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await
        .unwrap()
        .unwrap();
    assert!(!session_id.is_empty());
    fixture.no_backend_delivery();
    let receipt = fixture
        .store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "bound-guest-delivery".to_owned(),
                    "answer through the actual bound guest provider".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Pending);
    let reader = fixture
        .store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await
        .unwrap()
        .unwrap()
        .expect("actual guest session events must be available");
    let events = Arc::new(Mutex::new(Vec::new()));
    let (done, receive) = tokio::sync::oneshot::channel();
    reader
        .pipe(
            &mut fixture.store,
            GuestCollect {
                events: events.clone(),
                done: Some(done),
            },
        )
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(15),
        fixture
            .store
            .run_concurrent(async |_accessor| receive.await.expect("actual guest event consumer must be disposed")),
    )
    .await
    .expect("guest session observation stream must finish and drop")
    .unwrap();
    let status = fixture
        .store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_command_status(accessor, session, "bound-guest-delivery".to_owned())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), session.resource_drop_async(&mut fixture.store))
        .await
        .expect("owned guest session must drop within the test watchdog")
        .unwrap();
    if fixture.backend.starts.load(Ordering::SeqCst) != 0 {
        let observations = fixture.backend.observations.clone();
        tokio::time::timeout(
            Duration::from_secs(15),
            fixture.store.run_concurrent(async |_accessor| {
                while observations.drops.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await
        .expect("actual guest provider stream must be dropped")
        .unwrap();
    }
    let events = events.lock().unwrap();
    let diagnostic = format!(
        "status={status:?}; events={events:?}; backend_starts={}; admissions={}; yielded={}; stop_yields={}; eof={}; backend_drops={}",
        fixture.backend.starts.load(Ordering::SeqCst),
        fixture.backend.admissions.load(Ordering::SeqCst),
        fixture.backend.observations.yielded.load(Ordering::SeqCst),
        fixture.backend.observations.stop_yields.load(Ordering::SeqCst),
        fixture.backend.observations.eof.load(Ordering::SeqCst),
        fixture.backend.observations.drops.load(Ordering::SeqCst)
    );
    let turn_id = events.first().expect("guest turn has observations").turn_id;
    assert!(turn_id > 0);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.protocol_version, 1);
        assert_eq!(event.seq, index as u64 + 1);
        assert_eq!(event.session_id, session_id);
        assert_eq!(event.turn_id, turn_id);
    }
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1, "{diagnostic}");
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1, "{diagnostic}");
    assert_eq!(
        fixture.backend.observations.yielded.load(Ordering::SeqCst),
        2,
        "{diagnostic}"
    );
    assert_eq!(
        fixture.backend.observations.stop_yields.load(Ordering::SeqCst),
        usize::from(!matches!(delivery, Delivery::Uncertain)),
        "{diagnostic}"
    );
    assert_eq!(
        fixture.backend.observations.drops.load(Ordering::SeqCst),
        1,
        "{diagnostic}"
    );
    (events.clone(), status)
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires official trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn metadata_query_error_cannot_fall_back_to_an_unbound_provider() {
    let Some(artifact) = support::required_component(ARTIFACT) else {
        return;
    };
    let mut fixture = Fixture::new(true, &artifact).await;
    assert_eq!(fixture.metadata().await.unwrap(), Some(words_a()));
    fixture.policy.deny_sessions.store(true, Ordering::SeqCst);
    let error = fixture
        .metadata()
        .await
        .expect_err("actual current host policy must refuse metadata");
    assert!(
        matches!(&error, wit::ProviderError::Unauthorized(message)
        if message.contains("current host policy refused provider access")),
        "{error:?}"
    );
    let agent = fixture.instance.trogonstack_trogonai_agent();
    let opened = fixture
        .store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&opened, Err(SessionError::Failed(_))),
        "required-bound guest must refuse actual metadata query error: {opened:?}"
    );
    assert_eq!(fixture.policy.tool_reads.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.backend.model_reads.load(Ordering::SeqCst), 0);
    fixture.no_backend_delivery();
}
