use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_session::store_types::ResumeTarget;
use trogonai_harness_subagent::managed_owner::{ActiveSteering, SteeringReceipt};
use trogonai_harness_subagent::model_contract::{MessageInput, ModelCatalogMatch, RequestInput, validate_request};
use trogonai_harness_subagent::tool_host::options::{Defaults, ModelOverrideResolver};
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::{ModelId, ProviderId, ToolCallId, UnixMillis};

use crate::subagent_execution::tool_host_runtime::UnavailableChildRunner;
use crate::subagent_execution::tool_host_runtime::harness::{
    CapturedHost, Harness, NoHostAuthority, access, offered_names, resume, session, shipped_tools_of_every_risk,
    store_holding,
};
use crate::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;

use super::*;
use futures_util::StreamExt as _;
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput};

const ROOT: &str = "root-session";

/// A model catalog resolver fixed to a small, known set of IDs, so a test
/// can drive every match band (exact, unique alias, ambiguous, unknown)
/// through [`Runtime::execute_managed`] without reaching a real gateway.
struct FixtureCatalog {
    ids: Vec<ModelId>,
}

impl FixtureCatalog {
    fn new(ids: &[&str]) -> Self {
        Self {
            ids: ids.iter().map(|id| ModelId::new(*id).expect("a model id")).collect(),
        }
    }
}

impl ModelOverrideResolver for FixtureCatalog {
    fn resolve(&self, raw_model: &str) -> ModelCatalogMatch {
        trogonai_harness_subagent::model_contract::match_catalog_model(&self.ids, raw_model)
    }
}

fn model_message(model: &str) -> trogonai_harness_subagent::model_contract::ModelRequest {
    validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("check carefully".to_owned()),
        message: "start".to_owned(),
        model: Some(model.to_owned()),
        effort: None,
    }))
    .expect("a valid message with an override")
}

fn message_without_override() -> trogonai_harness_subagent::model_contract::ModelRequest {
    validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("check carefully".to_owned()),
        message: "start".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("a valid message with no override")
}

fn options_with_resolver(
    invocation_id: &str,
    provider: ProviderId,
    resolver: Box<dyn ModelOverrideResolver>,
) -> ExecuteOptions<'static> {
    let mut built = options(invocation_id);
    built.defaults.provider = provider;
    built.model_override_resolver = resolver;
    built
}

async fn child_model(
    sessions: &SessionStore,
    harness: &Harness,
    start: &ChildSessionStart,
    child_id: &SessionId,
) -> ModelId {
    let resume_options = resume();
    let host = harness.host();
    let loaded = sessions
        .resume_target_for_write(
            &ResumeTarget::Id(child_id.clone()),
            &resume_options,
            &crate::subagent_execution::tool_host_runtime::harness::NoImages,
            &start.wait,
            &host,
        )
        .await
        .expect("the child session the resolution created");
    loaded.state().preferences.model.clone()
}

#[derive(Debug, Default)]
struct RecordingSteering {
    queued: Mutex<Vec<(String, SteeringReceipt)>>,
}

impl ActiveSteering for RecordingSteering {
    fn admit_active_steering(&self, text: &str, receipt: SteeringReceipt) -> bool {
        self.queued
            .lock()
            .expect("the steering recorder is not poisoned")
            .push((text.to_owned(), receipt));
        true
    }
}

fn options(invocation_id: &str) -> ExecuteOptions<'static> {
    ExecuteOptions {
        caller_id: session(ROOT),
        invocation_id: ToolCallId::new(invocation_id).expect("a tool call id"),
        parent_permission_mode: PermissionMode::Yolo,
        root_user_intent_context: None,
        root_user_evidence: None,
        defaults: Defaults {
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            provider: trogonai_harness_types::ProviderId::Gateway,
            model: ModelId::new("session/default").expect("a model"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
            conversation_language: ConversationLanguage::default(),
        },
        max_result_bytes: 1 << 20,
        timestamp_ms: UnixMillis::new(10),
        relationship_approval_id: None,
        identity_epoch: None,
        progress: None,
        model_override_resolver: Box::new(
            trogonai_harness_subagent::tool_host::options::CatalogSnapshotResolver::none(),
        ),
    }
}

#[derive(Default)]
struct NotingRunner {
    steps: Mutex<Vec<DelegationStep>>,
}

