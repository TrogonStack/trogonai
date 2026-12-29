#[path = "context_admission_acceptance_tests.rs"]
mod context_admission_tests;

#[path = "hardness_context_acceptance_tests.rs"]
mod hardness_context_acceptance_tests;

#[path = "loop_recovery_acceptance_tests.rs"]
mod loop_recovery_acceptance_tests;

#[path = "model_call_hook_acceptance_tests.rs"]
mod model_call_hook_acceptance_tests;

#[path = "model_call_hook_refusal_tests.rs"]
mod model_call_hook_refusal_tests;

#[path = "parent_turn_delivery_acceptance_tests.rs"]
mod parent_turn_delivery_acceptance_tests;

#[path = "telemetry_acceptance_tests.rs"]
mod telemetry_acceptance_tests;

#[path = "rich_result_acceptance_tests.rs"]
mod rich_result_acceptance_tests;

#[path = "tool_progress_acceptance_tests.rs"]
mod tool_progress_acceptance_tests;

#[path = "provider_finish_acceptance_tests.rs"]
mod provider_finish_acceptance_tests;

#[path = "provider_final_content_tests.rs"]
mod provider_final_content_tests;

#[path = "file_task_acceptance_tests.rs"]
mod file_task_acceptance_tests;

#[path = "empty_turn_tests.rs"]
mod empty_turn_tests;

#[path = "finish_review_acceptance_tests.rs"]
mod finish_review_acceptance_tests;

#[path = "script_refusal_retry_acceptance_tests.rs"]
mod script_refusal_retry_acceptance_tests;

#[path = "parallel_select_acceptance_tests.rs"]
mod parallel_select_acceptance_tests;

#[path = "loop_tool_results_acceptance_tests.rs"]
mod loop_tool_results_acceptance_tests;

#[path = "notes_review_acceptance_tests.rs"]
mod notes_review_acceptance_tests;

#[path = "project_notes_acceptance_tests.rs"]
mod project_notes_acceptance_tests;

#[path = "provider_terminal_settlement_tests.rs"]
mod provider_terminal_settlement_tests;

#[path = "provider_tool_history_tests.rs"]
mod provider_tool_history_tests;

#[path = "turn_completion_pairing_tests.rs"]
mod completion_pairing_tests;

#[path = "turn_execution_tests.rs"]
mod request_budget_tests;

use trogonai_harness_tool_roles::test_components::FILE_TOOLS;

/// Runs `request` on `machine` against a context naming that call, as each
/// production executor does (`ask/tool_machine.rs` sets the context's
/// `call_id` per call): a host-executed tool, such as a file tool
/// component, holds each call to its own identity.
pub(crate) async fn execute_as_its_own_call(
    machine: &crate::tool_runtime::ToolMachine<'_>,
    request: crate::tool_contracts::ToolExecutionRequest<'_>,
) -> Result<crate::tool_contracts::ToolExecutionResult, crate::parallel_execution::ToolRunError> {
    let shared = machine.context;
    let context = trogonai_harness_contracts::ToolContext {
        cancel: shared.cancel.clone(),
        trace_parent: None,
        host: shared.host.clone(),
        session_id: shared.session_id.clone(),
        call_id: request.call.id.clone(),
        mode: shared.mode,
        workspace_roots: shared.workspace_roots.clone(),
        home: shared.home.clone(),
        tool_result_store: shared.tool_result_store.clone(),
    };
    let machine = crate::tool_runtime::ToolMachine {
        context: &context,
        ..*machine
    };
    crate::tool_runtime::execute_authorized(&machine, request).await
}

/// The shipped registry, which has no file tools: only components serve
/// them, so add them with [`register_file_components`].
pub(crate) fn builtin_registry_without_file_tools() -> trogonai_harness_tooling::Registry {
    trogonai_harness_tools::builtin_tools::builtin_registry("/managed/skills")
}

/// Registers the real file-tool components into `registry`, admitted to
/// `root` and reaching it through `files`.
///
/// The file tools are components, never native code, so a test that runs
/// one runs the component the CLI serves.
pub(crate) fn register_file_components(
    registry: &mut trogonai_harness_tooling::Registry,
    files: &trogonai_harness_host::memory::MemoryFileSystem,
    root: &str,
) {
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            registry,
            &FILE_TOOLS,
            std::path::Path::new(root),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "the file tools are components; run mise run harness:components"
    );
}

/// The shipped registry with its file tools served by the real
/// components, admitted to `root` and reaching it through `files`.
pub(crate) fn registry_with_file_tools(
    files: &trogonai_harness_host::memory::MemoryFileSystem,
    root: &str,
) -> trogonai_harness_tooling::Registry {
    let mut registry = builtin_registry_without_file_tools();
    register_file_components(&mut registry, files, root);
    registry
}

/// [`registry_with_file_tools`] reaching `root` through a test's own
/// observing tree, so what it observes is what the components did.
pub(crate) fn registry_with_file_tools_over<T>(observed: &Arc<T>, root: &str) -> trogonai_harness_tooling::Registry
where
    T: trogonai_harness_host::DirectoryTree + trogonai_harness_host::FileSystem + 'static,
{
    let mut registry = builtin_registry_without_file_tools();
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &FILE_TOOLS,
            std::path::Path::new(root),
            Arc::clone(observed) as Arc<dyn trogonai_harness_host::DirectoryTree>,
            Arc::clone(observed) as Arc<dyn trogonai_harness_host::FileSystem>,
        ),
        "the file tools are components; run mise run harness:components"
    );
    registry
}

use crate::prompt_queue::{SteeringBoundaryKind, SteeringBoundaryResult};
use crate::steering_guidance::SteeringBoundarySource;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::{Scope, StopAction};
use trogonai_harness_gateway::capabilities::{Capabilities, CapabilityResolver};
use trogonai_harness_gateway::trace::CallOrigin;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::HostFailureError;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter, TraceContext};
use trogonai_harness_session::conversation_writer::ConversationWriterError;
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{
    CredentialSource, Disposition, HttpStatus, ModelId, RouteRecoveryStatus, TurnPresentationOutcome,
};

use super::*;
use crate::finalization::TurnClosingError;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute};
use crate::runtime_config::GatewayTarget;
use crate::runtime_deps::{SessionWriterLostError, SurfaceContext, TextEmission};
use crate::tool_batch::tests::{Heard, Rows, Words};
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_contracts::provider::Delivery;
use trogonai_harness_host::memory::ScriptedTransport;
use trogonai_harness_session::conversation_event::{
    ConversationEnvelope, append_history_turn_conversation_events, encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_session::conversation_replay::replay_conversation_history;
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_session::{durable_turn_json, parse_durable_turn};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::recovery::{ModelRecoveryAction, ModelRecoveryCause};
use trogonai_harness_types::{
    PersistedToolResult, PersistedToolStatus, ProviderId, ProviderReplay, ProviderSelection, ToolCall, ToolCallId,
};

#[derive(Default)]
struct Closed {
    endings: Mutex<Vec<TurnPresentationOutcome>>,
    finished: Mutex<Vec<FinishedPrompt>>,
    dispositions: Mutex<Vec<Option<Disposition>>>,
    propagated: Mutex<Vec<HistoryTurn>>,
}

#[async_trait(?Send)]
impl TurnClosing for Closed {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.endings.lock().expect("nothing else holds this").push(outcome);
        self.dispositions.lock().unwrap().push(disposition);
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.propagated.lock().unwrap().push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        self.finished.lock().unwrap().push(finished);
        Ok(())
    }
}

#[derive(Default)]
struct Screen {
    latest: Mutex<Option<RouteRecoveryStatus>>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, status: RouteRecoveryStatus) {
        *self.latest.lock().unwrap() = Some(status);
    }
    async fn clear(&self) {
        *self.latest.lock().unwrap() = None;
    }
}

struct Catalog {
    resolved: Cell<usize>,
    capabilities: Option<Capabilities>,
    transitions: std::cell::RefCell<VecDeque<Capabilities>>,
}

impl Catalog {
    fn new() -> Self {
        Self {
            resolved: Cell::new(0),
            capabilities: None,
            transitions: std::cell::RefCell::default(),
        }
    }
}

impl CapabilityResolver for Catalog {
    fn available(&self, model: &ModelId) -> Capabilities {
        self.transitions
            .borrow_mut()
            .pop_front()
            .or_else(|| self.capabilities.clone())
            .unwrap_or_else(|| Capabilities::resolve(model.as_str(), None))
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.resolved.set(self.resolved.get() + 1);
        Ok(self.available(model))
    }
}

struct Surface;

#[async_trait(?Send)]
impl SurfaceContext for Surface {
    async fn append_fixed(&self, _messages: &mut Vec<Message>) {}
    async fn append_current(&self, _messages: &mut Vec<Message>) {}
}

fn a_model() -> ModelId {
    ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id")
}

fn a_job() -> QueuedPrompt {
    QueuedPrompt::new(
        "rename the file",
        PromptRoute {
            model: a_model(),
            authorization: Credential::new("secret").expect("a well-formed credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    )
}

fn a_named_job() -> QueuedPrompt {
    let mut job = a_job();
    job.turn_id = TurnId::new(1);
    job
}

fn yolo_job() -> QueuedPrompt {
    let mut job = a_named_job();
    job.permission.mode = trogonai_harness_contracts::permission::PermissionMode::Yolo;
    job
}

fn a_config() -> RuntimeConfig {
    RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        trogonai_harness_host::CancelToken::new(),
    )
}

#[test]
fn a_stopped_turn_is_recorded_as_interrupted_rather_than_opened() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let screen = Screen::default();
    let catalog = Catalog::new();
    let surface = Surface;
    let config = a_config();
    config.cancel.cancel();
    let job = a_job();

    let seams = TurnExecutionSeams {
        opening: TurnOpeningRuntime {
            capabilities: &catalog,
            surface: &surface,
            tracer: &tracer,
        },
        cancel: &config.cancel,
        clock: &clock,
        closing: &closing,
        lifecycle: LifecycleContext::new(&view, &scope),
        statuses: &screen,
        tracer: &tracer,
        context: TraceContext::default(),
        telemetry: None,
        checkpoints: None,
        failed_prompt_restorer: None,
    };

    let opened = futures_executor::block_on(open_turn(seams, &config, &job, false))
        .expect("a stopped turn is recorded, not failed");
    assert!(matches!(opened, TurnOpened::Interrupted));
    assert_eq!(
        closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Interrupted]
    );
}

#[test]
fn a_recorded_turn_names_the_definition_its_instructions_came_from() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let screen = Screen::default();
    let catalog = Catalog::new();
    let surface = Surface;
    let definition = trogonai_harness_config::PromptPolicy::new("system").shared().digest();
    let mut config = a_config();
    config.preamble.definition = Some(definition);
    config.cancel.cancel();
    let job = a_job();

    let seams = TurnExecutionSeams {
        opening: TurnOpeningRuntime {
            capabilities: &catalog,
            surface: &surface,
            tracer: &tracer,
        },
        cancel: &config.cancel,
        clock: &clock,
        closing: &closing,
        lifecycle: LifecycleContext::new(&view, &scope),
        statuses: &screen,
        tracer: &tracer,
        context: TraceContext::default(),
        telemetry: None,
        checkpoints: None,
        failed_prompt_restorer: None,
    };

    futures_executor::block_on(open_turn(seams, &config, &job, false)).expect("a stopped turn is recorded");
    let propagated = closing.propagated.lock().unwrap();
    let [HistoryTurn::Interrupted(recorded)] = &propagated[..] else {
        panic!("one interrupted turn is recorded, not {propagated:?}");
    };
    assert_eq!(recorded.definition, Some(definition));
    let finished = closing.finished.lock().unwrap();
    assert_eq!(
        finished.iter().map(|prompt| &prompt.turn).collect::<Vec<_>>(),
        [&propagated[0]],
        "the turn kept in memory is the turn written down"
    );
}

