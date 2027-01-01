//! Integration tests for native policy component loaders and `LocalHost`
//! opt-in capability preservation.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::model_call_plugin::fixture as model_call_fixture;
use trogonai_harness_host::{
    CancelToken, Capabilities, Entropy, Host, MapEnvironment, NoSecretStore, NoUrlOpener, Tracer,
};
use trogonai_harness_sdk::context::{
    ContextProvider, InitialContextInput, ProviderContext, StaticContextInput, TransientContextInput,
};
use trogonai_harness_sdk::contract::{
    AcceptanceCheck, AttemptBudget, Baseline, CheckId, CheckerError, ContractChecker, ContractId, ContractVerdict,
    ProtectedPattern, TaskContract,
};
use trogonai_harness_sdk::hooks::HookRuntime;
use trogonai_harness_sdk::model_call::{
    AfterCall, BeforeCall, CallDecision, CallIndex, CallMessages, ConversationShape, Excerpt, ExcerptRole,
    ModelCallConnector, ModelCallIndex, ModelCallPlugin, ModelCallPluginError,
};
use trogonai_harness_sdk::provider::{EventStream, Message, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_sdk::search::{
    Progress, ProviderRequest as SearchProviderRequest, ProviderResponse as SearchProviderResponse, SearchProvider,
    SearchProviderError, WebSearchPolicy, default_policy,
};
use trogonai_harness_sdk::{
    Error, HostCapabilities, HostProfile, LocalHostFactory, ModelId, Prompt, RequestId, System,
};
use trogonai_harness_sdk_native::model_call::ModelCallLoadError;
use trogonai_harness_sdk_native::{
    ContractCheckerComponentError, HookComponentError, LocalContractChecker, LocalHooks, LocalHost, LocalModelCall,
    ModelCallComponentError,
};
use trogonai_harness_types::{ProviderUsage, StepId};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let base = std::env::temp_dir().canonicalize().expect("canonical temp dir");
        let path = base.join(format!(
            "trogonai-sdk-native-policy-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn block_bounded<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let waker = Waker::noop();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(waker)) {
            return output;
        }
        assert!(Instant::now() < deadline, "native policy test exceeded 10s deadline");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct FixedEntropy;

impl Entropy for FixedEntropy {
    fn fill(&self, dest: &mut [u8]) {
        for (index, byte) in dest.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_add(0x63);
        }
    }
}

struct MemoryHostFactory(MemoryFileSystem);

impl LocalHostFactory for MemoryHostFactory {
    fn open(&self) -> Result<HostCapabilities, Error> {
        let clock = Arc::new(FixedClock::new());
        let files = Arc::new(self.0.clone());
        let platform = Host::builder(
            Capabilities::SANDBOXED,
            clock.clone(),
            files.clone(),
            Arc::new(OfflineTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_directories(files)
        .with_working_directory(PathBuf::from("/workspace"))
        .build();
        Ok(HostCapabilities {
            platform,
            timer: Arc::new(FixedTimer::on((*clock).clone())),
            entropy: Arc::new(FixedEntropy),
            environment: Arc::new(MapEnvironment::new()),
        })
    }
}

#[derive(Debug)]
struct DummyContextProvider;

#[async_trait]
impl ContextProvider for DummyContextProvider {
    fn id(&self) -> &str {
        "dummy-context"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

struct DummySearchProvider(WebSearchPolicy);

#[async_trait]
impl SearchProvider for DummySearchProvider {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }

    async fn execute(
        &self,
        _request: SearchProviderRequest,
        _progress: &mut (dyn for<'a> FnMut(Progress<'a>) + Send),
    ) -> Result<SearchProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}

struct DummyConnector;

#[async_trait(?Send)]
impl ModelCallConnector for DummyConnector {
    async fn before_call(&self, _input: BeforeCall) -> Result<CallDecision, ModelCallPluginError> {
        Ok(CallDecision::Keep)
    }

    async fn after_call(&self, _input: AfterCall) -> Result<Option<String>, ModelCallPluginError> {
        Ok(None)
    }
}

struct DummyChecker;

#[async_trait(?Send)]
impl ContractChecker for DummyChecker {
    async fn baseline(&self, _contract: &TaskContract) -> Result<Baseline, CheckerError> {
        Ok(Baseline::default())
    }

    async fn evaluate(
        &self,
        _contract: &TaskContract,
        _baseline: &Baseline,
        _cancel: &CancelToken,
    ) -> Result<ContractVerdict, CheckerError> {
        Ok(ContractVerdict::Met { passed: Vec::new() })
    }
}

fn sample_contract() -> TaskContract {
    TaskContract::new(
        ContractId::new("native-contract-1").unwrap(),
        "Verify native profile wiring.",
        vec![
            AcceptanceCheck::new(
                CheckId::new("check-1").unwrap(),
                vec!["true".to_owned()],
                Duration::from_secs(5),
            )
            .unwrap(),
        ],
        vec![ProtectedPattern::new("proof.txt").unwrap()],
        AttemptBudget::new(1).unwrap(),
    )
    .unwrap()
}

fn call_index(call: u64) -> CallIndex {
    CallIndex {
        turn: 1,
        step: StepId::new(call),
        call,
        attempt: 1,
    }
}

fn model_call_index(call: u64) -> ModelCallIndex {
    ModelCallIndex {
        turn: NonZeroU64::new(1).unwrap(),
        step: StepId::new(call),
        call: NonZeroU64::new(call).unwrap(),
        attempt: NonZeroU32::new(1).unwrap(),
    }
}

#[test]
fn native_model_call_loader_executes_real_wasm_component_and_enforces_turn_policy() {
    let dir = TempDir::new("real-model-call");
    let component_path = dir.0.join("model-call-fixture.wasm");
    std::fs::write(&component_path, model_call_fixture::component()).unwrap();

    // 1. Positive load from both explicit absolute path and bytes.
    let from_file = LocalModelCall::load_component_file(&component_path).expect("real WASM fixture loads from file");
    let from_bytes = LocalModelCall::load_component_bytes(model_call_fixture::component())
        .expect("real WASM fixture loads from bytes");

    // 2. Direct WASM execution assertions through ModelCallConnector.
    let keep = block_bounded(from_file.before_call(BeforeCall {
        call: call_index(12),
        shape: ConversationShape::default(),
        excerpts: Vec::new(),
    }));
    assert_eq!(keep, Ok(CallDecision::Keep));

    let append = block_bounded(from_file.before_call(BeforeCall {
        call: call_index(2),
        shape: ConversationShape::default(),
        excerpts: Vec::new(),
    }));
    assert_eq!(append, Ok(CallDecision::Append("plugin note".to_owned())));

    let abort = block_bounded(from_file.before_call(BeforeCall {
        call: call_index(3),
        shape: ConversationShape::default(),
        excerpts: Vec::new(),
    }));
    assert_eq!(abort, Ok(CallDecision::Abort));

    let with_excerpt = block_bounded(from_file.before_call(BeforeCall {
        call: call_index(12),
        shape: ConversationShape::default(),
        excerpts: vec![Excerpt {
            role: ExcerptRole::User,
            text: "hello".to_owned(),
        }],
    }));
    assert_eq!(with_excerpt, Ok(CallDecision::Append("saw excerpt".to_owned())));

    let after = block_bounded(from_file.after_call(AfterCall {
        call: call_index(1),
        model: ModelId::from_static("gpt-4"),
        usage: ProviderUsage::default(),
        replaced: true,
        reply_tool_calls: 0,
    }));
    assert_eq!(after, Ok(Some("replaced".to_owned())));

    // 3. LocalModelCall::plugin withholds excerpts by default and forwards them only when opted in.
    let default_hook = LocalModelCall::plugin(from_bytes.clone()).hook(None);
    let conversation = [Message::user("hello")];
    assert_eq!(
        block_bounded(default_hook.before_call(model_call_index(12), &conversation)),
        CallMessages::Keep
    );
    assert_eq!(
        block_bounded(default_hook.before_call(model_call_index(3), &conversation)),
        CallMessages::Abort
    );

    let excerpt_hook = LocalModelCall::plugin(from_bytes.clone()).with_excerpts().hook(None);
    match block_bounded(excerpt_hook.before_call(model_call_index(12), &conversation)) {
        CallMessages::Replace(messages) => {
            assert!(
                messages
                    .iter()
                    .filter_map(Message::content)
                    .any(|text| text.contains("saw excerpt")),
                "opted-in excerpts must reach the real WASM component"
            );
        }
        other => panic!("expected CallMessages::Replace with saw excerpt, got {other:?}"),
    }

    // 4. End-to-end SDK turn through System executes the live WASM component and injects its note.
    struct CapturingProvider {
        saw_plugin_note: AtomicBool,
        captured: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl StreamProvider for CapturingProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            let texts: Vec<String> = request
                .messages
                .iter()
                .filter_map(Message::content)
                .map(str::to_owned)
                .collect();
            if texts.iter().any(|text| text.contains("plugin note")) {
                self.saw_plugin_note.store(true, Ordering::SeqCst);
            }
            *self.captured.lock().unwrap() = texts;
            Err(ProviderError::BadRequest("captured-for-wasm-assertion".to_owned()))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let files = MemoryFileSystem::new().with_file("/workspace/proof.txt", "ok\n");
    let profile = HostProfile::volatile_read_only(PathBuf::from("/workspace"), Rc::new(MemoryHostFactory(files)))
        .unwrap()
        .with_model_call_plugin(LocalModelCall::plugin(from_bytes))
        .unwrap();
    let provider = Arc::new(CapturingProvider {
        saw_plugin_note: AtomicBool::new(false),
        captured: Mutex::new(Vec::new()),
    });
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    let session = block_bounded(system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("real-wasm-model-call-1").unwrap(),
        "Verify real WASM model-call plugin",
    )))
    .unwrap();
    let err = block_bounded(run.finish()).expect_err("stub provider returns non-retryable refusal");
    assert!(matches!(err, Error::Provider(_)));
    assert!(
        provider.saw_plugin_note.load(Ordering::SeqCst),
        "live WASM model-call component must append `plugin note` into the outgoing turn request: {:?}",
        provider.captured.lock().unwrap()
    );
}

#[test]
fn a_session_end_conflict_leaves_the_status_hook_unregistered() {
    // The handler name is available even if the worker cannot compile the bytes.
    let component = LocalHooks::load_status_hook_bytes("observer", Vec::new(), None).unwrap();
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime.register_session_end(Arc::new(component.clone())).unwrap();

    assert!(matches!(
        LocalHooks::register_status_hook(&mut runtime, &component),
        Err(HookComponentError::DuplicateHandler(_))
    ));

    let view = runtime.freeze();
    assert!(view.has_session_end());
    assert!(!view.has_session_start());
    assert!(!view.has_turn_start());
    assert!(!view.has_attention_required());
    assert!(!view.has_post_turn_end());

    let fresh = LocalHooks::status_hook_view(&component).unwrap();
    assert!(fresh.has_session_start());
    assert!(fresh.has_turn_start());
    assert!(fresh.has_attention_required());
    assert!(fresh.has_post_turn_end());
    assert!(fresh.has_session_end());
    component.shutdown();
}

#[test]
fn native_component_loaders_refuse_relative_paths_and_invalid_bytes() {
    assert!(matches!(
        LocalHooks::load_status_hook_file("relative/hook.wasm", None),
        Err(HookComponentError::PathNotAbsolute(_))
    ));
    assert!(matches!(
        LocalModelCall::load_component_file("relative/model-call.wasm"),
        Err(ModelCallComponentError::PathNotAbsolute(_))
    ));
    assert!(matches!(
        LocalContractChecker::load_component_file("relative/checker.wasm"),
        Err(ContractCheckerComponentError::PathNotAbsolute(_))
    ));

    let dir = TempDir::new("invalid-components");
    let bad_file = dir.0.join("not-wasm.wasm");
    std::fs::write(&bad_file, b"plain text, not wasm").unwrap();

    assert!(matches!(
        LocalModelCall::load_component_file(&bad_file),
        Err(ModelCallComponentError::Load(ModelCallLoadError::NotBinary))
    ));
    assert!(matches!(
        LocalModelCall::load_component_bytes(b"not-binary"),
        Err(ModelCallComponentError::Load(ModelCallLoadError::NotBinary))
    ));
    assert!(matches!(
        LocalModelCall::load_component_bytes(&[0x00, b'a', b's', b'm', 0x01, 0x00, 0x00, 0x00]),
        Err(ModelCallComponentError::Load(ModelCallLoadError::Component(_)))
    ));

    let missing_file = dir.0.join("missing.wasm");
    assert!(matches!(
        LocalHooks::load_status_hook_file(&missing_file, None),
        Err(HookComponentError::Load(_))
    ));
    assert!(matches!(
        LocalContractChecker::load_component_file(&missing_file),
        Err(ContractCheckerComponentError::Load(_))
    ));
}

#[test]
fn local_host_profiles_keep_policy_services_opt_out_by_default_and_preserve_attached_services() {
    let workspace = TempDir::new("workspace");
    let state = TempDir::new("state");

    let default_profile = LocalHost::read_only(&workspace.0).unwrap().profile().unwrap();
    assert!(!default_profile.has_lifecycle_hooks());
    assert!(!default_profile.has_model_call_hook());
    assert!(!default_profile.has_contract_checker());
    assert!(default_profile.task_contract().is_none());
    assert!(!default_profile.has_context_provider());
    assert!(!default_profile.has_search_provider());

    let hooks = HookRuntime::new(Arc::new(Tracer::disabled())).freeze();
    let contract = sample_contract();
    let opted_in_volatile = LocalHost::read_only(&workspace.0)
        .unwrap()
        .with_lifecycle_hooks(hooks.clone())
        .with_model_call_plugin(ModelCallPlugin::new(Arc::new(DummyConnector)))
        .with_contract_checker(Arc::new(DummyChecker))
        .with_task_contract(contract.clone())
        .with_context_provider(Arc::new(DummyContextProvider))
        .with_search_provider(Arc::new(DummySearchProvider(default_policy())))
        .profile()
        .unwrap();
    assert!(opted_in_volatile.has_lifecycle_hooks());
    assert!(opted_in_volatile.has_model_call_hook());
    assert!(opted_in_volatile.has_contract_checker());
    assert_eq!(opted_in_volatile.task_contract(), Some(&contract));
    assert!(opted_in_volatile.has_context_provider());
    assert!(opted_in_volatile.has_search_provider());

    let opted_in_durable = LocalHost::durable_read_only(&workspace.0, &state.0)
        .unwrap()
        .with_lifecycle_hooks(hooks)
        .with_model_call_plugin(ModelCallPlugin::new(Arc::new(DummyConnector)))
        .with_contract_checker(Arc::new(DummyChecker))
        .with_task_contract(contract.clone())
        .with_context_provider(Arc::new(DummyContextProvider))
        .with_search_provider(Arc::new(DummySearchProvider(default_policy())))
        .profile()
        .unwrap();
    assert!(opted_in_durable.has_lifecycle_hooks());
    assert!(opted_in_durable.has_model_call_hook());
    assert!(opted_in_durable.has_contract_checker());
    assert_eq!(opted_in_durable.task_contract(), Some(&contract));
    assert!(opted_in_durable.has_context_provider());
    assert!(opted_in_durable.has_search_provider());
}

#[cfg(trogonai_sdk_embedded_write_tool)]
#[test]
fn only_a_session_granted_file_writes_advertises_the_staged_writer() {
    struct InspectTools {
        writes_granted: bool,
        inspected: AtomicBool,
    }

    #[async_trait]
    impl StreamProvider for InspectTools {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            let offered = |name| request.tools.iter().any(|tool| tool.name.as_str() == name);
            assert!(offered("read_file"));
            assert_eq!(offered("write_file"), self.writes_granted);
            assert!(!offered("shell"));
            self.inspected.store(true, Ordering::SeqCst);
            Err(ProviderError::BadRequest("inspected tools".to_owned()))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let workspace = TempDir::new("writes");
    for writes_granted in [true, false] {
        let profile = LocalHost::read_only(&workspace.0).unwrap().profile().unwrap();
        let provider = Arc::new(InspectTools {
            writes_granted,
            inspected: AtomicBool::new(false),
        });
        let system = System::builder()
            .host(if writes_granted {
                profile.with_file_writes()
            } else {
                profile
            })
            .model(ModelId::new("gpt-4").unwrap())
            .provider(provider.clone())
            .build()
            .unwrap();
        let session = block_bounded(system.open()).unwrap();
        let run = block_bounded(session.start(Prompt::identified(
            RequestId::new("inspect-tools").unwrap(),
            "Inspect the available tools",
        )))
        .unwrap();
        let _outcome = block_bounded(run.finish());
        assert!(provider.inspected.load(Ordering::SeqCst));
    }
}