#[async_trait::async_trait(?Send)]
impl ChildRunner for NotingRunner {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &trogonai_harness_host::CancelToken,
        communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        UnavailableChildRunner
            .run(turn, message, admission, cancel, communication)
            .await
    }

    fn note_delegation(&self, delegation: DelegationNote<'_>) {
        self.steps
            .lock()
            .expect("the recorder is not poisoned")
            .push(delegation.step);
    }
}

struct ForwardingPersistence<'a> {
    native: NativeManagedExecutionPersistence<'a>,
    calls: Rc<RefCell<Vec<&'static str>>>,
}
#[async_trait::async_trait(?Send)]
impl ManagedExecutionPersistence for ForwardingPersistence<'_> {
    async fn open_records(
        &self,
        parent: &SessionId,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::ManagedRecords>, ManagedRuntimeError> {
        self.calls.borrow_mut().push("records");
        self.native.open_records(parent).await
    }
    async fn ensure_child(
        &self,
        host: &SessionHost<'_>,
        input: ManagedChildStart<'_>,
    ) -> Result<(), ManagedRuntimeError> {
        self.calls.borrow_mut().push("start");
        self.native.ensure_child(host, input).await
    }
    async fn run(
        &self,
        services: &ManagedServices<'_>,
        ctx: &mut ManagedTurnContext,
        message: DelegatedQueuedMessage,
        admission: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        self.calls.borrow_mut().push("run");
        self.native.run(services, ctx, message, admission).await
    }
    async fn result_text(&self, host: &SessionHost<'_>, child: &SessionId, work: &str) -> Option<String> {
        self.calls.borrow_mut().push("result");
        self.native.result_text(host, child, work).await
    }
}

struct ManagedAuthority;
impl trogonai_harness_subagent::authority::HostResolver for ManagedAuthority {
    fn resolve(
        &self,
        _: &SessionId,
    ) -> Result<
        trogonai_harness_subagent::authority::HostAuthority,
        trogonai_harness_subagent::authority::HostResolveError,
    > {
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: Vec::new(),
            integrations: Vec::new(),
            rules: trogonai_harness_permissions::PermissionRuleSet::new(Vec::new()),
            grants: trogonai_harness_permissions::SessionGrants::new(),
            permission_state: trogonai_harness_permissions::SessionPermissions::new(),
            mcp_view: None,
        }))
    }
}

#[test]
fn injected_managed_storage_executes_replays_and_reopens_the_canonical_registry() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let make_runtime = || {
        Runtime::new(&sessions, &host, session(ROOT), &ManagedAuthority, &start).with_managed_persistence(Box::new(
            ForwardingPersistence {
                native: NativeManagedExecutionPersistence::new(&sessions, &start),
                calls: Rc::clone(&calls),
            },
        ))
    };
    let request = message_without_override();
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let opts = options("forwarded");
    let runtime = make_runtime();
    let first = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &opts, false, &access))
        .expect("failed runner publishes a durable outcome");
    assert!(!first.success);
    assert!(calls.borrow().contains(&"start"));
    assert!(calls.borrow().contains(&"run"));
    assert!(calls.borrow().contains(&"result"));
    let runs = calls.borrow().iter().filter(|call| **call == "run").count();
    drop(runtime);
    let reopened = make_runtime();
    let replay = block_on(reopened.execute_managed(&UnavailableChildRunner, &request, &opts, false, &access))
        .expect("reopen replays committed failure");
    assert!(!replay.success);
    assert_eq!(calls.borrow().iter().filter(|call| **call == "run").count(), runs);
    assert_eq!(block_on(registry_child_count(&sessions, &session(ROOT))), 1);
    host.cancel.cancel();
    let mut cancelled_options = options("cancelled");
    cancelled_options.identity_epoch = std::num::NonZeroU64::new(999);
    assert!(matches!(
        block_on(reopened.execute_managed(&UnavailableChildRunner, &request, &cancelled_options, false, &access)),
        Err(ManagedRuntimeError::Cancelled)
    ));
    assert_eq!(calls.borrow().iter().filter(|call| **call == "run").count(), runs);
}