#[test]
fn a_turn_that_cannot_start_its_step_state_still_traces_how_it_ended() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("agent")))
        .with_sink(sink.clone());
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let screen = Screen::default();
    let catalog = Catalog::new();
    let surface = Surface;
    let config = a_config();
    let mut job = a_job();
    job.images.push(trogonai_harness_types::chat::ImageAttachment {
        id: 0,
        path: "shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    });

    let seams = TurnExecutionSeams {
        opening: TurnOpeningRuntime {
            capabilities: &catalog,
            surface: &surface,
            tracer: &tracer,
        },
        cancel: &config.cancel,
        clock: &clock,
        closing: &closing,
        lifecycle: LifecycleContext::new(&view, &scope),
        statuses: &screen,
        tracer: &tracer,
        context: TraceContext::default(),
        telemetry: None,
        checkpoints: None,
        failed_prompt_restorer: None,
    };

    let opened = futures_executor::block_on(open_turn(seams, &config, &job, false));
    assert!(matches!(opened, Err(TurnExecutionError::Starting(_))));
    assert!(
        sink.written().contains("prompt_finish") && sink.written().contains("outcome_kind=http_error"),
        "an untraced failure leaves nobody able to account for the turn: {}",
        sink.written()
    );
    assert!(closing.endings.lock().expect("nothing else holds this").is_empty());
}

#[derive(Default)]
struct Said {
    emitted: Mutex<Vec<TextEmission>>,
}

impl Said {
    fn text(&self) -> String {
        self.emitted
            .lock()
            .expect("nothing else holds this")
            .iter()
            .map(TextEmission::text)
            .collect()
    }

    fn operational(&self) -> Vec<String> {
        self.emitted
            .lock()
            .expect("nothing else holds this")
            .iter()
            .filter_map(|emission| match emission {
                TextEmission::Operational(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Said {
    async fn push_text(&self, emission: TextEmission) {
        self.emitted.lock().expect("nothing else holds this").push(emission);
    }
}

#[derive(Default)]
struct Refusals {
    shown: Mutex<Vec<u16>>,
}

#[async_trait(?Send)]
impl HttpFailureSink for Refusals {
    async fn push_http_error(&self, status: HttpStatus, _detail: &str, _credential: Option<CredentialSource>) {
        self.shown.lock().expect("nothing else holds this").push(status.code());
    }
}

/// A provider that hands back the answers it was scripted with, in order.
struct Answering {
    answers: Mutex<VecDeque<Result<ProviderCompletion, ProviderError>>>,
    requests: Mutex<Vec<ProviderRequest>>,
    streamed: Option<String>,
}

impl Answering {
    fn with(answers: Vec<ProviderCompletion>) -> Arc<Self> {
        Self::scripted(answers.into_iter().map(Ok).collect())
    }

    fn scripted(answers: Vec<Result<ProviderCompletion, ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            requests: Mutex::new(Vec::new()),
            streamed: None,
        })
    }

    fn requests(&self) -> Vec<ProviderRequest> {
        self.requests.lock().expect("nothing else holds this").clone()
    }
}

#[async_trait]
impl StreamProvider for Answering {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().expect("nothing else holds this").push(request);
        let completion = self
            .answers
            .lock()
            .expect("nothing else holds this")
            .pop_front()
            .ok_or_else(|| ProviderError::Malformed("asked more often than scripted".into()))??;
        let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();
        if let Some(content) = self.streamed.as_ref().or(completion.content.as_ref()) {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct Serving(Arc<dyn StreamProvider>);

impl TurnProviders for Serving {
    fn serving(&self) -> Arc<dyn StreamProvider> {
        self.0.clone()
    }
}

/// A `Stop` handler that says what it was scripted to say, once.
struct Insists {
    name: trogonai_harness_contracts::HandlerName,
    answer: Mutex<Option<StopAction>>,
}

impl Insists {
    fn saying(action: StopAction) -> Arc<Self> {
        Arc::new(Self {
            name: trogonai_harness_contracts::HandlerName::new("insists").expect("a usable handler name"),
            answer: Mutex::new(Some(action)),
        })
    }
}

impl trogonai_harness_contracts::Hook for Insists {
    fn name(&self) -> &trogonai_harness_contracts::HandlerName {
        &self.name
    }
}

#[async_trait]
impl trogonai_harness_contracts::StopHandler for Insists {
    async fn run(
        &self,
        _input: trogonai_harness_contracts::StopInput,
    ) -> Result<StopAction, trogonai_harness_contracts::HandlerError> {
        Ok(self
            .answer
            .lock()
            .expect("nothing else holds this")
            .take()
            .unwrap_or(StopAction::Allow))
    }
}

fn answering(content: Option<&str>, finish: FinishReason) -> ProviderCompletion {
    ProviderCompletion {
        content: content.map(str::to_owned),
        finish_reason: Some(finish),
        ..ProviderCompletion::default()
    }
}

#[derive(Default)]
struct Tokens(Mutex<Vec<trogonai_harness_types::TurnTokens>>);

#[async_trait]
impl crate::assistant_stream::TurnProgressSink for Tokens {
    async fn phase(&self, _update: trogonai_harness_types::TurnPhaseUpdate) {}

    async fn token_update(&self, tokens: trogonai_harness_types::TurnTokens) {
        self.0.lock().unwrap().push(tokens);
    }
}

/// A session writer check that refuses every time, counting each ask.
struct RefusingWriter {
    refusal: LoadedWritableError,
    checks: AtomicUsize,
}

impl RefusingWriter {
    fn with(refusal: LoadedWritableError) -> Self {
        Self {
            refusal,
            checks: AtomicUsize::new(0),
        }
    }

    fn checks(&self) -> usize {
        self.checks.load(Ordering::Relaxed)
    }
}

#[async_trait(?Send)]
impl SessionWriterCheck for RefusingWriter {
    async fn confirm_session_writer(&self) -> Result<(), LoadedWritableError> {
        self.checks.fetch_add(1, Ordering::Relaxed);
        Err(self.refusal.clone())
    }
}

/// Everything one turn is run against, owned so the seams can borrow it.
struct Rig {
    closing: Closed,
    clock: FixedClock,
    timer: FixedTimer,
    sink: Arc<CapturingTraceSink>,
    tracer: Tracer,
    view: HookRuntimeView,
    scope: Scope,
    screen: Screen,
    catalog: Catalog,
    surface: Surface,
    said: Said,
    heard: Heard,
    refusals: Refusals,
    rows: Rows,
    describer: Words,
    registry: Registry,
    markers: DiffMarkerStyles,
    network: Arc<crate::compaction_trace::SessionTraceJournal>,
    tokens: Tokens,
    restored_prompts: Mutex<Vec<String>>,
    writer: Option<RefusingWriter>,
    usage: Option<Arc<dyn UsageTally>>,
    session_spent: Option<crate::session_spend::SessionTokens>,
    /// The tally and ceiling of the session that started this one, when the
    /// rig runs a child's turn.
    parent_session: Option<(
        crate::session_spend::SessionTokens,
        trogonai_harness_config::MaxSessionTokens,
    )>,
    model_call: Option<Arc<dyn crate::model_call_hook::ModelCallHook>>,
    adoptions: Option<Arc<dyn crate::model_call_hook::AdoptedTranscripts>>,
    steering: std::cell::RefCell<Option<Box<dyn SteeringBoundarySource>>>,
    /// Where the turn's accounting places its calls before the loop
    /// places them further, as a subagent's accounting does.
    origin: std::cell::Cell<CallOrigin>,
}

impl Rig {
    fn new() -> Self {
        Self::hooked(HookRuntimeView::empty())
    }

    fn hooked(view: HookRuntimeView) -> Self {
        let clock = FixedClock::new();
        let sink = Arc::new(CapturingTraceSink::new());
        Self {
            closing: Closed::default(),
            timer: FixedTimer::on(clock.clone()),
            clock,
            tracer: Tracer::disabled()
                .with_scopes(ScopeFilter::configured(Some("agent,permission")))
                .with_sink(sink.clone()),
            sink,
            view,
            scope: Scope::interactive("/workspace"),
            screen: Screen::default(),
            catalog: Catalog::new(),
            network: crate::compaction_trace::SessionTraceJournal::new(crate::diagnostics::SessionDiagnostics::new()),
            tokens: Tokens::default(),
            restored_prompts: Mutex::default(),
            writer: None,
            usage: None,
            session_spent: None,
            parent_session: None,
            model_call: None,
            adoptions: None,
            steering: std::cell::RefCell::default(),
            origin: std::cell::Cell::default(),
            surface: Surface,
            said: Said::default(),
            heard: Heard::default(),
            refusals: Refusals::default(),
            rows: Rows::default(),
            describer: Words,
            registry: crate::tool_batch::tests::registry(),
            markers: DiffMarkerStyles::default(),
        }
    }

    fn traced(&self) -> String {
        self.sink.written()
    }

    fn ended(&self) -> Vec<TurnPresentationOutcome> {
        self.closing.endings.lock().expect("nothing else holds this").clone()
    }

    fn network_calls(&self) -> Vec<trogonai_harness_gateway::TracedNetworkCall> {
        self.network.lock().network_calls().to_vec()
    }

    fn run(&self, config: &RuntimeConfig, job: &QueuedPrompt, provider: &Serving) -> Result<(), TurnExecutionError> {
        self.run_showing(config, job, provider, &VerifiedAttachments::none())
    }

    fn run_showing(
        &self,
        config: &RuntimeConfig,
        job: &QueuedPrompt,
        provider: &Serving,
        images: &VerifiedAttachments,
    ) -> Result<(), TurnExecutionError> {
        self.run_with_tools(config, job, provider, images, None)
    }

    fn run_with_tools(
        &self,
        config: &RuntimeConfig,
        job: &QueuedPrompt,
        provider: &Serving,
        images: &VerifiedAttachments,
        tool_override: Option<&ToolDispatchSeams<'_>>,
    ) -> Result<(), TurnExecutionError> {
        let mut accounting = TurnAccounting {
            clock: &self.clock,
            origin: self.origin.get(),
            cancel: &config.cancel,
            observation: None,
            telemetry: None,
            network: Some(&*self.network as &dyn crate::gateway_step::NetworkJournal),
        };
        let mut steering = self.steering.borrow_mut();
        let parent_budget = self
            .parent_session
            .as_ref()
            .map(|(tokens, ceiling)| crate::session_spend::SessionBudget::new(tokens, *ceiling, None));
        crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
            let tools = tool_override.unwrap_or(tools);
            let seams = TurnRunSeams {
                capabilities: &self.catalog,
                surface: &self.surface,
                parent: None,
                providers: provider,
                credential: TurnCredential {
                    active: Credential::new("secret").expect("a well-formed credential").into(),
                    source: None,
                    account_id: None,
                    bound_host_provider: None,
                    refresher: None,
                },
                accounting: &mut accounting,
                checkpoints: None,
                failed_prompt_restorer: Some(self),
                session_writer: self.writer.as_ref().map(|writer| writer as &dyn SessionWriterCheck),
                advisor: None,
                clock: &self.clock,
                timer: &self.timer,
                text: &self.said,
                notices: &self.heard,
                errors: &self.refusals,
                statuses: &self.screen,
                rows: &self.rows,
                describer: &self.describer,
                registry: &self.registry,
                diff_markers: &self.markers,
                progress: Some(&self.tokens),
                semantic: None,
                usage: self.usage.as_deref(),
                session_spent: self.session_spent.as_ref(),
                parent_budget: parent_budget.as_ref(),
                rejected: None,
                failed: None,
                full_detail: None,
                inner_usage: None,
                activity: None,
                preparation: OutputPreparation {
                    store_available: false,
                    limit: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
                },
                closing: &self.closing,
                lifecycle: LifecycleContext::new(&self.view, &self.scope),
                tools,
                tracer: &self.tracer,
                context: TraceContext::default(),
                steering: steering
                    .as_deref_mut()
                    .map(|steering| steering as &mut dyn SteeringBoundarySource),
                subagent_status_renderer: None,
                model_call: self.model_call.as_deref(),
                adoptions: self.adoptions.as_deref(),
                history_recovery: None,
            };
            futures_executor::block_on(run_prompt(
                seams,
                TurnRun {
                    config,
                    job,
                    context_enabled: false,
                    images,
                    vision_tool_registered: false,
                    offered_tools: if tool_override.is_some() {
                        self.registry.tools().map(|tool| tool.spec().clone()).collect()
                    } else {
                        Vec::new()
                    },
                },
            ))
        })
    }
}

#[test]
fn a_turn_whose_model_answers_ends_on_what_it_said() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![answering(Some("renamed it"), FinishReason::Stop)]));

    rig.run(&config, &job, &serving).expect("the turn answered");

    assert!(
        rig.said.text().contains("renamed it"),
        "the person never saw the answer: {:?}",
        rig.said.text()
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(
        rig.traced().contains("outcome_kind=assistant"),
        "the turn did not account for how it ended: {}",
        rig.traced()
    );
}

fn bank_iban() -> crate::tool_contracts::SelectedDynamicTool {
    bank_tool("mcp_bank_get_iban", "The account's IBAN.")
}

fn bank_tool(name: &str, description: &str) -> crate::tool_contracts::SelectedDynamicTool {
    crate::tool_contracts::SelectedDynamicTool {
        name: name.to_owned(),
        schema_json: format!(r#"{{"name":"{name}","description":"{description}","inputSchema":{{"type":"object"}}}}"#),
        mcp_binding: None,
    }
}

/// The first request of a turn whose host offers `upfront` and registers both MCP search tools.
fn first_request_offering(upfront: crate::tool_contracts::UpfrontMcpTools) -> ProviderRequest {
    first_request_offering_with(upfront, false)
}

/// [`first_request_offering`], for a turn whose skills section left skills out when
/// `skills_omitted`.
fn first_request_offering_with(
    upfront: crate::tool_contracts::UpfrontMcpTools,
    skills_omitted: bool,
) -> ProviderRequest {
    first_request_serving(upfront, skills_omitted, Vec::new(), a_named_job())
}

/// The first request of `job`, on a host that offers `upfront`, serves `catalog` and registers
/// both MCP search tools.
fn first_request_serving(
    upfront: crate::tool_contracts::UpfrontMcpTools,
    skills_omitted: bool,
    catalog: Vec<crate::tool_contracts::SelectedDynamicTool>,
    job: QueuedPrompt,
) -> ProviderRequest {
    let mut rig = Rig::new();
    for name in ["capability_search", "mcp_select_tool"] {
        rig.registry
            .register(crate::tool_batch::tests::Described::registered(
                name,
                trogonai_harness_types::ToolActivityKind::Read,
            ))
            .expect("distinct names");
    }
    let mut config = a_config();
    config.preamble.skills_omitted = skills_omitted;
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    let serving = Serving(provider.clone());

    crate::step_dispatch::tests::with_permissive_tools_serving(&config.cancel, upfront, catalog, |tools| {
        rig.run_with_tools(&config, &job, &serving, &VerifiedAttachments::none(), Some(tools))
    })
    .expect("the turn answered");

    provider
        .requests()
        .into_iter()
        .next()
        .expect("the turn asked the model")
}

fn offered_names(request: &ProviderRequest) -> Vec<&str> {
    request.tools.iter().map(|tool| tool.name.as_str()).collect()
}

#[test]
fn tools_the_host_offers_up_front_are_in_the_first_request() {
    let first = first_request_offering(crate::tool_contracts::UpfrontMcpTools {
        tools: vec![bank_iban()],
        complete: false,
    });

    assert_eq!(
        first
            .selected_dynamic
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["mcp_bank_get_iban"]
    );
}

#[test]
fn a_turn_offering_every_mcp_tool_up_front_leaves_search_out() {
    let first = first_request_offering(crate::tool_contracts::UpfrontMcpTools {
        tools: vec![bank_iban()],
        complete: true,
    });

    let offered = offered_names(&first);
    assert!(
        !offered.contains(&"capability_search") && !offered.contains(&"mcp_select_tool"),
        "search has nothing left to find; offered={offered:?}"
    );
    assert!(offered.contains(&"read_file"), "other tools stay; offered={offered:?}");
}

#[test]
fn a_turn_offering_every_mcp_tool_keeps_capability_search_while_skills_are_left_out() {
    let first = first_request_offering_with(
        crate::tool_contracts::UpfrontMcpTools::offered(vec![bank_iban()], 1, true),
        true,
    );

    let offered = offered_names(&first);
    assert!(
        offered.contains(&"capability_search"),
        "capability_search is the only way to find the skills left out; offered={offered:?}"
    );
    assert!(
        !offered.contains(&"mcp_select_tool"),
        "select has nothing left to find; offered={offered:?}"
    );
}

#[test]
fn a_turn_with_an_mcp_tool_left_behind_search_keeps_search() {
    let first = first_request_offering(crate::tool_contracts::UpfrontMcpTools {
        tools: vec![bank_iban()],
        complete: false,
    });

    let offered = offered_names(&first);
    assert!(
        offered.contains(&"capability_search") && offered.contains(&"mcp_select_tool"),
        "a deferred tool is only reachable through search; offered={offered:?}"
    );
}

fn bank_balance() -> crate::tool_contracts::SelectedDynamicTool {
    bank_tool("mcp_bank_get_balance", "The account's balance.")
}

/// An earlier turn, saved and read back, in which the model selected `mcp_bank_get_balance`
/// through `mcp_select_tool` and then called `mcp_bank_get_iban` without selecting it.
fn a_saved_turn_that_used_dynamic_tools() -> HistoryTurn {
    let call = |id: &str, name: &str| {
        ToolCall::local(
            ToolCallId::new(id).unwrap(),
            ToolName::new(name).unwrap(),
            "{}".to_owned(),
        )
    };
    let select = call("call-select", "mcp_select_tool");
    let mut selected = PersistedToolResult::new(
        select.id.clone(),
        select.name.clone(),
        PersistedToolStatus::Success,
        "selected",
    );
    selected.memory = ToolResultMemory::inline(8, 8, false).observing(trogonai_harness_types::ToolResultObservations {
        selected_dynamic_tool: Some("mcp_bank_get_balance".to_owned()),
        ..trogonai_harness_types::ToolResultObservations::default()
    });
    let direct = call("call-iban", "mcp_bank_get_iban");
    let answered = PersistedToolResult::new(
        direct.id.clone(),
        direct.name.clone(),
        PersistedToolStatus::Success,
        "DE00",
    );
    let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(UserTurn::new("check the account"), "done");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![select], vec![selected]));
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![direct], vec![answered]));
    parse_durable_turn(&durable_turn_json(&HistoryTurn::Assistant(Box::new(turn)))).unwrap()
}