#[test]
fn feedback_to_a_running_child_is_noted_as_queued() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let noting = NotingRunner::default();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let message = |text: &str| {
        validate_request(RequestInput::Message(MessageInput {
            agent: "reviewer".to_owned(),
            instructions: None,
            message: text.to_owned(),
            model: None,
            effort: None,
        }))
        .expect("a valid message")
    };
    let resume_options = resume();
    let access = access(&resume_options, &start);
    block_on(runtime.execute_managed(&noting, &message("start"), &options("initial"), true, &access))
        .expect("the managed child starts");
    let (child_id, work_id) = runtime
        .yielded
        .borrow()
        .items()
        .first()
        .map(|retained| (retained.child_id.clone(), retained.work_id.clone()))
        .expect("the start retained its continuation");
    let steering = std::rc::Rc::new(RecordingSteering::default());
    assert!(runtime.attach_managed_steering(&child_id, work_id.as_str(), steering));

    block_on(runtime.execute_managed(&noting, &message("focus"), &options("feedback"), true, &access))
        .expect("feedback admission");

    assert_eq!(
        *noting.steps.lock().expect("the recorder is not poisoned"),
        vec![DelegationStep::FeedbackQueued]
    );
}

#[test]
fn a_running_persistent_child_accepts_feedback_through_the_runtime_loop() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let initial = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("check carefully".to_owned()),
        message: "start".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("a valid initial message");
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let started =
        block_on(runtime.execute_managed(&UnavailableChildRunner, &initial, &options("initial"), true, &access))
            .expect("the managed child starts");
    assert!(started.body.contains("\"pending\":true"));
    let (child_id, work_id) = runtime
        .yielded
        .borrow()
        .items()
        .first()
        .map(|retained| (retained.child_id.clone(), retained.work_id.clone()))
        .expect("the start retained its continuation");
    let steering = std::rc::Rc::new(RecordingSteering::default());
    assert!(runtime.attach_managed_steering(&child_id, work_id.as_str(), steering.clone()));

    let feedback = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "focus on cancellation".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("valid feedback");
    let delivered =
        block_on(runtime.execute_managed(&UnavailableChildRunner, &feedback, &options("feedback"), true, &access))
            .expect("feedback admission");

    assert!(delivered.body.contains(r#""delivery":"queued""#));
    let queued = steering.queued.lock().expect("the steering recorder is not poisoned");
    assert_eq!(queued[0].0, "focus on cancellation");
    queued[0]
        .1
        .store(trogonai_harness_tooling::subagent_label::SteeringDelivery::Applied);
    drop(queued);

    let update = runtime
        .prepare_yielded(4096)
        .into_iter()
        .find(|result| result.receipt_sequence != 0)
        .expect("the changed feedback receipt is projected");
    assert_eq!(update.receipt_sequence, 2);
    runtime.acknowledge_feedback(&child_id, "wrong-operation", update.receipt_sequence);
    assert_eq!(runtime.managed.feedback_updates().len(), 1);
    runtime.acknowledge_feedback(&child_id, update.work_id.as_str(), update.receipt_sequence);
    assert!(runtime.managed.feedback_updates().is_empty());
}

#[test]
fn feedback_acknowledgement_ignores_unknown_sequences() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);

    runtime.acknowledge_feedback(&session("missing"), "missing", 0);
    runtime.acknowledge_feedback(&session("missing"), "missing", u64::MAX);
    assert!(runtime.managed.feedback_updates().is_empty());
}

async fn registry_child_count(sessions: &SessionStore, root_id: &SessionId) -> usize {
    let mut capability = sessions
        .open_subagent_control_writable(root_id)
        .await
        .expect("a control hold for the root");
    let mut store = Store::new(&mut capability, root_id.clone());
    store.load().await.expect("a registry, empty or not").children.len()
}

#[test]
fn an_exact_canonical_override_resolves_through_the_public_dispatch_path() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let resolver: Box<dyn ModelOverrideResolver> =
        Box::new(FixtureCatalog::new(&["gateway/gpt-5", "gateway/gpt-5-mini"]));
    let options = options_with_resolver("exact", ProviderId::Gateway, resolver);
    let request = model_message("GATEWAY/GPT-5");
    let resume_options = resume();
    let access = access(&resume_options, &start);

    let outcome = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &options, true, &access))
        .expect("an exact override resolves");
    assert!(!outcome.body.contains("ambiguous_model"));
    assert!(!outcome.body.contains("unknown_model"));
    let child_id = runtime
        .yielded
        .borrow()
        .items()
        .first()
        .map(|retained| retained.child_id.clone())
        .expect("the resolved override started a child");
    let model = block_on(child_model(&sessions, &harness, &start, &child_id));
    assert_eq!(model.as_str(), "gateway/gpt-5");
}

#[test]
fn a_unique_confident_alias_resolves_to_its_canonical_id() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let resolver: Box<dyn ModelOverrideResolver> =
        Box::new(FixtureCatalog::new(&["gateway/gpt-5", "gateway/claude-opus"]));
    let options = options_with_resolver("alias", ProviderId::Gateway, resolver);
    let request = model_message("claude-opus");
    let resume_options = resume();
    let access = access(&resume_options, &start);

    let outcome = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &options, true, &access))
        .expect("a unique confident alias resolves");
    assert!(!outcome.body.contains("ambiguous_model"));
    assert!(!outcome.body.contains("unknown_model"));
    let child_id = runtime
        .yielded
        .borrow()
        .items()
        .first()
        .map(|retained| retained.child_id.clone())
        .expect("the resolved alias started a child");
    let model = block_on(child_model(&sessions, &harness, &start, &child_id));
    assert_eq!(model.as_str(), "gateway/claude-opus");
}

#[test]
fn an_ambiguous_override_is_rejected_before_any_child_is_created() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let resolver: Box<dyn ModelOverrideResolver> =
        Box::new(FixtureCatalog::new(&["gateway/gpt-5-high", "gateway/gpt-5-low"]));
    let options = options_with_resolver("ambiguous", ProviderId::Gateway, resolver);
    let request = model_message("gpt-5");
    let resume_options = resume();
    let access = access(&resume_options, &start);

    let outcome = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &options, true, &access))
        .expect("an ambiguous override is answered rather than failing the call");
    assert!(!outcome.success);
    assert!(outcome.body.contains(r#""error_code":"ambiguous_model""#));
    assert!(outcome.body.contains("gateway/gpt-5-high"));
    assert!(outcome.body.contains("gateway/gpt-5-low"));
    assert!(runtime.yielded.borrow().items().is_empty());
    assert_eq!(block_on(registry_child_count(&sessions, &session(ROOT))), 0);
}

#[test]
fn an_unknown_override_is_rejected_with_bounded_suggestions_and_no_child() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let resolver: Box<dyn ModelOverrideResolver> = Box::new(FixtureCatalog::new(&[
        "gateway/gpt-5",
        "gateway/gpt-5-mini",
        "gateway/gpt-5-nano",
        "gateway/gpt-5-codex",
        "gateway/gpt-5-pro",
    ]));
    let options = options_with_resolver("unknown", ProviderId::Gateway, resolver);
    let request = model_message("totally-unheard-of-model");
    let resume_options = resume();
    let access = access(&resume_options, &start);

    let outcome = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &options, true, &access))
        .expect("an unknown override is answered rather than failing the call");
    assert!(!outcome.success);
    assert!(outcome.body.contains(r#""error_code":"unknown_model""#));
    assert!(runtime.yielded.borrow().items().is_empty());
    assert_eq!(block_on(registry_child_count(&sessions, &session(ROOT))), 0);
}

#[test]
fn an_omitted_override_inherits_the_parent_defaults_unchanged() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let resolver: Box<dyn ModelOverrideResolver> = Box::new(FixtureCatalog::new(&["gateway/gpt-5"]));
    let options = options_with_resolver("no-override", ProviderId::Gateway, resolver);
    let request = message_without_override();
    let resume_options = resume();
    let access = access(&resume_options, &start);

    let outcome = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &options, true, &access))
        .expect("no override leaves the parent defaults in place");
    assert!(!outcome.body.contains("ambiguous_model"));
    assert!(!outcome.body.contains("unknown_model"));
    let child_id = runtime
        .yielded
        .borrow()
        .items()
        .first()
        .map(|retained| retained.child_id.clone())
        .expect("the request still started a child");
    let model = block_on(child_model(&sessions, &harness, &start, &child_id));
    assert_eq!(model.as_str(), options.defaults.model.as_str());
}