fn first_request_after_dynamic_tools(catalog: Vec<crate::tool_contracts::SelectedDynamicTool>) -> ProviderRequest {
    let mut job = a_named_job();
    job.history.push(a_saved_turn_that_used_dynamic_tools());
    first_request_serving(crate::tool_contracts::UpfrontMcpTools::default(), false, catalog, job)
}

fn dynamic_names(request: &ProviderRequest) -> Vec<&str> {
    request.selected_dynamic.iter().map(|tool| tool.name.as_str()).collect()
}

#[test]
fn a_new_prompt_offers_the_dynamic_tools_earlier_turns_selected_in_the_same_order() {
    let first = first_request_after_dynamic_tools(vec![bank_iban(), bank_balance()]);

    assert_eq!(dynamic_names(&first), ["mcp_bank_get_balance", "mcp_bank_get_iban"]);
}

#[test]
fn a_dynamic_tool_the_catalog_no_longer_serves_is_not_offered_again() {
    let first = first_request_after_dynamic_tools(vec![bank_iban()]);

    assert_eq!(dynamic_names(&first), ["mcp_bank_get_iban"]);
}

#[test]
fn final_provider_message_boundaries_survive_durable_resume() {
    let content = " **Checking the result.**\n\n**All checks passed.** ";
    let (commentary, final_answer) = content.split_once("\n\n").unwrap();
    let parts = serde_json::json!([
        {"type":"message", "phase":"commentary", "offset":0, "length":commentary.len()},
        {"type":"message", "phase":"final_answer", "offset":commentary.len() + 2, "length":final_answer.len()}
    ]);
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.provider = ProviderId::Codex;
    let expected = ProviderReplay {
        source: ProviderSelection {
            provider: job.provider,
            model: job.route.model.clone(),
        },
        parts_json: parts.to_string(),
    };
    let provider = Answering::with(vec![ProviderCompletion {
        provider_state_json: Some(expected.parts_json.clone()),
        ..answering(Some(content), FinishReason::Stop)
    }]);
    rig.run(&config, &job, &Serving(provider))
        .expect("the provider answered");
    let finished = rig.closing.finished.lock().unwrap()[0].turn.clone();
    let HistoryTurn::Assistant(answer) = &finished else {
        panic!("the turn ended on an assistant answer");
    };
    assert_eq!(answer.assistant, content);
    assert_eq!(
        answer.provider_replay.as_ref(),
        Some(&expected),
        "the production finalization must retain the provider's message boundaries"
    );

    let durable = parse_durable_turn(&durable_turn_json(&finished)).expect("the durable turn reopens");
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, &finished).expect("the finished turn is journaled");
    let log: String = events
        .into_iter()
        .enumerate()
        .map(|(index, event)| {
            encode_conversation_frame(&ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq: u64::try_from(index + 1).expect("sequence"),
                timestamp_ms: 0,
                event,
            })
            .expect("a durable conversation frame")
        })
        .collect();
    let (history, _, open_work) =
        replay_conversation_history(&log, u64::try_from(log.len()).unwrap(), None).expect("the conversation reopens");
    assert!(open_work.is_none());
    assert_eq!(history, [durable]);

    let resumed = Rig::new();
    let mut next = a_named_job();
    next.provider = job.provider;
    next.history = history;
    let provider = Answering::with(vec![answering(Some("Next answer."), FinishReason::Stop)]);
    resumed
        .run(&config, &next, &Serving(provider.clone()))
        .expect("the resumed turn answers");
    let requests = provider.requests();
    let prior_answer = requests[0]
        .messages
        .iter()
        .find(|message| message.content() == Some(content))
        .expect("the prior assistant answer reaches the next provider request");
    assert_eq!(prior_answer.provider_replay(), Some(&expected));
    let transport = Arc::new(ScriptedTransport::new());
    let codex = trogonai_harness_gateway::CodexStreamProvider::new(
        transport.clone(),
        Credential::new("fixture").unwrap(),
        CredentialSource::HostManaged,
    );
    assert!(futures_executor::block_on(codex.stream(requests[0].clone())).is_err());
    let sent = transport.sent();
    assert_eq!(sent.len(), 1, "the resumed request reaches the HTTP seam");
    let wire: serde_json::Value = serde_json::from_slice(sent[0].body.as_ref().unwrap()).unwrap();
    let assistant: Vec<_> = wire["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["role"] == "assistant")
        .cloned()
        .collect();
    assert_eq!(
        assistant,
        [
            serde_json::json!({"type":"message", "role":"assistant", "status":"completed", "phase":"commentary", "content":[{"type":"output_text", "text":commentary, "annotations":[]}]}),
            serde_json::json!({"type":"message", "role":"assistant", "status":"completed", "phase":"final_answer", "content":[{"type":"output_text", "text":final_answer, "annotations":[]}]})
        ]
    );
}