#[test]
fn a_configured_provider_passes_the_raw_override_through_unchecked() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let resolver: Box<dyn ModelOverrideResolver> = Box::new(FixtureCatalog::new(&["gateway/gpt-5"]));
    let options = options_with_resolver("configured", ProviderId::Codex, resolver);
    let request = model_message("whatever-the-codex-backend-calls-it");
    let resume_options = resume();
    let access = access(&resume_options, &start);

    let outcome = block_on(runtime.execute_managed(&UnavailableChildRunner, &request, &options, true, &access))
        .expect("a non-gateway override is never checked against the gateway catalog");
    assert!(!outcome.body.contains("ambiguous_model"));
    assert!(!outcome.body.contains("unknown_model"));
    let child_id = runtime
        .yielded
        .borrow()
        .items()
        .first()
        .map(|retained| retained.child_id.clone())
        .expect("the raw override still started a child");
    let model = block_on(child_model(&sessions, &harness, &start, &child_id));
    assert_eq!(model.as_str(), "whatever-the-codex-backend-calls-it");
}
#[test]
fn managed_approval_cancellation_survives_an_observers_worker_borrow() {
    let worker = Rc::new(RefCell::new(WorkerRuntime::new()));
    let tracer = Arc::new(Tracer::disabled());
    let cancel = trogonai_harness_host::CancelToken::new();
    let route = ManagedApprovalWorker {
        waiter: crate::subagent_execution::turn_context::permission::TurnWaiter::new(
            Rc::clone(&worker),
            Arc::clone(&tracer),
        ),
        worker: Rc::clone(&worker),
        tracer,
        cancel: cancel.clone(),
    };
    let borrowed = worker.borrow_mut();
    trogonai_harness_subagent::approval_registry::ApprovalWaiter::cancel_approval_turn(&route);
    assert!(cancel.is_cancelled());
    drop(borrowed);
    trogonai_harness_subagent::approval_registry::ApprovalWaiter::cancel_approval_turn(&route);
}

/// Holds every child turn until the test opens it, so several can be running at once.
#[derive(Default)]
struct Gate {
    open: std::cell::Cell<bool>,
    entered: std::cell::Cell<usize>,
    wakers: RefCell<Vec<std::task::Waker>>,
}

impl Gate {
    fn release(&self) {
        self.open.set(true);
        for waker in self.wakers.borrow_mut().drain(..) {
            waker.wake();
        }
    }
}

struct GatedRunner<'a> {
    gate: &'a Gate,
}

#[async_trait::async_trait(?Send)]
impl ChildRunner for GatedRunner<'_> {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &trogonai_harness_host::CancelToken,
        communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        self.gate.entered.set(self.gate.entered.get() + 1);
        std::future::poll_fn(|context| {
            if self.gate.open.get() {
                std::task::Poll::Ready(())
            } else {
                self.gate.wakers.borrow_mut().push(context.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await;
        UnavailableChildRunner
            .run(turn, message, admission, cancel, communication)
            .await
    }
}

/// Polls `pending` until `settled` holds, as a parent's tool batch would drive its calls.
fn drive_until<F: std::future::Future<Output: std::fmt::Debug>>(
    pending: &mut futures_util::stream::FuturesUnordered<F>,
    settled: impl Fn() -> bool,
) {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    for _ in 0..10_000 {
        if settled() {
            return;
        }
        match pending.poll_next_unpin(&mut context) {
            std::task::Poll::Ready(None) => return,
            std::task::Poll::Ready(Some(early)) => {
                panic!("a call settled before the gate opened: {early:?}")
            }
            std::task::Poll::Pending => {}
        }
    }
    panic!("the calls never settled");
}

fn error_code(result: &ManagedExecutionResult) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(&result.body).expect("json");
    body["error_code"].as_str().map(str::to_owned)
}

#[test]
fn the_running_cap_refuses_the_ninth_concurrent_child_until_one_finishes() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let entropy = trogonai_harness_host::memory::SequentialEntropy::new();
    let host = harness.host_minting(&entropy);
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &ManagedAuthority, &start);
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let gate = Gate::default();
    let runner = GatedRunner { gate: &gate };
    let requests: Vec<_> = (0..8)
        .map(|index| run_with_access(&format!("task {index}"), None))
        .collect();
    let call_options: Vec<_> = (0..8).map(|index| options(&format!("batch-{index}"))).collect();

    // A full batch of eight runs is the default cap exactly, so none is refused.
    let mut batch: futures_util::stream::FuturesUnordered<_> = requests
        .iter()
        .zip(&call_options)
        .map(|(request, opts)| runtime.execute_managed(&runner, request, opts, false, &access))
        .collect();
    drive_until(&mut batch, || gate.entered.get() == 8);
    assert_eq!(runtime.running_child_count(), 8);

    let ninth = block_on(runtime.execute_managed(
        &UnavailableChildRunner,
        &run_with_access("one too many", None),
        &options("ninth"),
        false,
        &access,
    ))
    .expect("a refusal, not a runtime error");
    assert!(!ninth.success);
    assert_eq!(error_code(&ninth).as_deref(), Some("too_many_running_children"));
    assert!(
        ninth.body.contains(ChildLimit::RunningChildren.guidance()),
        "{}",
        ninth.body
    );
    assert_eq!(gate.entered.get(), 8, "the refused run never started a turn");

    gate.release();
    let finished: Vec<_> = block_on(futures_util::StreamExt::collect::<Vec<_>>(batch));
    assert_eq!(finished.len(), 8);
    for result in &finished {
        let result = result.as_ref().expect("each run settles");
        assert_ne!(error_code(result).as_deref(), Some("too_many_running_children"));
    }
    assert_eq!(runtime.running_child_count(), 0);

    let after = block_on(runtime.execute_managed(
        &UnavailableChildRunner,
        &run_with_access("now there is room", None),
        &options("after"),
        false,
        &access,
    ))
    .expect("the run settles");
    assert_ne!(error_code(&after).as_deref(), Some("too_many_running_children"));
}

#[test]
fn a_running_cap_of_zero_lets_any_number_of_children_run_at_once() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let entropy = trogonai_harness_host::memory::SequentialEntropy::new();
    let host = harness.host_minting(&entropy);
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &ManagedAuthority, &start)
        .with_running_child_limit(trogonai_harness_config::MaxRunningSubagents::from_count(0));
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let gate = Gate::default();
    let runner = GatedRunner { gate: &gate };
    let requests: Vec<_> = (0..12)
        .map(|index| run_with_access(&format!("task {index}"), None))
        .collect();
    let call_options: Vec<_> = (0..12).map(|index| options(&format!("wide-{index}"))).collect();
    let mut calls: futures_util::stream::FuturesUnordered<_> = requests
        .iter()
        .zip(&call_options)
        .map(|(request, opts)| runtime.execute_managed(&runner, request, opts, false, &access))
        .collect();
    drive_until(&mut calls, || gate.entered.get() == 12);
    assert_eq!(runtime.running_child_count(), 12);
    gate.release();
    let finished: Vec<_> = block_on(futures_util::StreamExt::collect::<Vec<_>>(calls));
    assert_eq!(finished.len(), 12);
    assert_eq!(runtime.running_child_count(), 0);
}

#[test]
fn an_ordinary_create_is_refused_at_the_running_cap_without_creating_a_child() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let entropy = trogonai_harness_host::memory::SequentialEntropy::new();
    let host = harness.host_minting(&entropy);
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &ManagedAuthority, &start)
        .with_running_child_limit(trogonai_harness_config::MaxRunningSubagents::from_count(1));
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let gate = Gate::default();
    let runner = GatedRunner { gate: &gate };
    let request = run_with_access("hold the only place", None);
    let opts = options("holder");
    let mut holder: futures_util::stream::FuturesUnordered<_> =
        std::iter::once(runtime.execute_managed(&runner, &request, &opts, false, &access)).collect();
    drive_until(&mut holder, || gate.entered.get() == 1);

    let mut create = trogonai_harness_subagent::command::Command::Create(
        trogonai_harness_subagent::command::CreateCommand::validated(trogonai_harness_subagent::command::CreateInput {
            name: Some("helper".to_owned()),
            mode: Some(trogonai_harness_subagent::Mode::Persistent),
            prompt: Some("start".to_owned()),
            ..Default::default()
        })
        .expect("a valid create"),
    );
    let envelope = block_on(runtime.execute_owned(&UnavailableChildRunner, &access, &mut create, options("create")));
    let body: serde_json::Value = serde_json::from_str(&envelope).expect("json");
    assert_eq!(body["error_code"], "too_many_running_children");
    assert_eq!(body["retryable"], false);
    assert_eq!(body["requested"], ChildLimit::RunningChildren.guidance());
    assert_eq!(gate.entered.get(), 1);

    gate.release();
    drop(block_on(futures_util::StreamExt::collect::<Vec<_>>(holder)));
    assert_eq!(runtime.running_child_count(), 0);
}