#[test]
fn clipped_completion_replay_is_not_bound_to_a_longer_streamed_answer() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Codex;
    let provider = Answering {
        answers: Mutex::new(VecDeque::from([Ok(ProviderCompletion {
            provider_state_json: Some(r#"[{"type":"message","phase":"final_answer","offset":0,"length":5}]"#.into()),
            ..answering(Some("Saved"), FinishReason::Stop)
        })])),
        requests: Mutex::new(Vec::new()),
        streamed: Some("Saved complete answer.".into()),
    };
    rig.run(&config, &job, &Serving(Arc::new(provider))).unwrap();
    let finished = rig.closing.finished.lock().unwrap();
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("the turn ended on an answer");
    };
    assert_eq!(answer.assistant, "Saved complete answer.");
    assert!(answer.provider_replay.is_none());
}

#[test]
fn provider_state_follows_tool_rounds_into_the_next_request_and_durable_execution() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Codex;
    let parts = r#"[{"type":"reasoning","encrypted_content":"tool-step-state"}]"#;
    let provider = Answering::with(vec![
        ProviderCompletion {
            provider_state_json: Some(parts.into()),
            tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
            ..answering(Some("Reading."), FinishReason::ToolCalls)
        },
        answering(Some("Read it."), FinishReason::Stop),
    ]);
    rig.run(&config, &job, &Serving(provider.clone())).unwrap();
    let requests = provider.requests();
    let replay = requests[1]
        .messages
        .iter()
        .find_map(Message::provider_replay)
        .expect("the next tool iteration keeps the provider state");
    assert_eq!(replay.parts_json, parts);
    let finished = rig.closing.finished.lock().unwrap();
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("the turn ended on an answer");
    };
    assert_eq!(answer.execution.tool_steps.len(), 1);
    assert_eq!(answer.execution.tool_steps[0].provider_replay.as_ref(), Some(replay));
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let mut messages = Vec::new();
    trogonai_harness_session::append_history_messages(&mut messages, &[restored]);
    assert!(messages.iter().any(|message| message.provider_replay() == Some(replay)));
}

#[test]
fn provider_replay_is_dropped_when_the_resumed_request_changes_route_or_model() {
    let source = trogonai_harness_types::ProviderSelection {
        provider: trogonai_harness_types::ProviderId::Codex,
        model: a_model(),
    };
    for (provider, model) in [
        (trogonai_harness_types::ProviderId::Grok, source.model.clone()),
        (
            trogonai_harness_types::ProviderId::Codex,
            ModelId::new("other-model").unwrap(),
        ),
    ] {
        let rig = Rig::new();
        let config = a_config();
        let mut job = a_named_job();
        job.provider = provider;
        job.route.model = model;
        let turn = HistoryTurn::Assistant(Box::new(
            trogonai_harness_types::AssistantHistoryTurn::new(UserTurn::new("before"), "prior answer").replaying(
                trogonai_harness_types::ProviderReplay {
                    source: source.clone(),
                    parts_json: r#"[{"type":"reasoning","encrypted_content":"private-state"}]"#.into(),
                },
            ),
        ));
        job.history.push(
            trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&turn)).unwrap(),
        );
        let provider = Answering::with(vec![answering(Some("next answer"), FinishReason::Stop)]);
        rig.run(&config, &job, &Serving(provider.clone())).unwrap();
        let requests = provider.requests();
        assert!(
            requests[0]
                .messages
                .iter()
                .any(|message| message.content() == Some("prior answer"))
        );
        assert!(
            requests[0]
                .messages
                .iter()
                .all(|message| message.provider_replay().is_none())
        );
    }
}

#[test]
fn a_replayed_stop_candidate_is_not_duplicated_in_the_resumed_conversation() {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "verify once more".into(),
        }))
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let config = a_config();
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Codex;
    let provider = Answering::with(vec![
        ProviderCompletion {
            provider_state_json: Some(r#"[{"type":"message","phase":"commentary","offset":0,"length":12}]"#.into()),
            ..answering(Some("First draft."), FinishReason::Stop)
        },
        ProviderCompletion {
            provider_state_json: Some(r#"[{"type":"message","phase":"final_answer","offset":0,"length":15}]"#.into()),
            ..answering(Some("Checked answer."), FinishReason::Stop)
        },
    ]);
    rig.run(&config, &job, &Serving(provider)).unwrap();
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(
        finished[0].presentation_text.as_deref(),
        Some("First draft.\nChecked answer."),
        "completed output must retain the whole Stop continuation presentation"
    );
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("the turn ended on an answer");
    };
    assert_eq!(answer.assistant, "Checked answer.");
    assert_eq!(
        answer.provider_replay.as_ref().unwrap().parts_json,
        r#"[{"type":"message","phase":"final_answer","offset":0,"length":15}]"#
    );
    let turn =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let mut messages = Vec::new();
    trogonai_harness_session::append_history_messages(&mut messages, &[turn]);
    let answers: Vec<_> = messages
        .iter()
        .filter(|message| message.role() == trogonai_harness_types::Role::Assistant)
        .collect();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0].content(), Some("First draft."));
    assert_eq!(answers[1].content(), Some("Checked answer."));
    assert!(answers.iter().all(|message| message.provider_replay().is_some()));
}

fn replayed_stop_candidate_after_failure(
    second: Result<ProviderCompletion, ProviderError>,
) -> Result<(), TurnExecutionError> {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "verify once more".into(),
        }))
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(2);
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Codex;
    let provider = Answering::scripted(vec![
        Ok(ProviderCompletion {
            provider_state_json: Some(r#"[{"type":"message","phase":"commentary","offset":0,"length":12}]"#.into()),
            ..answering(Some("First draft."), FinishReason::Stop)
        }),
        second,
    ]);
    let result = rig.run(&config, &job, &Serving(provider));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let finished = rig.closing.finished.lock().unwrap();
    let turn =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let mut messages = Vec::new();
    trogonai_harness_session::append_history_messages(&mut messages, &[turn]);
    let first_occurrences: usize = messages
        .iter()
        .filter(|message| message.role() == trogonai_harness_types::Role::Assistant)
        .map(|message| message.content().unwrap_or_default().matches("First draft.").count())
        .sum();
    assert_eq!(
        first_occurrences, 1,
        "history repeats the retained candidate: {messages:?}"
    );
    assert!(messages.iter().any(|message| message.provider_replay().is_some()));
    assert!(
        finished[0]
            .presentation_text
            .as_deref()
            .is_some_and(|text| text.contains("First draft."))
    );
    result
}

#[test]
fn a_replayed_stop_candidate_is_not_duplicated_after_the_step_budget_expires() {
    replayed_stop_candidate_after_failure(Ok(ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("t-read", "peek_file")],
        ..answering(Some("Reading."), FinishReason::ToolCalls)
    }))
    .unwrap();
}

#[test]
fn a_replayed_stop_candidate_is_not_duplicated_after_a_length_limited_tool_answer() {
    replayed_stop_candidate_after_failure(Ok(ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("t-read", "peek_file")],
        ..answering(Some("Reading."), FinishReason::Length)
    }))
    .unwrap();
}

#[test]
fn a_replayed_stop_candidate_is_not_duplicated_after_a_refused_request() {
    replayed_stop_candidate_after_failure(Err(ProviderError::BadRequest("unsupported field".into()))).unwrap();
}

#[test]
fn a_replayed_stop_candidate_is_not_duplicated_after_a_malformed_completion() {
    let result = replayed_stop_candidate_after_failure(Ok(ProviderCompletion {
        provider_state_json: Some("{}".into()),
        ..answering(Some("Final answer."), FinishReason::Stop)
    }));
    assert!(matches!(result, Err(TurnExecutionError::Replay(_))));
}

#[test]
fn configured_reasoning_objects_remain_accepted_and_bound_to_their_provider() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::parse("configured-fixture").unwrap();
    let parts = r#"{"reasoning_details":[{"signature":"signed"}],"_tool_call_ids":[]}"#;
    let provider = Answering::with(vec![ProviderCompletion {
        provider_state_json: Some(parts.into()),
        ..answering(Some("Final answer."), FinishReason::Stop)
    }]);
    rig.run(&config, &job, &Serving(provider)).unwrap();
    let finished = rig.closing.finished.lock().unwrap();
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("the turn ended on an answer");
    };
    let replay = answer.provider_replay.as_ref().unwrap();
    assert_eq!(replay.source.provider, job.provider);
    assert_eq!(replay.parts_json, parts);
}

#[test]
fn malformed_or_oversized_provider_replay_cannot_enter_durable_history() {
    for parts in ["{}".to_owned(), "[".repeat(ProviderReplay::MAX_BYTES + 1)] {
        let rig = Rig::new();
        let config = a_config();
        let mut job = a_named_job();
        job.provider = trogonai_harness_types::ProviderId::Codex;
        let provider = Answering::with(vec![ProviderCompletion {
            provider_state_json: Some(parts),
            ..answering(Some("Final answer."), FinishReason::Stop)
        }]);
        assert!(matches!(
            rig.run(&config, &job, &Serving(provider)),
            Err(TurnExecutionError::Replay(_))
        ));
        assert!(rig.closing.finished.lock().unwrap().is_empty());
    }
}

#[test]
fn a_turn_whose_model_answers_journals_the_network_call_when_something_is_listening() {
    // `run_prompt` is the same production entry point every other test in
    // this module drives; the only thing faked here, as everywhere else
    // in this file, is the provider on the wire. What is real is the
    // `SettledTurn::metric` capture in this module and `SessionTraceJournal`,
    // the same journal type production wires into `TurnRunSeams::network`.
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![answering(Some("renamed it"), FinishReason::Stop)]));

    rig.run(&config, &job, &serving).expect("the turn answered");

    let calls = rig.network_calls();
    assert_eq!(
        calls.len(),
        1,
        "the settled attempt's metric must reach the journal, not be dropped: {calls:?}"
    );
    assert!(
        calls[0].status().is_some_and(|status| status.is_ok()),
        "an answered turn journals a successful call: {calls:?}"
    );
}

#[test]
fn a_journaled_call_names_its_turn_its_step_and_what_it_was_for() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![answering(Some("renamed it"), FinishReason::Stop)]));

    rig.run(&config, &job, &serving).expect("the turn answered");

    let calls = rig.network_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let origin = calls[0].origin();
    assert_eq!(origin.turn.map(NonZeroU64::get), Some(job.turn_id.get()));
    assert!(origin.step.is_some(), "{calls:?}");
    assert_eq!(origin.subagent, None);
    assert_eq!(calls[0].purpose(), Some(trogonai_harness_gateway::ModelPurpose::Agent));
    assert!(!calls[0].is_retry());
}

#[test]
fn a_subagents_calls_count_against_the_parent_turn_that_started_it() {
    let rig = Rig::new();
    let parent_turn = NonZeroU64::new(41);
    let subagent = NonZeroU64::new(3);
    rig.origin.set(CallOrigin {
        turn: parent_turn,
        step: None,
        subagent,
    });
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![answering(Some("renamed it"), FinishReason::Stop)]));

    rig.run(&config, &job, &serving).expect("the turn answered");

    let calls = rig.network_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let origin = calls[0].origin();
    assert_eq!(origin.turn, parent_turn, "not the child's own turn number");
    assert_eq!(origin.subagent, subagent);
    assert!(origin.step.is_some(), "{calls:?}");
}

#[test]
fn a_model_that_wrote_nothing_leaves_an_explicit_failure_notice() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![answering(None, FinishReason::Stop)]));

    rig.run(&config, &job, &serving).expect("the turn answered");

    assert_eq!(
        rig.said.operational(),
        ["The provider returned no answer. Please retry the request.\n"]
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn an_answer_the_provider_did_not_finish_ends_the_turn_on_the_failure() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![answering(
        Some("about to call"),
        FinishReason::ToolCalls,
    )]));

    let ran = rig.run(&config, &job, &serving);

    assert!(
        matches!(
            ran,
            Err(TurnExecutionError::Unusable(UnusableAnswer::InvalidToolFinish {
                rejected_calls: 0
            }))
        ),
        "an answer that finished on tool calls it never made was used anyway: {ran:?}"
    );
    assert!(
        rig.traced().contains("provider_tool_finish_missing_calls"),
        "the answer was thrown out without saying why: {}",
        rig.traced()
    );
}

/// The wiring, not either end of it.
///
/// [`crate::step_dispatch`] is tested against a step's calls directly and
/// the loop is tested against answers carrying none, so a loop that built
/// the driver's seams and never called it would pass both. This is the only
/// test that fails if the two are not joined.
#[test]
fn a_step_of_reads_nobody_has_to_see_runs_them_and_takes_another_step() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.permission.mode = trogonai_harness_contracts::permission::PermissionMode::Yolo;
    let serving = Serving(Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![
                crate::tool_batch::tests::call("a-call", "peek_file"),
                crate::tool_batch::tests::call("b-call", "peek_file"),
            ],
            ..answering(Some("reading both"), FinishReason::ToolCalls)
        },
        answering(Some("read them both"), FinishReason::Stop),
    ]));

    rig.run(&config, &job, &serving)
        .expect("a step of reads nobody has to be asked about");

    let said = rig.said.text();
    assert!(
        said.contains("read them both"),
        "the turn never took the step after its tools ran: {said:?}"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

/// The serial half of the driver, reached through the loop.
///
/// The companion above runs its step's calls all at once, which is a
/// different arm of the same dispatcher. This one leaves the job in the
/// mode a person is asked about each call in, so the step goes down the
/// ladder one call at a time and the turn takes another step after it.
#[test]
fn a_step_asking_about_a_call_one_at_a_time_runs_it_and_takes_another_step() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
            ..answering(Some("reading it"), FinishReason::ToolCalls)
        },
        answering(Some("read it"), FinishReason::Stop),
    ]));

    rig.run(&config, &job, &serving)
        .expect("a call a person allowed one at a time");

    let said = rig.said.text();
    assert!(
        said.contains("read it"),
        "the turn never took the step after its call ran: {said:?}"
    );
    assert_eq!(
        crate::step_dispatch::tests::endings(&rig.rows),
        [trogonai_harness_types::result::ToolOutcomeKind::Completed],
        "the call the model asked for was answered without being run"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_lost_session_writer_stops_the_turn_before_the_completions_tool_calls_run() {
    let mut rig = Rig::new();
    rig.writer = Some(RefusingWriter::with(LoadedWritableError::WriterParked));
    let config = a_config();
    let job = a_named_job();
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("unsaved-tool", "peek_file")],
            ..answering(None, FinishReason::ToolCalls)
        },
        answering(Some("never requested"), FinishReason::Stop),
    ]);
    let serving = Serving(provider.clone());

    let stopped = rig.run(&config, &job, &serving);

    assert!(
        matches!(
            stopped,
            Err(TurnExecutionError::Attempting(AttemptLoopError::SessionWriterLost(
                SessionWriterLostError::WriterParked
            )))
        ),
        "the turn went on without its session: {stopped:?}"
    );
    assert_eq!(rig.writer.as_ref().map(RefusingWriter::checks), Some(1));
    assert!(
        crate::step_dispatch::tests::endings(&rig.rows).is_empty(),
        "a call ran in a session this run no longer owns"
    );
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn a_session_writer_check_that_fails_for_another_reason_does_not_stop_the_turn() {
    let mut rig = Rig::new();
    rig.writer = Some(RefusingWriter::with(LoadedWritableError::Writer(
        ConversationWriterError::Host(HostFailureError::PermissionDenied),
    )));
    let config = a_config();
    let job = a_named_job();
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("saved-tool", "peek_file")],
            ..answering(None, FinishReason::ToolCalls)
        },
        answering(Some("Done."), FinishReason::Stop),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving)
        .expect("a check that cannot say who owns the session lets the turn go on");

    assert_eq!(rig.writer.as_ref().map(RefusingWriter::checks), Some(2));
    assert_eq!(
        crate::step_dispatch::tests::endings(&rig.rows),
        [trogonai_harness_types::result::ToolOutcomeKind::Completed]
    );
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(
        rig.traced()
            .contains("session writer check failed err=permission denied"),
        "the failed check was not written down: {}",
        rig.traced()
    );
}