/// Hands every turn back unrun, keeping what it was admitted to.
#[derive(Default)]
struct AdmissionRecorder {
    admitted: Mutex<Vec<AdmissionSnapshot>>,
}

impl AdmissionRecorder {
    fn only(&self) -> AdmissionSnapshot {
        let admitted = self.admitted.lock().expect("the recorder is not poisoned");
        assert_eq!(admitted.len(), 1, "exactly one child turn was admitted");
        admitted[0].clone()
    }
}

#[async_trait::async_trait(?Send)]
impl ChildRunner for AdmissionRecorder {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &trogonai_harness_host::CancelToken,
        communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        self.admitted
            .lock()
            .expect("the recorder is not poisoned")
            .push(admission.clone());
        UnavailableChildRunner
            .run(turn, message, admission, cancel, communication)
            .await
    }
}

fn run_with_access(task: &str, access: Option<trogonai_harness_subagent::ChildAccess>) -> ModelRequest {
    validate_request(RequestInput::Run(trogonai_harness_subagent::model_contract::RunInput {
        task: task.to_owned(),
        access,
        ..Default::default()
    }))
    .expect("a valid run")
}

/// What a run's child was offered, sorted so the order tools were
/// registered in does not matter.
fn offered_to_a_run(
    registry: &trogonai_harness_tooling::Registry,
    rules: trogonai_harness_permissions::PermissionRuleSet,
    request: &ModelRequest,
) -> (Vec<String>, AdmissionSnapshot) {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let authority = CapturedHost::over(
        registry,
        rules,
        vec![trogonai_harness_types::ToolName::new("mcp__docs__search").expect("an alias")],
    );
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &authority, &start);
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let recorder = AdmissionRecorder::default();

    block_on(runtime.execute_managed(&recorder, request, &options("access"), false, &access))
        .expect("the run publishes an outcome");

    let admitted = recorder.only();
    (offered_names(&admitted, registry), admitted)
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_read_only_run_offers_its_child_only_what_plan_mode_admits() {
    let registry = shipped_tools_of_every_risk();
    let (offered, admitted) = offered_to_a_run(
        &registry,
        trogonai_harness_permissions::PermissionRuleSet::default(),
        &run_with_access("look around", Some(trogonai_harness_subagent::ChildAccess::ReadOnly)),
    );

    assert_eq!(
        offered,
        ["grep_files", "read_file"],
        "file_info, semantic_search and read_tool_result change nothing, but reading \
             was promised only what plan mode admits"
    );
    assert!(
        admitted.integration_names.is_empty(),
        "an MCP tool's risk is its server's word, so a read-only child gets none"
    );
    assert!(admitted.mcp_view.is_none());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_run_that_names_no_access_offers_what_a_child_always_got() {
    let registry = shipped_tools_of_every_risk();
    let (offered, admitted) = offered_to_a_run(
        &registry,
        trogonai_harness_permissions::PermissionRuleSet::default(),
        &run_with_access("look around", None),
    );

    assert_eq!(
        offered,
        [
            "file_info",
            "grep_files",
            "memory",
            "read_file",
            "read_tool_result",
            "semantic_search",
            "shell",
            "write_file"
        ]
    );
    assert_eq!(
        admitted
            .integration_names
            .iter()
            .map(trogonai_harness_types::ToolName::as_str)
            .collect::<Vec<_>>(),
        ["mcp__docs__search"]
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_read_only_run_never_offers_a_tool_its_parent_was_denied() {
    let registry = shipped_tools_of_every_risk();
    let denied =
        trogonai_harness_permissions::PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "grep_files",
            "*",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
    let (offered, _) = offered_to_a_run(
        &registry,
        denied,
        &run_with_access("look around", Some(trogonai_harness_subagent::ChildAccess::ReadOnly)),
    );

    assert_eq!(offered, ["read_file"]);
}