#[test]
fn a_malformed_call_is_diagnosed_unexecuted_and_one_corrected_call_runs() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.permission.mode = trogonai_harness_contracts::permission::PermissionMode::Yolo;
    let mut malformed = crate::tool_batch::tests::call("call_bad", "peek_file");
    malformed.arguments_json = "{\"path\":\"TROGONAI_REJECTED_SOURCE_SENTINEL".to_owned();
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![malformed],
            ..answering(Some("reading"), FinishReason::ToolCalls)
        },
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("call_good", "peek_file")],
            ..answering(Some("reading again"), FinishReason::ToolCalls)
        },
        answering(Some("read it"), FinishReason::Stop),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving)
        .expect("a malformed call is a refusal the model can repair");

    assert_eq!(
        crate::step_dispatch::tests::endings(&rig.rows),
        [trogonai_harness_types::result::ToolOutcomeKind::Completed],
        "only the corrected call may run, and only once"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let refusal = requests[1]
        .messages
        .iter()
        .find_map(|message| match message {
            trogonai_harness_types::Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("the refusal reached the next request");
    let parsed: serde_json::Value = serde_json::from_str(&refusal).expect("a JSON refusal body");
    assert_eq!(parsed["error"]["details"]["failure"], "truncated");
    trogonai_harness_gateway::request_body(&requests[1])
        .expect("the continuation after a refused call must still encode for the wire");
    for request in &requests {
        let sent = format!("{:?}", request.messages);
        assert!(
            !sent.contains("TROGONAI_REJECTED_SOURCE_SENTINEL"),
            "a later request repeated the rejected arguments: {sent}"
        );
    }
}

/// A server that numbers its calls per response asks for `call_0` in every step.
#[test]
fn a_provider_numbering_calls_per_response_completes_a_multi_step_turn() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    job.permission.mode = trogonai_harness_contracts::permission::PermissionMode::Yolo;
    let step = |text: &str| ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("call_0", "peek_file")],
        ..answering(Some(text), FinishReason::ToolCalls)
    };
    let provider = Answering::with(vec![
        step("reading"),
        step("reading again"),
        step("and again"),
        answering(Some("done"), FinishReason::Stop),
    ]);

    let result = rig.run(&config, &job, &Serving(provider.clone()));

    assert!(result.is_ok(), "each step's call must run, got {result:?}");
    let completed: Vec<String> = rig
        .rows
        .events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            trogonai_harness_types::ToolLifecycleEvent::Terminal(finished)
                if finished.outcome.kind == trogonai_harness_types::result::ToolOutcomeKind::Completed =>
            {
                Some(finished.id.call.to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        completed,
        ["call_0", "call_0-r2", "call_0-r3"],
        "every step's call runs under an id of its own"
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    for (answered, request) in requests.iter().enumerate() {
        let calls: Vec<&str> = request
            .messages
            .iter()
            .flat_map(Message::tool_calls)
            .map(|call| call.id.as_str())
            .collect();
        let results: Vec<&str> = request
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(calls, vec!["call_0"; answered], "the provider is shown its own ids");
        assert_eq!(results, calls);
        trogonai_harness_gateway::request_body(request).expect("the history must encode for the wire");
    }
}

/// An answer in which the provider ran its own search under the id it numbers every answer's
/// first call with.
fn searched(query: &str, found: &str, finish: Option<FinishReason>) -> ProviderCompletion {
    ProviderCompletion {
        finish_reason: finish,
        tool_calls: vec![trogonai_harness_types::ToolCall::provider_executed(
            trogonai_harness_types::ToolCallId::new("call_0").expect("a call id"),
            trogonai_harness_types::ToolName::new("web_search").expect("a tool name"),
            serde_json::json!({ "query": query }).to_string(),
            found.to_owned(),
        )],
        ..ProviderCompletion::default()
    }
}

/// The searches a finished turn recorded: each call's id and what it found.
fn recorded_searches(rig: &Rig) -> Vec<(String, String)> {
    let finished = rig.closing.finished.lock().expect("nothing else holds this");
    finished[0]
        .turn
        .execution()
        .expect("the turn ran tools")
        .tool_steps
        .iter()
        .flat_map(|step| step.tool_calls.iter().zip(&step.tool_results))
        .map(|(call, result)| {
            assert_eq!(call.id, result.call);
            assert_eq!(call.wire_id().as_str(), "call_0");
            (call.id.to_string(), result.output.clone())
        })
        .collect()
}

fn pair(id: &str, found: &str) -> (String, String) {
    (id.to_owned(), found.to_owned())
}

#[test]
fn a_provider_run_call_sharing_an_earlier_steps_id_is_recorded_as_a_new_call() {
    let rig = Rig::new();
    let calls = Some(FinishReason::ToolCalls);
    let provider = Answering::with(vec![
        searched("a", "first", calls),
        searched("b", "second", calls),
        searched("b", "third", calls),
        answering(Some("done"), FinishReason::Stop),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(
        recorded_searches(&rig),
        [
            pair("call_0", "first"),
            pair("call_0-r2", "second"),
            pair("call_0-r3", "third")
        ]
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    for (answered, request) in requests.iter().enumerate() {
        let calls: Vec<&str> = request
            .messages
            .iter()
            .flat_map(Message::tool_calls)
            .map(|call| call.id.as_str())
            .collect();
        assert_eq!(calls, vec!["call_0"; answered], "the provider is shown its own ids");
    }
}

#[test]
fn a_provider_run_call_repeated_by_a_retried_answer_is_recorded_once() {
    let rig = Rig::new();
    let calls = Some(FinishReason::ToolCalls);
    let provider = Answering::with(vec![
        searched("a", "first", calls),
        searched("b", "second", None),
        searched("b", "second, asked again", calls),
        answering(Some("done"), FinishReason::Stop),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(provider.requests().len(), 4);
    assert_eq!(
        recorded_searches(&rig),
        [pair("call_0", "first"), pair("call_0-r2", "second")]
    );
}

#[test]
fn a_provider_run_call_repeated_after_a_restart_is_recorded_once() {
    let rig = Rig::new();
    let mut job = a_named_job();
    resuming_with_a_saved_partial_reply(&mut job);
    let interrupted = searched("a", "first", None).tool_calls;
    let messages = [
        Message::assistant(None, interrupted.clone()),
        Message::tool_result(
            interrupted[0].id.clone(),
            interrupted[0].name.clone(),
            "first",
            trogonai_harness_types::ToolStatus::Success,
        ),
    ];
    job.recovery.as_mut().expect("a saved turn").checkpoint.execution =
        crate::runtime_execution_memory::build_execution_memory(&rig.clock, &messages).expect("a causal history");
    let provider = Answering::with(vec![searched("a", "first", Some(FinishReason::ToolCalls))]);

    rig.run(&a_config(), &job, &Serving(provider))
        .expect("the turn answered");

    assert_eq!(recorded_searches(&rig), [pair("call_0", "first")]);
}

#[test]
fn a_stop_handler_that_asks_for_one_more_step_gets_one() {
    let mut runtime = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "say what you changed".to_owned(),
        }))
        .expect("a free handler name");
    let rig = Rig::hooked(runtime.freeze());
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::with(vec![
        answering(Some("first pass"), FinishReason::Stop),
        answering(Some("second pass"), FinishReason::Stop),
    ]));

    rig.run(&config, &job, &serving).expect("the turn answered");

    let said = rig.said.text();
    assert!(
        said.contains("first pass") && said.contains("second pass"),
        "the turn did not take the step the handler asked for: {said:?}"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("the turn ended on an answer");
    };
    assert_eq!(answer.assistant, "first pass\nsecond pass");
    assert!(finished[0].presentation_text.is_none());
}

/// A `Stop` handler during whose first run a steer is submitted, and the
/// turn is cancelled when the steer is meant to cancel the hook.
struct SteeredDuringStop {
    name: trogonai_harness_contracts::HandlerName,
    calls: AtomicUsize,
    submitted: Arc<AtomicBool>,
    cancel: Option<Arc<AtomicBool>>,
}

impl trogonai_harness_contracts::Hook for SteeredDuringStop {
    fn name(&self) -> &trogonai_harness_contracts::HandlerName {
        &self.name
    }
}

#[async_trait]
impl trogonai_harness_contracts::StopHandler for SteeredDuringStop {
    async fn run(
        &self,
        _input: trogonai_harness_contracts::StopInput,
    ) -> Result<StopAction, trogonai_harness_contracts::HandlerError> {
        if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
            self.submitted.store(true, Ordering::Relaxed);
            if let Some(cancel) = &self.cancel {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        Ok(StopAction::Allow)
    }
}

/// Steering that waits at one boundary and, like the app, lowers the
/// turn's cancel flag when it takes the cancelled turn over.
struct SubmittedSteer {
    kind: SteeringBoundaryKind,
    submitted: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl SteeringBoundarySource for SubmittedSteer {
    fn take_steering_boundary(&mut self, _turn_id: u64, kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        if kind != self.kind || !self.submitted.swap(false, Ordering::Relaxed) {
            return SteeringBoundaryResult::None;
        }
        self.cancel.store(false, Ordering::Relaxed);
        SteeringBoundaryResult::ContinueTurn(vec!["also check the docs".to_owned()])
    }
}

#[test]
fn a_stop_steer_submitted_during_the_hook_joins_the_turn_for_every_final_reply() {
    let provider_tool = || {
        vec![trogonai_harness_types::ToolCall::provider_executed(
            trogonai_harness_types::ToolCallId::new("call_search").expect("a call id"),
            trogonai_harness_types::ToolName::new("web_search").expect("a tool name"),
            "{}".to_owned(),
            "search result".to_owned(),
        )]
    };
    for (name, tool_calls) in [("plain reply", Vec::new()), ("provider tool reply", provider_tool())] {
        for hook_cancelled in [true, false] {
            let case = format!("{name}, hook cancelled: {hook_cancelled}");
            let flag = Arc::new(AtomicBool::new(false));
            let submitted = Arc::new(AtomicBool::new(false));
            let hook = Arc::new(SteeredDuringStop {
                name: trogonai_harness_contracts::HandlerName::new("steered-during-stop")
                    .expect("a usable handler name"),
                calls: AtomicUsize::new(0),
                submitted: submitted.clone(),
                cancel: hook_cancelled.then(|| flag.clone()),
            });
            let mut runtime = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
            runtime.register_stop(hook.clone()).expect("a free handler name");
            let rig = Rig::hooked(runtime.freeze());
            *rig.steering.borrow_mut() = Some(Box::new(SubmittedSteer {
                kind: if hook_cancelled {
                    SteeringBoundaryKind::Cancelled
                } else {
                    SteeringBoundaryKind::Finalizing
                },
                submitted,
                cancel: flag.clone(),
            }));
            let config = RuntimeConfig::new(
                GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
                trogonai_harness_host::CancelToken::from_flag(flag),
            );
            let job = a_named_job();
            let mut first = answering(Some("First answer"), FinishReason::Stop);
            first.tool_calls = tool_calls.clone();
            let provider = Answering::with(vec![first, answering(Some("Updated answer"), FinishReason::Stop)]);
            let serving = Serving(provider.clone());

            rig.run(&config, &job, &serving).expect("the turn answered");

            assert_eq!(hook.calls.load(Ordering::Relaxed), 2, "{case}");
            let requests = provider.requests();
            assert_eq!(requests.len(), 2, "{case}");
            let second = sent(&requests[1]);
            assert!(second.contains("also check the docs"), "{case}: {second}");
            assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed], "{case}");
            assert!(rig.said.text().contains("Updated answer"), "{case}");
        }
    }
}

/// A source that gathers its guidance only when asked to prepare a
/// boundary, as a host hook does.
struct GatheredSteer {
    prepared: Arc<std::sync::Mutex<Vec<SteeringBoundaryKind>>>,
    gathered: Option<String>,
}

impl SteeringBoundarySource for GatheredSteer {
    fn take_steering_boundary(&mut self, _turn_id: u64, _kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        self.gathered.take().map_or(SteeringBoundaryResult::None, |text| {
            SteeringBoundaryResult::ContinueTurn(vec![text])
        })
    }

    fn prepare_steering_boundary(
        &mut self,
        _turn_id: u64,
        kind: SteeringBoundaryKind,
    ) -> futures_util::future::LocalBoxFuture<'_, ()> {
        let mut prepared = self.prepared.lock().expect("nothing else holds this");
        if kind == SteeringBoundaryKind::Finalizing && !prepared.contains(&kind) {
            self.gathered = Some("mail that came in late".to_owned());
        }
        prepared.push(kind);
        Box::pin(std::future::ready(()))
    }
}

#[test]
fn guidance_gathered_before_the_closing_boundary_continues_the_turn() {
    let prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rig = Rig::new();
    *rig.steering.borrow_mut() = Some(Box::new(GatheredSteer {
        prepared: Arc::clone(&prepared),
        gathered: None,
    }));
    let provider = Answering::with(vec![
        answering(Some("First answer"), FinishReason::Stop),
        answering(Some("Updated answer"), FinishReason::Stop),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(
        prepared.lock().expect("nothing else holds this")[..],
        [
            SteeringBoundaryKind::Model,
            SteeringBoundaryKind::Finalizing,
            SteeringBoundaryKind::Model,
            SteeringBoundaryKind::Finalizing,
        ],
        "every model call and every closing answer is prepared first"
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(sent(&requests[1]).contains("mail that came in late"));
    assert!(rig.said.text().contains("Updated answer"));
}

#[test]
fn a_request_the_gateway_would_not_take_ends_the_turn_on_what_it_said() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let serving = Serving(Answering::scripted(vec![Err(ProviderError::BadRequest(
        "payload too large".to_owned(),
    ))]));

    rig.run(&config, &job, &serving)
        .expect("a refusal is an ending, not a failure");

    assert_eq!(rig.refusals.shown.lock().expect("nothing else holds this")[..], [400]);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

fn a_job_with_history() -> QueuedPrompt {
    let mut job = a_named_job();
    job.history = (0..6)
        .map(|turn| {
            HistoryTurn::Assistant(Box::new(trogonai_harness_types::history::AssistantHistoryTurn::new(
                trogonai_harness_types::execution::UserTurn::new(format!("earlier ask {turn}")),
                format!("earlier answer {turn} {}", "detail ".repeat(200)),
            )))
        })
        .collect();
    job
}

fn overflowed() -> ProviderError {
    ProviderError::BadRequest("prompt is too long: 210000 tokens > 200000 maximum".to_owned())
}

fn sent(request: &ProviderRequest) -> String {
    format!("{:?}", request.messages)
}

fn last_user_text(request: &ProviderRequest) -> Option<String> {
    request.messages.iter().rev().find_map(|message| match message {
        Message::User { content, .. } => Some(content.clone()),
        _ => None,
    })
}

#[test]
fn a_context_overflow_is_asked_once_more_on_older_history_shed_and_the_prompt_kept() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_job_with_history();
    let provider = Answering::scripted(vec![
        Err(overflowed()),
        Ok(answering(Some("fits now"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving).expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(sent(&requests[0]).contains("earlier ask 0"));
    assert!(!sent(&requests[1]).contains("earlier ask 0"));
    assert!(sent(&requests[1]).contains("earlier ask 5"));
    assert_eq!(last_user_text(&requests[1]).as_deref(), Some("rename the file"));
    assert!(rig.said.text().contains("fits now"));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_request_too_large_for_the_gateway_is_recovered_like_an_overflow() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_job_with_history();
    let provider = Answering::scripted(vec![
        Err(ProviderError::Upstream {
            status: 413,
            message: "request entity too large".to_owned(),
        }),
        Ok(answering(Some("fits now"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving).expect("the turn answered");

    assert_eq!(provider.requests().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

fn a_job_showing_screenshots() -> (QueuedPrompt, VerifiedAttachments) {
    a_job_showing_screenshots_of(3, 30_000)
}

fn a_job_showing_screenshots_of(count: usize, raw_bytes: usize) -> (QueuedPrompt, VerifiedAttachments) {
    let mut job = a_named_job();
    let mut images = VerifiedAttachments::none();
    job.history = (0..count)
        .map(|turn| {
            let attachment = trogonai_harness_types::ImageAttachment {
                id: turn + 1,
                path: format!("screenshot-{turn}.png"),
                media_type: "image/png".to_owned(),
                snapshot_path: Some(format!("snapshots/screenshot-{turn}.png")),
                snapshot_sha256: Some(format!("{turn:064}")),
            };
            images.hold(
                attachment.clone(),
                trogonai_harness_images::VerifiedSnapshot::from_admitted(vec![turn as u8; raw_bytes], "image/png"),
            );
            HistoryTurn::Assistant(Box::new(trogonai_harness_types::history::AssistantHistoryTurn::new(
                trogonai_harness_types::execution::UserTurn::new(format!("look at screenshot {turn}"))
                    .with_images(vec![attachment]),
                format!("seen screenshot {turn}"),
            )))
        })
        .collect();
    (job, images)
}

fn images_in(request: &ProviderRequest) -> usize {
    request
        .messages
        .iter()
        .map(|message| match message {
            Message::User { images, .. } => images.len(),
            _ => 0,
        })
        .sum()
}

#[test]
fn a_request_too_large_leaves_out_the_oldest_images_instead_of_compacting() {
    let rig = Rig::new();
    let config = a_config();
    let (job, images) = a_job_showing_screenshots();
    let provider = Answering::scripted(vec![
        Err(ProviderError::Upstream {
            status: 413,
            message: "request entity too large".to_owned(),
        }),
        Ok(answering(Some("fits now"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run_showing(&config, &job, &serving, &images)
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(images_in(&requests[0]), 3);
    assert!(images_in(&requests[1]) < 3);
    assert!(images_in(&requests[1]) > 0);
    assert_eq!(requests[1].messages.len(), requests[0].messages.len());
    assert!(sent(&requests[1]).contains("look at screenshot 0"));
    assert!(sent(&requests[1]).contains("snapshots/screenshot-0.png"));
    assert!(sent(&requests[1]).contains("not sent to keep the request"));
    assert_eq!(job.history.len(), a_job_showing_screenshots().0.history.len());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

fn resuming_with_a_saved_partial_reply(job: &mut QueuedPrompt) {
    job.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(job.turn_id.get()).expect("a turn is never zero"),
            user: trogonai_harness_types::UserTurn::new(job.prompt.clone()),
            assistant_source: DurableBytes::new("partial reply"),
            execution: ExecutionMemory::default(),
            cause: ModelRecoveryCause::NetworkInterrupted,
            action: ModelRecoveryAction::ContinuingResponse,
            tool_state: RecoveryToolState::default(),
            authority: TurnAuthority::new(job.provider, job.route.model.clone()),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("a provider is allowed at least one attempt")),
        },
        source_already_presented: false,
    });
}

#[test]
fn a_resumed_reply_retries_a_size_rejection_with_fewer_images() {
    let rig = Rig::new();
    let config = a_config();
    let (mut job, images) = a_job_showing_screenshots();
    resuming_with_a_saved_partial_reply(&mut job);
    let provider = Answering::scripted(vec![
        Err(ProviderError::Upstream {
            status: 413,
            message: "request entity too large".to_owned(),
        }),
        Ok(answering(Some("fits now"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run_showing(&config, &job, &serving, &images)
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(images_in(&requests[0]), 3);
    assert!(images_in(&requests[1]) < 3);
    assert!(sent(&requests[1]).contains("not sent to keep the request"));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

struct CappingBody {
    cap: usize,
    sizes: Mutex<Vec<usize>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for CappingBody {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let size = trogonai_harness_gateway::request_body(&request)
            .expect("serializable request")
            .len();
        self.sizes.lock().expect("nothing else holds this").push(size);
        self.requests.lock().expect("nothing else holds this").push(request);
        if size > self.cap {
            return Err(ProviderError::Upstream {
                status: 413,
                message: "request entity too large".to_owned(),
            });
        }
        let completion = answering(Some("fits now"), FinishReason::Stop);
        let events: Vec<Result<StreamEvent, ProviderError>> = vec![
            Ok(StreamEvent::Content("fits now".to_owned())),
            Ok(StreamEvent::Finished(Box::new(completion))),
        ];
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn size_rejections_keep_dropping_old_images_until_the_body_fits_without_compacting() {
    let rig = Rig::new();
    let config = a_config();
    let (job, images) = a_job_showing_screenshots_of(6, 750_000);
    let provider = Arc::new(CappingBody {
        cap: 1_500_000,
        sizes: Mutex::default(),
        requests: Mutex::default(),
    });
    let serving = Serving(provider.clone());

    rig.run_showing(&config, &job, &serving, &images)
        .expect("the turn answered");

    let requests = provider.requests.lock().expect("nothing else holds this");
    let last = requests.last().expect("a request was made");
    assert_eq!(images_in(last), 1);
    assert!(sent(last).contains("screenshot-5.png"));
    assert!(
        requests
            .iter()
            .all(|request| request.messages.len() == requests[0].messages.len()),
        "history was summarized instead of leaving images out"
    );
    assert_eq!(job.history.len(), 6);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_second_overflow_ends_the_turn_instead_of_shedding_again() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_job_with_history();
    let provider = Answering::scripted(vec![
        Err(overflowed()),
        Err(overflowed()),
        Ok(answering(Some("never asked"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving)
        .expect("a refusal is an ending, not a failure");

    assert_eq!(provider.requests().len(), 2);
    assert_eq!(rig.refusals.shown.lock().expect("nothing else holds this")[..], [400]);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn an_overflow_with_no_older_history_to_shed_ends_the_turn() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let provider = Answering::scripted(vec![
        Err(overflowed()),
        Ok(answering(Some("never asked"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving)
        .expect("a refusal is an ending, not a failure");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn a_bad_request_that_is_not_an_overflow_keeps_the_history_and_ends_the_turn() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_job_with_history();
    let provider = Answering::scripted(vec![
        Err(ProviderError::BadRequest("unknown field".to_owned())),
        Ok(answering(Some("never asked"), FinishReason::Stop)),
    ]);
    let serving = Serving(provider.clone());

    rig.run(&config, &job, &serving)
        .expect("a refusal is an ending, not a failure");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

fn disconnected(delivery: trogonai_harness_contracts::provider::Delivery) -> ProviderError {
    ProviderError::Transport {
        message: "controlled disconnection".to_owned(),
        failure: trogonai_harness_contracts::provider::NetworkFailure {
            cause: trogonai_harness_contracts::provider::NetworkFailureCause::ConnectivityLost,
            delivery,
        },
    }
}

#[derive(Default)]
struct ReplyUsageRecorder(std::sync::Mutex<Vec<trogonai_harness_types::ProviderUsage>>);
#[async_trait(?Send)]
impl UsageTally for ReplyUsageRecorder {
    async fn report_usage(&self, usage: crate::runtime_deps::ReportedUsage) {
        self.0.lock().unwrap().push(trogonai_harness_types::ProviderUsage {
            input_tokens: usage.input,
            output_tokens: usage.output,
            ..Default::default()
        });
    }
    async fn report_provider_usage(&self, usage: trogonai_harness_types::ProviderUsage) {
        self.0.lock().unwrap().push(usage);
    }
}

/// Two tool rounds and then an answer, each reported as costing a thousand tokens.
fn thousand_token_steps() -> Arc<Answering> {
    let usage = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(900),
        output_tokens: Some(100),
        ..Default::default()
    };
    let reading = |id: &str| ProviderCompletion {
        usage,
        tool_calls: vec![crate::tool_batch::tests::call(id, "peek_file")],
        ..answering(Some("Reading."), FinishReason::ToolCalls)
    };
    Answering::with(vec![
        reading("first-call"),
        reading("second-call"),
        ProviderCompletion {
            usage,
            ..answering(Some("Read it."), FinishReason::Stop)
        },
    ])
}

/// Runs the scripted steps in a session that had already spent `already_spent`
/// tokens, under a ceiling of `ceiling`.
fn run_in_session(ceiling: u64, already_spent: u64) -> (Rig, Arc<Answering>) {
    let mut rig = Rig::new();
    rig.session_spent = Some(crate::session_spend::SessionTokens::starting_at(already_spent));
    let mut config = a_config();
    config.session_tokens = trogonai_harness_config::MaxSessionTokens::from_count(ceiling);
    let provider = thousand_token_steps();
    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("a ceiling is an ending, not a failure");
    (rig, provider)
}

#[test]
fn a_session_at_its_token_ceiling_sends_no_further_request_and_says_why() {
    // 1000 spent is under 1500, so the second request goes out; it is the one
    // reply the check-before, count-after ceiling may overshoot by.
    let (rig, provider) = run_in_session(1500, 0);
    assert_eq!(provider.requests().len(), 2, "the third request is never sent");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        rig.said
            .text()
            .contains(&crate::constants::session_token_limit_notice(2000, 1500)),
        "{}",
        rig.said.text()
    );
    assert_eq!(rig.session_spent.as_ref().map(|tokens| tokens.spent()), Some(2000));
    assert!(rig.traced().contains("outcome_kind=token_limit"), "{}", rig.traced());
}

#[test]
fn a_session_already_at_its_ceiling_refuses_the_first_request_of_a_new_prompt() {
    let (rig, provider) = run_in_session(1000, 1000);
    assert!(provider.requests().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        rig.said.text().contains("spent 1000 of 1000 tokens"),
        "{}",
        rig.said.text()
    );
}

/// Runs the scripted steps as a child turn with a ceiling of `child_ceiling`
/// (zero for none), started by a session that had spent `parent_spent` under
/// a ceiling of `parent_ceiling`.
fn run_in_child(parent_ceiling: u64, parent_spent: u64, child_ceiling: u64) -> (Rig, Arc<Answering>) {
    let mut rig = Rig::new();
    rig.session_spent = Some(crate::session_spend::SessionTokens::default());
    rig.parent_session = Some((
        crate::session_spend::SessionTokens::starting_at(parent_spent),
        trogonai_harness_config::MaxSessionTokens::from_count(parent_ceiling),
    ));
    let mut config = a_config();
    config.session_tokens = trogonai_harness_config::MaxSessionTokens::from_count(child_ceiling);
    let provider = thousand_token_steps();
    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("a ceiling is an ending, not a failure");
    (rig, provider)
}

/// Runs the scripted steps as the parent's own next turn, on the tally its
/// child's turn left behind in `child`.
fn run_parent_after(child: &mut Rig) -> (Rig, Arc<Answering>) {
    let (tokens, ceiling) = child.parent_session.take().expect("the child ran under a parent");
    let mut rig = Rig::new();
    rig.session_spent = Some(tokens);
    let mut config = a_config();
    config.session_tokens = ceiling;
    let provider = thousand_token_steps();
    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("a ceiling is an ending, not a failure");
    (rig, provider)
}

#[test]
fn a_parent_near_its_ceiling_cannot_get_past_it_by_delegating_to_a_child() {
    // The parent has 600 left; the child's first reply spends 1000 of it.
    let (mut child, provider) = run_in_child(1500, 900, 0);
    assert_eq!(
        provider.requests().len(),
        1,
        "the child stops before its next model call"
    );
    assert_eq!(child.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        child.traced().contains("outcome_kind=token_limit"),
        "{}",
        child.traced()
    );
    assert!(
        child
            .said
            .text()
            .contains("the session that started this one reached its token ceiling (spent 1900 of 1500 tokens)"),
        "{}",
        child.said.text()
    );
    let (tokens, _) = child.parent_session.as_ref().expect("the parent's tally");
    assert_eq!(tokens.spent(), 1900, "the child's reply is the parent's spend too");
    assert_eq!(tokens.spent_by_children(), 1000);

    let (parent, provider) = run_parent_after(&mut child);
    assert!(
        provider.requests().is_empty(),
        "the parent sends nothing past its ceiling"
    );
    assert_eq!(parent.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        parent.traced().contains("outcome_kind=token_limit"),
        "{}",
        parent.traced()
    );
    assert!(
        parent.said.text().contains(
            "this session reached its token ceiling inside a child session (spent 1900 of 1500 tokens, its children included)"
        ),
        "{}",
        parent.said.text()
    );
}

#[test]
fn a_child_with_a_tighter_ceiling_stops_at_it_while_its_parent_continues() {
    let (mut child, provider) = run_in_child(10_000, 0, 1500);
    assert_eq!(
        provider.requests().len(),
        2,
        "the child's own ceiling stops its third request"
    );
    assert_eq!(child.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        child
            .said
            .text()
            .contains(&crate::constants::session_token_limit_notice(2000, 1500)),
        "{}",
        child.said.text()
    );

    let (parent, provider) = run_parent_after(&mut child);
    assert_eq!(provider.requests().len(), 3, "the parent has room left and finishes");
    assert_eq!(parent.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(parent.session_spent.as_ref().map(|tokens| tokens.spent()), Some(5000));
}

#[test]
fn a_completed_reply_retains_usage_before_an_invalid_tool_verdict() {
    let mut rig = Rig::new();
    let reports = Arc::new(ReplyUsageRecorder::default());
    rig.usage = Some(reports.clone());
    let usage = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(9),
        output_tokens: Some(0),
        cache_read_tokens: Some(0),
        ..Default::default()
    };
    let provider = Answering::scripted(vec![Ok(ProviderCompletion {
        usage,
        tool_calls: vec![trogonai_harness_types::ToolCall::local(
            trogonai_harness_types::ToolCallId::new("rejected").unwrap(),
            ToolName::new("read_file").unwrap(),
            "{}".into(),
        )],
        ..answering(Some("contradictory tool finish"), FinishReason::Stop)
    })]);
    let result = rig.run(&a_config(), &a_named_job(), &Serving(provider));
    assert!(matches!(
        result,
        Err(TurnExecutionError::Unusable(UnusableAnswer::InvalidToolFinish { .. }))
    ));
    assert_eq!(*reports.0.lock().unwrap(), vec![usage]);
}

#[test]
fn a_provider_error_reply_keeps_its_reported_usage_before_retry() {
    let mut rig = Rig::new();
    let reports = Arc::new(ReplyUsageRecorder::default());
    rig.usage = Some(reports.clone());
    let first = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(9),
        output_tokens: Some(0),
        ..Default::default()
    };
    let second = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(7),
        output_tokens: Some(2),
        ..Default::default()
    };
    let provider = Answering::scripted(vec![
        Ok(ProviderCompletion {
            usage: first,
            ..answering(None, FinishReason::ProviderError)
        }),
        Ok(ProviderCompletion {
            usage: second,
            ..answering(Some("done"), FinishReason::Stop)
        }),
    ]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider)).unwrap();
    assert_eq!(*reports.0.lock().unwrap(), vec![first, second]);
}

fn reported_reply() -> ProviderCompletion {
    ProviderCompletion {
        usage: trogonai_harness_types::ProviderUsage {
            output_tokens: Some(17),
            ..trogonai_harness_types::ProviderUsage::default()
        },
        ..answering(Some("recovered"), FinishReason::Stop)
    }
}

fn finished_output(rig: &Rig) -> trogonai_harness_types::TokenCount {
    rig.closing
        .finished
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .summary
        .as_ref()
        .unwrap()
        .tokens
        .output
}

#[test]
fn transport_retries_settle_the_previous_request_using_delivery_certainty() {
    for (delivery, expected) in [
        (
            Delivery::DefinitelyUnsent,
            trogonai_harness_types::TokenCount::Exact(17),
        ),
        (
            Delivery::PossiblySent,
            trogonai_harness_types::TokenCount::Estimated(17),
        ),
    ] {
        let rig = Rig::new();
        let serving = Serving(Answering::scripted(vec![
            Err(disconnected(delivery)),
            Ok(reported_reply()),
        ]));
        rig.run(&a_config(), &a_named_job(), &serving)
            .expect("a recoverable transport fault must not corrupt token request state");
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        assert_eq!(finished_output(&rig), expected);
        // Both attempts are journaled: the cut one and the one that settled.
        let calls = rig.network_calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].is_error() && !calls[1].is_error(), "{calls:?}");
        assert_eq!(
            calls.iter().map(|call| call.attempt()).collect::<Vec<_>>(),
            [1, 2],
            "the retry asks again for the same step's call"
        );
    }
}

struct PartialReplyThenRecovery(AtomicUsize);

#[async_trait]
impl StreamProvider for PartialReplyThenRecovery {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let events = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![
                Ok(StreamEvent::Content("a b c".to_owned())),
                Err(disconnected(
                    trogonai_harness_contracts::provider::Delivery::PossiblySent,
                )),
            ]
        } else {
            vec![
                Ok(StreamEvent::Content("recovered".to_owned())),
                Ok(StreamEvent::Finished(Box::new(reported_reply()))),
            ]
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn output_estimated_before_a_transport_cut_survives_a_successful_retry() {
    let rig = Rig::new();
    let serving = Serving(Arc::new(PartialReplyThenRecovery(AtomicUsize::new(0))));
    rig.run(&a_config(), &a_named_job(), &serving)
        .expect("partial output recovery must settle token request state");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(finished_output(&rig), trogonai_harness_types::TokenCount::Estimated(20));
    assert_eq!(rig.network_calls().len(), 2);
}

struct CancellingReply(trogonai_harness_host::CancelToken);

#[async_trait]
impl StreamProvider for CancellingReply {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let cancel = self.0.clone();
        let content = futures_util::stream::iter([Ok(StreamEvent::Content("a b c".to_owned()))]);
        let interrupted = futures_util::stream::once(async move {
            cancel.cancel();
            Err(ProviderError::Cancelled)
        });
        Ok(Box::pin(futures_util::StreamExt::chain(content, interrupted)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// Records the order the turn's lifecycle observers fire in.
struct Bookends {
    name: trogonai_harness_contracts::HandlerName,
    seen: Mutex<Vec<String>>,
}

impl Bookends {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            name: trogonai_harness_contracts::HandlerName::new("bookends").expect("a usable handler name"),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("nothing else holds this").clone()
    }

    fn hooked(self: &Arc<Self>) -> Rig {
        let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
        hooks
            .register_turn_start(Arc::clone(self) as Arc<dyn trogonai_harness_contracts::TurnStartHandler>)
            .unwrap();
        hooks
            .register_post_turn_end(Arc::clone(self) as Arc<dyn trogonai_harness_contracts::PostTurnEndHandler>)
            .unwrap();
        Rig::hooked(hooks.freeze())
    }
}

impl trogonai_harness_contracts::Hook for Bookends {
    fn name(&self) -> &trogonai_harness_contracts::HandlerName {
        &self.name
    }
}

#[async_trait]
impl trogonai_harness_contracts::TurnStartHandler for Bookends {
    async fn run(
        &self,
        input: trogonai_harness_contracts::TurnStartInput,
    ) -> Result<(), trogonai_harness_contracts::HandlerError> {
        self.seen
            .lock()
            .unwrap()
            .push(format!("start {:?}", input.invocation.turn.map(TurnId::get)));
        Ok(())
    }
}

#[async_trait]
impl trogonai_harness_contracts::PostTurnEndHandler for Bookends {
    async fn run(
        &self,
        input: trogonai_harness_contracts::PostTurnEndInput,
    ) -> Result<(), trogonai_harness_contracts::HandlerError> {
        self.seen.lock().unwrap().push(format!(
            "end {:?} {:?}",
            input.invocation.turn.map(TurnId::get),
            input.outcome
        ));
        Ok(())
    }
}

#[test]
fn a_turn_announces_its_start_once_before_the_end_it_pairs_with() {
    let bookends = Bookends::new();
    let rig = bookends.hooked();
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider)).unwrap();
    let turn = a_named_job().turn_id.get();
    assert_eq!(
        bookends.seen(),
        [
            format!("start {:?}", Some(turn)),
            format!("end {:?} Completed", Some(turn)),
        ]
    );
}

#[test]
fn an_interrupted_turn_still_pairs_its_start_with_its_end() {
    let bookends = Bookends::new();
    let rig = bookends.hooked();
    let config = a_config();
    let serving = Serving(Arc::new(CancellingReply(config.cancel.clone())));
    rig.run(&config, &a_named_job(), &serving).unwrap();
    let turn = a_named_job().turn_id.get();
    assert_eq!(
        bookends.seen(),
        [
            format!("start {:?}", Some(turn)),
            format!("end {:?} Interrupted", Some(turn)),
        ]
    );
}

#[test]
fn cancellation_settles_partial_token_estimates_without_retrying() {
    let rig = Rig::new();
    let config = a_config();
    let serving = Serving(Arc::new(CancellingReply(config.cancel.clone())));
    rig.run(&config, &a_named_job(), &serving)
        .expect("cancellation must settle the active token request");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Interrupted]);
    assert!(rig.said.text().contains("a b c"));
    assert_eq!(
        rig.tokens.0.lock().unwrap().last().unwrap().output,
        trogonai_harness_types::TokenCount::Estimated(3)
    );
    // The request went out and was partly answered before the person
    // stopped it, so it is a call the provider saw.
    let calls = rig.network_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].failure().map(trogonai_harness_text::Capped::text),
        Some("cancelled")
    );
}

#[path = "turn_execution_contract_tests.rs"]
mod contract_tests;

/// Replaces the shipped instructions with the house ones, and remembers which model it was asked about.
struct HouseInstructions {
    name: trogonai_harness_contracts::HandlerName,
    models: Mutex<Vec<String>>,
}

impl trogonai_harness_contracts::Hook for HouseInstructions {
    fn name(&self) -> &trogonai_harness_contracts::HandlerName {
        &self.name
    }
}

#[async_trait]
impl trogonai_harness_contracts::PrepareRequestHandler for HouseInstructions {
    async fn run(
        &self,
        input: trogonai_harness_contracts::PrepareRequestInput,
    ) -> Result<trogonai_harness_contracts::PrepareRequestAction, trogonai_harness_contracts::HandlerError> {
        assert_eq!(input.system_prompt, "shipped prompt");
        assert_eq!(input.turn_guidance, "shipped guidance");
        self.models.lock().unwrap().push(input.model);
        Ok(trogonai_harness_contracts::PrepareRequestAction::Replace {
            system_prompt: Some("house prompt".to_owned()),
            turn_guidance: Some("house guidance".to_owned()),
        })
    }
}

#[test]
fn a_prepare_request_hook_decides_the_instructions_the_model_is_sent() {
    let house = Arc::new(HouseInstructions {
        name: trogonai_harness_contracts::HandlerName::new("house").expect("a usable handler name"),
        models: Mutex::new(Vec::new()),
    });
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_prepare_request(Arc::clone(&house) as Arc<dyn trogonai_harness_contracts::PrepareRequestHandler>)
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let mut config = a_config();
    config.preamble.system_prompt = "shipped prompt".to_owned();
    config.preamble.turn_guidance = "shipped guidance".to_owned();
    let job = a_named_job();
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);

    rig.run(&config, &job, &Serving(provider.clone())).unwrap();

    let requests = provider.requests();
    let request = sent(&requests[0]);
    assert!(request.contains("house prompt"), "{request}");
    assert!(request.contains("house guidance"), "{request}");
    assert!(!request.contains("shipped"), "{request}");
    assert_eq!(*house.models.lock().unwrap(), [job.route.model.as_str().to_owned()]);
    assert_eq!(
        config.preamble.system_prompt, "shipped prompt",
        "the runtime's own config is left alone"
    );
}

#[test]
fn history_window_stays_reduced_after_a_tool_call_and_resets_next_turn() {
    for strategy in [
        crate::runtime_config::HistoryStrategy::Shed,
        crate::runtime_config::HistoryStrategy::ReserveTokens(1_000),
    ] {
        let mut config = a_config();
        config.history = strategy;
        let job = a_job_with_history();
        let provider = Answering::scripted(vec![
            Err(overflowed()),
            Ok(searched("check", "found", Some(FinishReason::ToolCalls))),
            Ok(answering(Some("fits"), FinishReason::Stop)),
            Ok(answering(Some("next"), FinishReason::Stop)),
        ]);
        let serving = Serving(provider.clone());
        let rig = Rig::new();
        rig.run(&config, &job, &serving).expect("tool turn");
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        Rig::new().run(&config, &job, &serving).expect("new turn");
        let requests = provider.requests();
        assert_eq!(requests.len(), 4);
        for index in [0, 3] {
            assert!(sent(&requests[index]).contains("earlier ask 0"));
        }
        for request in &requests[1..3] {
            assert!(!sent(request).contains("earlier ask 0"));
            assert!(sent(request).contains("earlier ask 5"));
            assert!(sent(request).contains("rename the file"));
        }
        assert!(sent(&requests[2]).contains("found"));
        trogonai_harness_gateway::history::validate_tool_message_history(&requests[2].messages)
            .expect("complete tool step");
    }
}

#[test]
fn history_window_a_later_tool_step_cannot_spend_the_same_retry_twice() {
    let rig = Rig::new();
    let provider = Answering::scripted(vec![
        Err(overflowed()),
        Ok(searched("check", "found", Some(FinishReason::ToolCalls))),
        Err(overflowed()),
        Ok(answering(Some("must not run"), FinishReason::Stop)),
    ]);
    rig.run(&a_config(), &a_job_with_history(), &Serving(provider.clone()))
        .expect("turn ends");
    assert_eq!(provider.requests().len(), 3);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}
