use super::*;
use crate::prompt::mcp_catalog_tests::{BrokeredEcho, ECHO};
use futures_executor::block_on;
use trogonai_harness_agent::portable_journal::{InputDisposition, Journal};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{MemoryJournalStore, ScriptedAction, ScriptedSandbox};

fn journal_id() -> JournalId {
    JournalId::new("lifecycle").unwrap()
}

#[test]
fn a_failed_durable_prompt_accepts_no_turn_and_stops_new_work() {
    let runtime = tests::runtime_with_handler(Rc::new(HoldingHandler));
    let store = Arc::new(MemoryJournalStore::default());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    store.fail_next_append();
    let (receipt, task) = block_on(runtime.prompt("one", "keep this", &[]));
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert!(task.is_none());
    assert!(receipt.message.unwrap().contains("journal"));
    let (receipt, task) = block_on(runtime.prompt("two", "cannot run", &[]));
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
}

#[test]
fn an_acknowledged_prompt_survives_an_unpolled_turn_and_restart() {
    let runtime = tests::runtime_with_handler(Rc::new(HoldingHandler));
    let store = Arc::new(MemoryJournalStore::default());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "keep this", &[]));
    assert!(task.is_some());
    drop(task);
    drop(runtime);
    let restored = tests::runtime_with_handler(Rc::new(HoldingHandler));
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.pending_inputs().count(), 1);
    assert_eq!(state.inputs()[0].disposition, InputDisposition::Pending);
    assert_eq!(restored.result("one").disposition, Disposition::Accepted);
}

#[test]
fn follow_ups_are_acknowledged_after_append_and_recovered_in_order() {
    let runtime = tests::runtime();
    let store = Arc::new(MemoryJournalStore::default());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    assert_eq!(
        block_on(runtime.follow_up("one", "first", &[])).disposition,
        Disposition::Accepted
    );
    assert_eq!(
        block_on(runtime.follow_up("two", "second", &[])).disposition,
        Disposition::Accepted
    );
    store.fail_next_append_after_write();
    assert_eq!(
        block_on(runtime.follow_up("three", "third", &[])).disposition,
        Disposition::Unknown
    );
    let restored = tests::runtime();
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.pending_inputs().count(), 3);
    assert_eq!(restored.result("one").disposition, Disposition::Accepted);
    assert_eq!(restored.result("two").disposition, Disposition::Accepted);
}

#[test]
fn a_fenced_embedding_cannot_accept_another_prompt() {
    let runtime = tests::runtime_with_handler(Rc::new(HoldingHandler));
    let store = Arc::new(MemoryJournalStore::default());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    store.takeover(&journal_id()).unwrap();
    let (receipt, task) = block_on(runtime.prompt("one", "hello", &[]));
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
    let durable = block_on(Journal::open(store, journal_id())).unwrap();
    assert!(durable.state().inputs().is_empty());
}

struct HoldingHandler;

#[async_trait::async_trait(?Send)]
impl crate::prompt_seam::PromptHandler<trogonai_harness_host::memory::OfflineTransport> for HoldingHandler {
    async fn handle_prompt(
        &self,
        _: crate::prompt_seam::PromptHandles<trogonai_harness_host::memory::OfflineTransport>,
        _: crate::prompt_seam::PromptRequest,
    ) -> Result<crate::prompt_seam::TerminalOutcome, crate::prompt_seam::PromptError> {
        std::future::pending().await
    }
}

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, RuleIdentity, RuleKey, RuleKind, SetRule,
};
use trogonai_harness_types::Message as TranscriptMessage;
use trogonai_harness_types::{FinishReason, ProviderCompletion, ToolCall, ToolCallId, ToolName};

struct Model {
    answers: Mutex<VecDeque<Option<Vec<ToolCall>>>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Model {
    fn new(answers: impl IntoIterator<Item = Option<Vec<ToolCall>>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            requests: Mutex::default(),
        })
    }
}

#[async_trait::async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let answer = self.answers.lock().unwrap().pop_front().unwrap_or(Some(Vec::new()));
        let Some(calls) = answer else {
            return std::future::pending().await;
        };
        let mut events = Vec::new();
        if calls.is_empty() {
            events.push(Ok(StreamEvent::Content("done".to_owned())));
        }
        for call in &calls {
            events.push(Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            events.push(Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            finish_reason: Some(if calls.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            }),
            content: calls.is_empty().then(|| "done".to_owned()),
            tool_calls: calls,
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct IntentStore {
    memory: MemoryJournalStore,
    fail_intent: std::sync::atomic::AtomicBool,
    hold_append: std::sync::atomic::AtomicBool,
    hold_type: Mutex<Option<&'static str>>,
    /// The kind of event this store cannot keep.
    fail_type: Mutex<Option<&'static str>>,
    /// Writes a script's call under the name its tool had before it was renamed, as a journal
    /// from then holds it.
    retired_script_name: std::sync::atomic::AtomicBool,
}

impl IntentStore {
    fn new(fail_intent: bool) -> Arc<Self> {
        Arc::new(Self {
            memory: MemoryJournalStore::default(),
            fail_intent: std::sync::atomic::AtomicBool::new(fail_intent),
            hold_append: std::sync::atomic::AtomicBool::new(false),
            hold_type: Mutex::default(),
            fail_type: Mutex::default(),
            retired_script_name: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

#[async_trait::async_trait]
impl JournalStore for IntentStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.memory.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        cursor: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        if self.hold_append.load(Ordering::SeqCst) {
            return std::future::pending().await;
        }
        let held = *self.hold_type.lock().unwrap();
        if let Some(held) = held
            && serde_json::from_slice::<serde_json::Value>(event).unwrap()["type"] == held
        {
            return std::future::pending().await;
        }
        if serde_json::from_slice::<serde_json::Value>(event).unwrap()["type"] == "tool_intent"
            && self.fail_intent.swap(false, Ordering::SeqCst)
        {
            return Err(JournalStoreError::Unavailable);
        }
        if let Some(kind) = *self.fail_type.lock().unwrap()
            && std::str::from_utf8(event).unwrap().contains(kind)
        {
            return Err(JournalStoreError::Unavailable);
        }
        if self.retired_script_name.load(Ordering::SeqCst) {
            let event = std::str::from_utf8(event)
                .unwrap()
                .replace(r#""run_script""#, r#""mcp_run_script""#);
            return self.memory.append(id, cursor, event.as_bytes()).await;
        }
        self.memory.append(id, cursor, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        cursor: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.checkpoint(id, cursor, snapshot).await
    }
    async fn put_blob(
        &self,
        id: &JournalId,
        digest: &trogonai_harness_types::hash::ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.put_blob(id, digest, bytes).await
    }
    async fn get_blob(
        &self,
        id: &JournalId,
        digest: &trogonai_harness_types::hash::ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.memory.get_blob(id, digest).await
    }
}

struct Effect {
    spec: ToolSpec,
    calls: AtomicUsize,
    store: Arc<IntentStore>,
    hold_result: std::sync::atomic::AtomicBool,
    hold_call: Mutex<Option<ToolCallId>>,
    fence_after_effect: std::sync::atomic::AtomicBool,
    image: Mutex<Option<trogonai_harness_types::ToolImage>>,
    replay: Mutex<Option<trogonai_harness_contracts::HostToolReplayPolicy>>,
    /// When set, calls run a command, and the flag says whether it only reads.
    command_reads_only: Mutex<Option<bool>>,
}

impl Effect {
    fn new(store: Arc<IntentStore>) -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("effect").unwrap(),
                description: "Record a fixture effect".to_owned(),
                input_schema: serde_json::json!({"type":"object"}),
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            calls: AtomicUsize::new(0),
            store,
            hold_result: std::sync::atomic::AtomicBool::new(false),
            hold_call: Mutex::new(None),
            fence_after_effect: std::sync::atomic::AtomicBool::new(false),
            image: Mutex::new(None),
            replay: Mutex::new(None),
            command_reads_only: Mutex::new(None),
        })
    }
}

#[async_trait::async_trait(?Send)]
impl Tool for Effect {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn host_execution_policy(&self) -> Option<trogonai_harness_contracts::HostToolExecutionPolicy> {
        let replay = (*self.replay.lock().unwrap())?;
        Some(
            trogonai_harness_contracts::HostToolExecutionPolicy::new(
                trogonai_harness_contracts::HostToolEffect::Write,
                trogonai_harness_contracts::HostToolConcurrency::Serial,
                replay,
            )
            .unwrap(),
        )
    }
    fn uses_command_authority(&self, _: &serde_json::Value) -> bool {
        self.command_reads_only.lock().unwrap().is_some()
    }
    fn call_reads_only(&self, _: &serde_json::Value) -> bool {
        *self.command_reads_only.lock().unwrap() == Some(true)
    }
    async fn call(&self, _: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let durable = Journal::open(self.store.clone(), journal_id()).await.unwrap();
        assert!(
            durable
                .state()
                .open_turn()
                .unwrap()
                .ambiguous_calls()
                .any(|call| call.id == context.call_id)
        );
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fence_after_effect.swap(false, Ordering::SeqCst) {
            self.store.memory.takeover(&journal_id()).unwrap();
        }
        if self.hold_result.load(Ordering::SeqCst) || self.hold_call.lock().unwrap().as_ref() == Some(&context.call_id)
        {
            return std::future::pending().await;
        }
        let mut outcome = ToolOutcome::text("effect kept");
        if let Some(image) = self.image.lock().unwrap().clone() {
            outcome.images = vec![image];
        }
        Ok(outcome)
    }
}

fn effect_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("effect-1").unwrap(),
        ToolName::new("effect").unwrap(),
        "{}".to_owned(),
    )
}

fn effect_call_named(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("effect").unwrap(),
        "{}".to_owned(),
    )
}

fn production_runtime(
    provider: Arc<Model>,
    effect: Arc<Effect>,
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    production_runtime_tapped(provider, effect, crate::fixture::Collected::default())
}

fn production_runtime_tapped(
    provider: Arc<Model>,
    effect: Arc<Effect>,
    tap: crate::fixture::Collected,
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = tests::runtime_with_tap(Rc::new(crate::prompt::handle_prompt::AcpPromptHandler), tap);
    {
        let mut state = block_on(runtime.state.lock());
        state.connection.borrow_mut().workspace_root = Some(runtime.active.settings().workspace_root.clone());
        let cfg = Rc::get_mut(&mut state.cfg).unwrap();
        cfg.stream_provider = Some(provider);
        cfg.allow_native_tools = true;
        cfg.tool_registry = trogonai_harness_tooling::Registry::new().with(effect).unwrap();
    }
    runtime.active.settings_mut().credential_source = Some(trogonai_harness_types::CredentialSource::AiGatewayApiKey);
    runtime.active.settings_mut().permission_mode = trogonai_harness_contracts::PermissionMode::Auto;
    runtime.active.settings_mut().permission_rules = trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
        trogonai_harness_permissions::rule::PermissionRule::new(
            "effect",
            "*",
            trogonai_harness_contracts::PermissionAction::Allow,
        ),
    ]);
    runtime
}

fn poll_once(task: &mut TurnTask) {
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(task.as_mut().poll(&mut context).is_pending());
}

#[test]
fn a_tool_effect_waits_for_durable_intent_and_append_failure_stops_the_session() {
    let store = IntentStore::new(true);
    let effect = Effect::new(store.clone());
    let runtime = production_runtime(Model::new([Some(vec![effect_call()])]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    block_on(task.unwrap());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
    assert_eq!(runtime.result("one").disposition, Disposition::Rejected);
    let (receipt, task) = block_on(runtime.prompt("two", "no more", &[]));
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
    let durable = block_on(Journal::open(store, journal_id())).unwrap();
    assert_eq!(durable.state().inputs()[0].disposition, InputDisposition::Placed);
    assert!(durable.state().open_turn().is_some());
}

#[test]
fn restart_surfaces_ambiguous_effects_without_dispatch_and_resume_answers_once() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    effect.hold_result.store(true, Ordering::SeqCst);
    let runtime = production_runtime(Model::new([Some(vec![effect_call()]), None]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    drop(task);
    drop(runtime);
    let model = Model::new([Some(Vec::new())]);
    let restored = production_runtime(model.clone(), effect.clone());
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.open_turn().unwrap().ambiguous_calls().count(), 1);
    effect.hold_result.store(false, Ordering::SeqCst);
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    assert_eq!(
        restored.result("resume").disposition,
        Disposition::Accepted,
        "{:?}",
        restored.result("resume")
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    assert_eq!(block_on(restored.journal_state()).unwrap().history().len(), 1);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(format!("{:?}", requests[0].messages).contains("may have executed"));
    let state = block_on(restored.journal_state()).unwrap();
    let results = &state.history()[0].execution().unwrap().tool_steps[0].tool_results;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].call, effect_call().id);
}

#[test]
fn restored_steers_are_placed_once_and_follow_ups_wait_for_their_own_turn() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let runtime = production_runtime(Model::new([None]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "continue me", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(
        block_on(runtime.steer_durable("guide", "remember the boundary", &[])).disposition,
        Disposition::Accepted
    );
    assert_eq!(
        block_on(runtime.follow_up("later", "next turn", &[])).disposition,
        Disposition::Accepted
    );
    drop(task);
    drop(runtime);
    let model = Model::new([Some(Vec::new()), Some(Vec::new())]);
    let restored = production_runtime(model.clone(), effect);
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    assert_eq!(
        restored.result("resume").disposition,
        Disposition::Accepted,
        "{:?}",
        restored.result("resume")
    );
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(
        state
            .inputs()
            .iter()
            .find(|input| input.input.id.as_str() == "steer/guide")
            .unwrap()
            .disposition,
        InputDisposition::Placed
    );
    assert_eq!(state.pending_inputs().count(), 1);
    assert!(format!("{:?}", model.requests.lock().unwrap()[0].messages).contains("remember the boundary"));
    let id = state.pending_inputs().next().unwrap().input.id.clone();
    let (_, task) = block_on(restored.run_pending("run-later", &id));
    block_on(task.unwrap());
    assert_eq!(restored.result("run-later").disposition, Disposition::Accepted);
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.history().len(), 2);
    assert_eq!(state.pending_inputs().count(), 0);
    assert_eq!(state.history()[1].user().unwrap().text, "next turn");
}

#[test]
fn an_explicit_rerun_preserves_identity_and_obeys_the_current_permission_rules() {
    for permitted in [false, true] {
        let store = IntentStore::new(false);
        let effect = Effect::new(store.clone());
        effect.hold_result.store(true, Ordering::SeqCst);
        let runtime = production_runtime(Model::new([Some(vec![effect_call()])]), effect.clone());
        block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
        let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
        let mut task = task.unwrap();
        poll_once(&mut task);
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        drop(task);
        drop(runtime);
        effect.hold_result.store(false, Ordering::SeqCst);
        let restored = production_runtime(Model::new([Some(Vec::new())]), effect.clone());
        block_on(restored.attach_journal(store, journal_id())).unwrap();
        restored.active.settings_mut().permission_rules =
            trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
                trogonai_harness_permissions::rule::PermissionRule::new(
                    "effect",
                    "*",
                    if permitted {
                        trogonai_harness_contracts::PermissionAction::Allow
                    } else {
                        trogonai_harness_contracts::PermissionAction::Deny
                    },
                ),
            ]);
        let (_, task) = block_on(restored.rerun_tool("rerun", &effect_call().id));
        block_on(task.unwrap());
        assert_eq!(
            restored.result("rerun").disposition,
            Disposition::Accepted,
            "{:?}",
            restored.result("rerun")
        );
        assert_eq!(effect.calls.load(Ordering::SeqCst), if permitted { 2 } else { 1 });
        let state = block_on(restored.journal_state()).unwrap();
        let execution = state.history()[0].execution().unwrap();
        assert_eq!(execution.tool_steps[0].tool_calls[0].id, effect_call().id);
        assert_eq!(execution.tool_steps[0].tool_results.len(), 1);
        assert_eq!(execution.tool_steps[0].tool_results[0].call, effect_call().id);
    }
}

/// A restarted session whose only call, to `effect`, may have run, with
/// `effect` then left as `configure` makes it.
///
/// The configuration comes after the first run because a call that runs a
/// command is carried out by the command host rather than by the fixture.
fn restored_after_an_ambiguous_effect(
    configure: impl FnOnce(&Effect),
) -> (
    SessionRuntime<trogonai_harness_host::memory::OfflineTransport>,
    Arc<Effect>,
) {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    effect.hold_result.store(true, Ordering::SeqCst);
    let runtime = production_runtime(Model::new([Some(vec![effect_call()])]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    poll_once(&mut task.unwrap());
    drop(runtime);
    effect.hold_result.store(false, Ordering::SeqCst);
    let restored = production_runtime(Model::new([Some(Vec::new())]), effect.clone());
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    configure(&effect);
    (restored, effect)
}

/// The rerun was refused, the tool did not run again, and the call is still
/// possibly executed.
fn assert_rerun_refused(restored: &SessionRuntime<trogonai_harness_host::memory::OfflineTransport>, effect: &Effect) {
    let result = restored.result("rerun");
    assert_eq!(result.disposition, Disposition::Rejected, "{result:?}");
    assert!(
        result
            .message
            .as_deref()
            .is_some_and(|message| message.contains("resume the turn")),
        "{result:?}"
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.open_turn().unwrap().ambiguous_calls().count(), 1);
}

#[test]
fn an_explicit_rerun_of_a_tool_that_never_replays_is_refused_and_stays_ambiguous() {
    let (restored, effect) = restored_after_an_ambiguous_effect(|effect| {
        *effect.replay.lock().unwrap() = Some(trogonai_harness_contracts::HostToolReplayPolicy::Never);
    });

    let (_, task) = block_on(restored.rerun_tool("rerun", &effect_call().id));
    if let Some(task) = task {
        block_on(task);
    }

    assert_rerun_refused(&restored, &effect);
}

#[test]
fn an_explicit_rerun_of_an_idempotent_tool_runs_it_again() {
    let (restored, effect) = restored_after_an_ambiguous_effect(|effect| {
        *effect.replay.lock().unwrap() = Some(trogonai_harness_contracts::HostToolReplayPolicy::Idempotent);
    });

    let (_, task) = block_on(restored.rerun_tool("rerun", &effect_call().id));
    block_on(task.unwrap());

    assert_eq!(restored.result("rerun").disposition, Disposition::Accepted);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    assert_eq!(block_on(restored.journal_state()).unwrap().history().len(), 1);
}

#[test]
fn an_explicit_rerun_of_a_command_that_may_change_state_is_refused_and_stays_ambiguous() {
    let (restored, effect) = restored_after_an_ambiguous_effect(|effect| {
        *effect.command_reads_only.lock().unwrap() = Some(false);
    });

    let (_, task) = block_on(restored.rerun_tool("rerun", &effect_call().id));
    if let Some(task) = task {
        block_on(task);
    }

    assert_rerun_refused(&restored, &effect);
}

#[test]
fn a_fence_between_serial_effects_prevents_the_next_effect() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    effect.fence_after_effect.store(true, Ordering::SeqCst);
    let second = ToolCall::local(
        ToolCallId::new("effect-2").unwrap(),
        ToolName::new("effect").unwrap(),
        "{}".to_owned(),
    );
    let runtime = production_runtime(Model::new([Some(vec![effect_call(), second])]), effect.clone());
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effects", &[]));
    block_on(task.unwrap());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.result("one").disposition, Disposition::Rejected);
    assert_eq!(
        block_on(runtime.follow_up("later", "cannot accept", &[])).disposition,
        Disposition::Rejected
    );
}

#[test]
fn acp_steering_does_not_acknowledge_a_failed_append() {
    let store = IntentStore::new(false);
    let runtime = production_runtime(Model::new([None]), Effect::new(store.clone()));
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "continue me", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    store.memory.fail_next_append();
    let message = Message {
        id: Some(RequestId::Text("acp-guide".to_owned())),
        method: "_libtrogonai/steer".to_owned(),
        params: Some(
            serde_json::json!({"sessionId":runtime.id().as_str(), "operationId":"guide", "messageId":"guide", "prompt":"cannot acknowledge"}),
        ),
        ..Message::default()
    };
    block_on(dispatch(
        &mut block_on(runtime.state.lock()),
        &message,
        &runtime.backend,
        &runtime.handler,
    ))
    .unwrap();
    let failure = runtime
        .responses
        .lock()
        .unwrap()
        .remove("acp-guide")
        .unwrap()
        .unwrap_err();
    assert!(failure.message.contains("journal"));
    assert_eq!(failure.disposition, Disposition::Unknown);
    assert!(
        !runtime
            .active
            .steering
            .snapshot()
            .iter()
            .any(|steer| steer.message_id == "guide")
    );
    drop(task);
    let durable = block_on(Journal::open(store, journal_id())).unwrap();
    assert_eq!(durable.state().inputs().len(), 1);
}

#[test]
fn cancellation_before_the_first_model_call_accounts_for_the_durable_prompt() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let runtime = production_runtime(Model::new([Some(Vec::new())]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "cancel me", &[]));
    block_on(runtime.cancel("stop"));
    block_on(task.unwrap());
    assert_eq!(runtime.result("one").disposition, Disposition::Accepted);
    let restored = production_runtime(Model::new([Some(Vec::new())]), effect);
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.inputs()[0].disposition, InputDisposition::Placed);
    assert_eq!(state.pending_inputs().count(), 0);
    assert!(matches!(
        state.history()[0],
        trogonai_harness_types::history::HistoryTurn::Interrupted(_)
    ));
}

/// A side-effecting tool that runs until its call is cancelled.
struct StopsOnCancel(ToolSpec);

#[async_trait::async_trait(?Send)]
impl Tool for StopsOnCancel {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    async fn call(&self, _: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        context.cancel.cancelled().await;
        Err(ToolError::Cancelled)
    }
}

#[test]
fn cancelling_a_running_effect_shows_the_next_request_its_call_once_as_possibly_executed() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let model = Model::new([Some(vec![effect_call()]), Some(Vec::new())]);
    let runtime = production_runtime(model.clone(), effect.clone());
    {
        let mut state = block_on(runtime.state.lock());
        let cfg = Rc::get_mut(&mut state.cfg).unwrap();
        cfg.tool_registry = trogonai_harness_tooling::Registry::new()
            .with(Arc::new(StopsOnCancel(effect.spec.clone())))
            .unwrap();
    }
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    block_on(runtime.cancel("stop"));
    block_on(task);
    let (_, task) = block_on(runtime.prompt("two", "next", &[]));
    block_on(task.unwrap());

    let requests = model.requests.lock().unwrap();
    let messages = &requests.last().unwrap().messages;
    let id = effect_call().id;
    let calls = messages
        .iter()
        .flat_map(|message| match message {
            TranscriptMessage::Assistant { tool_calls, .. } => tool_calls.as_slice(),
            _ => &[],
        })
        .filter(|call| call.id == id)
        .count();
    let answers: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            TranscriptMessage::ToolResult {
                tool_call_id, content, ..
            } if *tool_call_id == id => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(calls, 1, "{messages:#?}");
    assert_eq!(
        answers,
        [trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT],
        "{messages:#?}"
    );
}

/// What observers were told, in order.
#[derive(Default)]
struct Observed(RefCell<Vec<SessionEvent>>);

impl SessionObserver for Observed {
    fn observe(&self, _: &SessionId, _: TurnId, event: SessionEvent) {
        self.0.borrow_mut().push(event);
    }
}

impl Observed {
    fn finished(&self, id: &ToolCallId) -> Vec<(trogonai_harness_types::ToolOutcomeKind, Option<String>)> {
        self.0
            .borrow()
            .iter()
            .filter_map(|event| match event {
                SessionEvent::ToolFinished {
                    call_id,
                    outcome,
                    result,
                } if call_id == id => Some((*outcome, result.clone())),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn cancelling_a_running_effect_tells_observers_its_outcome_is_unknown() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let runtime = production_runtime(Model::new([Some(vec![effect_call()])]), effect.clone());
    {
        let mut state = block_on(runtime.state.lock());
        let cfg = Rc::get_mut(&mut state.cfg).unwrap();
        cfg.tool_registry = trogonai_harness_tooling::Registry::new()
            .with(Arc::new(StopsOnCancel(effect.spec.clone())))
            .unwrap();
    }
    let observed = Rc::new(Observed::default());
    block_on(runtime.observe(observed.clone()));
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    block_on(runtime.cancel("stop"));
    block_on(task);

    assert_eq!(
        observed.finished(&effect_call().id),
        [(
            trogonai_harness_types::ToolOutcomeKind::Unknown,
            Some(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT.to_owned())
        )]
    );
}

#[test]
fn resuming_after_a_restart_tells_observers_the_unresolved_call_is_unknown_before_the_model_runs() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    effect.hold_result.store(true, Ordering::SeqCst);
    let runtime = production_runtime(Model::new([Some(vec![effect_call()])]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    drop(task);
    drop(runtime);

    let restored = production_runtime(Model::new([Some(Vec::new())]), effect);
    let observed = Rc::new(Observed::default());
    block_on(restored.observe(observed.clone()));
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());

    assert_eq!(
        observed.finished(&effect_call().id),
        [(
            trogonai_harness_types::ToolOutcomeKind::Unknown,
            Some(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT.to_owned())
        )]
    );
    let events = observed.0.borrow();
    let finished = events
        .iter()
        .position(|event| matches!(event, SessionEvent::ToolFinished { .. }))
        .unwrap();
    // The restarted client never saw the call, so it is announced first.
    let started = events
        .iter()
        .position(|event| matches!(event, SessionEvent::ToolStarted { call_id, .. } if *call_id == effect_call().id))
        .expect("the unresolved call is announced");
    assert!(started < finished, "{events:#?}");
    let model = events
        .iter()
        .position(|event| matches!(event, SessionEvent::TokenUsage { .. }))
        .unwrap();
    assert!(finished < model, "{events:#?}");
}

#[test]
fn cancelling_an_in_flight_append_stops_admission_and_keeps_prior_inputs() {
    let store = IntentStore::new(false);
    let runtime = tests::runtime();
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    assert_eq!(
        block_on(runtime.follow_up("one", "acknowledged", &[])).disposition,
        Disposition::Accepted
    );
    store.hold_append.store(true, Ordering::SeqCst);
    let mut acceptance = Box::pin(runtime.follow_up("two", "not acknowledged", &[]));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(acceptance.as_mut().poll(&mut context).is_pending());
    drop(acceptance);
    store.hold_append.store(false, Ordering::SeqCst);
    assert_eq!(
        block_on(runtime.follow_up("three", "stopped", &[])).disposition,
        Disposition::Rejected
    );
    let restored = tests::runtime();
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.inputs().len(), 1);
    assert_eq!(restored.result("one").disposition, Disposition::Accepted);
}

#[test]
fn pending_image_bytes_and_retry_fingerprints_survive_restart_and_snapshot() {
    let store = Arc::new(MemoryJournalStore::default());
    let runtime = tests::runtime_with_handler(Rc::new(HoldingHandler));
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let image = PromptImage {
        bytes: b"original bytes".to_vec(),
        media_type: "image/png".to_owned(),
    };
    let (_, task) = block_on(runtime.prompt("one", "describe", std::slice::from_ref(&image)));
    drop(task);
    block_on(runtime.snapshot_journal()).unwrap();
    let restored = tests::runtime();
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    let blocks: serde_json::Value = serde_json::from_str(&state.inputs()[0].input.text).unwrap();
    assert_eq!(
        trogonai_harness_text::base64::decode(blocks[1]["data"].as_str().unwrap()).unwrap(),
        image.bytes
    );
    let (receipt, task) = block_on(restored.prompt("one", "describe", std::slice::from_ref(&image)));
    assert_eq!(receipt.disposition, Disposition::Accepted);
    assert!(task.is_none());
    let changed = PromptImage {
        bytes: b"changed bytes".to_vec(),
        media_type: image.media_type,
    };
    let (receipt, task) = block_on(restored.prompt("one", "describe", &[changed]));
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
}

#[test]
fn acp_steering_retries_preserve_distinct_operation_and_message_ids_after_restart() {
    let store = IntentStore::new(false);
    let runtime = production_runtime(Model::new([None]), Effect::new(store.clone()));
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "continue me", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    let message = Message {
        id: Some(RequestId::Text("acp-guide".to_owned())),
        method: "_libtrogonai/steer".to_owned(),
        params: Some(
            serde_json::json!({"sessionId":runtime.id().as_str(), "operationId":"operation-a", "messageId":"guide", "prompt":"retained guidance"}),
        ),
        ..Message::default()
    };
    block_on(dispatch(
        &mut block_on(runtime.state.lock()),
        &message,
        &runtime.backend,
        &runtime.handler,
    ))
    .unwrap();
    runtime.responses.lock().unwrap().remove("acp-guide").unwrap().unwrap();
    drop(task);
    block_on(runtime.snapshot_journal()).unwrap();
    drop(runtime);
    let restored = production_runtime(Model::new([None]), Effect::new(store.clone()));
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(restored.resume("resume"));
    let mut task = task.unwrap();
    poll_once(&mut task);
    block_on(dispatch(
        &mut block_on(restored.state.lock()),
        &message,
        &restored.backend,
        &restored.handler,
    ))
    .unwrap();
    restored.responses.lock().unwrap().remove("acp-guide").unwrap().unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    assert_eq!(state.inputs().len(), 2);
    assert_eq!(
        state.inputs()[1].input.operation.as_ref().unwrap().as_str(),
        "operation-a"
    );
    assert_eq!(state.inputs()[1].disposition, InputDisposition::Placed);
    let mut conflict = message;
    conflict.params.as_mut().unwrap()["operationId"] = serde_json::json!("operation-b");
    block_on(dispatch(
        &mut block_on(restored.state.lock()),
        &conflict,
        &restored.backend,
        &restored.handler,
    ))
    .unwrap();
    assert!(restored.responses.lock().unwrap().remove("acp-guide").unwrap().is_err());
    drop(task);
}

#[test]
fn provisional_presentation_ids_do_not_prevent_durable_stable_call_results() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let call = effect_call().announced_as(ToolCallId::new("announced-id").unwrap());
    let runtime = production_runtime(Model::new([Some(vec![call]), Some(Vec::new())]), effect.clone());
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    block_on(task.unwrap());
    assert_eq!(
        runtime.result("one").disposition,
        Disposition::Accepted,
        "{:?}",
        runtime.result("one")
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    let state = block_on(runtime.journal_state()).unwrap();
    let step = &state.history()[0].execution().unwrap().tool_steps[0];
    assert_eq!(step.tool_calls[0].id, effect_call().id);
    assert_eq!(step.tool_results[0].call, effect_call().id);
    block_on(runtime.snapshot_journal()).unwrap();
}

#[test]
fn restart_after_the_first_of_two_effects_finishes_answers_it_with_its_real_result() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let (first, second) = (effect_call_named("effect-1"), effect_call_named("effect-2"));
    *effect.hold_call.lock().unwrap() = Some(second.id.clone());
    let runtime = production_runtime(
        Model::new([Some(vec![first.clone(), second.clone()]), None]),
        effect.clone(),
    );
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effects", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    drop(task);
    drop(runtime);

    let model = Model::new([Some(Vec::new())]);
    let restored = production_runtime(model.clone(), effect.clone());
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    let open = state.open_turn().unwrap();
    assert_eq!(open.ambiguous_calls().collect::<Vec<_>>(), [&second]);
    *effect.hold_call.lock().unwrap() = None;
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    assert_eq!(
        restored.result("resume").disposition,
        Disposition::Accepted,
        "{:?}",
        restored.result("resume")
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let messages = format!("{:?}", requests[0].messages);
    assert!(messages.contains("effect kept"), "{messages}");
    assert_eq!(messages.matches("may have executed").count(), 1, "{messages}");
    let state = block_on(restored.journal_state()).unwrap();
    let results = state.history()[0]
        .execution()
        .unwrap()
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_results)
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2);
    let kept = results.iter().find(|result| result.call == first.id).unwrap();
    assert_eq!(kept.status, trogonai_harness_types::PersistedToolStatus::Success);
    assert!(kept.output.contains("effect kept"), "{}", kept.output);
    let ambiguous = results.iter().find(|result| result.call == second.id).unwrap();
    assert!(ambiguous.output.contains("may have executed"));
}

/// Every step asks for `effect-1`, as a server that numbers its calls per response does, and the
/// process dies while the second step's call runs.
fn restored_after_a_reused_id_was_interrupted(
    model: Arc<Model>,
) -> (
    SessionRuntime<trogonai_harness_host::memory::OfflineTransport>,
    Arc<Effect>,
) {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    *effect.hold_call.lock().unwrap() = Some(ToolCallId::new("effect-1-r2").unwrap());
    let reused = || Some(vec![effect_call_named("effect-1")]);
    let runtime = production_runtime(Model::new([reused(), reused()]), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effects", &[]));
    poll_once(&mut task.unwrap());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    drop(runtime);
    *effect.hold_call.lock().unwrap() = None;

    let restored = production_runtime(model, effect.clone());
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let state = block_on(restored.journal_state()).unwrap();
    let ambiguous = state.open_turn().unwrap().ambiguous_calls().collect::<Vec<_>>();
    assert_eq!(ambiguous.len(), 1);
    assert_eq!(ambiguous[0].id.as_str(), "effect-1-r2");
    assert_eq!(ambiguous[0].wire_id().as_str(), "effect-1");
    (restored, effect)
}

/// The ids a request names its calls by, then the ids its results answer.
fn ids_on_the_wire(request: &ProviderRequest) -> (Vec<String>, Vec<String>) {
    let calls = request.messages.iter().flat_map(TranscriptMessage::tool_calls);
    let results = request.messages.iter().filter_map(|message| match message {
        TranscriptMessage::ToolResult { tool_call_id, .. } => Some(tool_call_id.to_string()),
        _ => None,
    });
    (calls.map(|call| call.id.to_string()).collect(), results.collect())
}

#[test]
fn a_reused_call_id_survives_a_restart_and_the_provider_still_sees_its_own() {
    let model = Model::new([Some(vec![effect_call_named("effect-1")]), Some(Vec::new())]);
    let (restored, effect) = restored_after_a_reused_id_was_interrupted(model.clone());
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    assert_eq!(
        restored.result("resume").disposition,
        Disposition::Accepted,
        "{:?}",
        restored.result("resume")
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 3);
    let requests = model.requests.lock().unwrap();
    for (request, steps) in requests.iter().zip([2, 3]) {
        let (calls, results) = ids_on_the_wire(request);
        assert_eq!(calls, vec!["effect-1"; steps]);
        assert_eq!(results, calls);
    }
    let state = block_on(restored.journal_state()).unwrap();
    let recorded = state.history()[0]
        .execution()
        .unwrap()
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_calls)
        .map(|call| call.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(recorded, ["effect-1", "effect-1-r2", "effect-1-r3"]);
    block_on(restored.snapshot_journal()).unwrap();
}

#[test]
fn an_explicit_rerun_of_a_renamed_call_keeps_its_id() {
    let model = Model::new([Some(Vec::new())]);
    let (restored, effect) = restored_after_a_reused_id_was_interrupted(model.clone());
    restored.active.settings_mut().permission_rules = trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
        trogonai_harness_permissions::rule::PermissionRule::new(
            "effect",
            "*",
            trogonai_harness_contracts::PermissionAction::Allow,
        ),
    ]);
    let renamed = ToolCallId::new("effect-1-r2").unwrap();
    let (_, task) = block_on(restored.rerun_tool("rerun", &renamed));
    block_on(task.unwrap());
    assert_eq!(
        restored.result("rerun").disposition,
        Disposition::Accepted,
        "{:?}",
        restored.result("rerun")
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 3);
    let state = block_on(restored.journal_state()).unwrap();
    let steps = &state.history()[0].execution().unwrap().tool_steps;
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1].tool_calls[0].id, renamed);
    assert_eq!(steps[1].tool_results[0].call, renamed);
    assert_eq!(
        ids_on_the_wire(&model.requests.lock().unwrap()[0]),
        (vec!["effect-1".to_owned(); 2], vec!["effect-1".to_owned(); 2])
    );
}

const SMALL_SCREENSHOT: &str = "c2NyZWVuc2hvdC1ieXRlcw==";

fn declare_native_vision(runtime: &SessionRuntime<trogonai_harness_host::memory::OfflineTransport>) {
    let model = runtime.active.settings().model.clone();
    let catalog = trogonai_harness_gateway::catalog_json::parse_catalog(
        &format!(r#"{{"data":[{{"id":"{model}","tags":["tool-use","vision"]}}]}}"#),
        trogonai_harness_gateway::CatalogView::Full,
    )
    .unwrap();
    let state = block_on(runtime.state.lock());
    state.connection.borrow_mut().capability_resolver.adopt(
        catalog,
        runtime.active.settings().provider,
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );
}

fn messages_after_restart_with_screenshot(data: String, native_vision: bool) -> String {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    *effect.image.lock().unwrap() = Some(trogonai_harness_types::ToolImage {
        data,
        mime_type: "image/png".to_owned(),
    });
    let (first, second) = (effect_call_named("effect-1"), effect_call_named("effect-2"));
    *effect.hold_call.lock().unwrap() = Some(second.id.clone());
    let runtime = production_runtime(
        Model::new([Some(vec![first.clone(), second.clone()]), None]),
        effect.clone(),
    );
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effects", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    drop(task);
    drop(runtime);

    let model = Model::new([Some(Vec::new())]);
    let restored = production_runtime(model.clone(), effect.clone());
    if native_vision {
        declare_native_vision(&restored);
    }
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    *effect.hold_call.lock().unwrap() = None;
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());

    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    format!("{:?}", requests[0].messages)
}

#[test]
fn restart_after_a_screenshot_result_answers_the_call_with_the_screenshot_bytes() {
    let messages = messages_after_restart_with_screenshot(SMALL_SCREENSHOT.to_owned(), true);
    assert!(
        messages.contains(SMALL_SCREENSHOT),
        "the recorded screenshot did not reach the model request: {messages}"
    );
    assert!(!messages.contains("Tool images were not sent"), "{messages}");
}

#[test]
fn restart_after_a_screenshot_larger_than_one_event_still_answers_the_call_with_the_screenshot() {
    let data = "A".repeat(3 * 1024 * 1024);
    let messages = messages_after_restart_with_screenshot(data.clone(), true);
    assert!(
        messages.contains(&data),
        "the screenshot bytes did not reach the model request"
    );
    assert!(!messages.contains("too large to keep"), "the screenshot was dropped");
}

#[test]
fn restart_after_a_screenshot_tells_a_model_without_vision_the_image_was_not_sent() {
    let messages = messages_after_restart_with_screenshot(SMALL_SCREENSHOT.to_owned(), false);
    assert!(messages.contains("Tool images were not sent"), "{messages}");
    assert!(!messages.contains(SMALL_SCREENSHOT), "{messages}");
}

#[test]
fn a_live_screenshot_turn_journals_every_event_and_a_later_turn_resumes_with_the_screenshot() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    *effect.image.lock().unwrap() = Some(trogonai_harness_types::ToolImage {
        data: "c2NyZWVuc2hvdC1ieXRlcw==".to_owned(),
        mime_type: "image/png".to_owned(),
    });
    let runtime = production_runtime(
        Model::new([
            Some(vec![effect_call_named("effect-1")]),
            Some(Vec::new()),
            Some(vec![effect_call_named("effect-2"), effect_call_named("effect-3")]),
            None,
        ]),
        effect.clone(),
    );
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (receipt, task) = block_on(runtime.prompt("one", "take a screenshot", &[]));
    assert_ne!(receipt.disposition, Disposition::Rejected);
    block_on(task.unwrap());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    {
        let durable = block_on(Journal::open(store.clone(), journal_id())).unwrap();
        assert!(
            durable.state().open_turn().is_none(),
            "the finished screenshot turn left the journal mid-turn"
        );
    }

    *effect.hold_call.lock().unwrap() = Some(ToolCallId::new("effect-3").unwrap());
    let (receipt, task) = block_on(runtime.prompt("two", "take another", &[]));
    assert_ne!(receipt.disposition, Disposition::Rejected);
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 3);
    drop(task);
    drop(runtime);

    let model = Model::new([Some(Vec::new())]);
    let restored = production_runtime(model.clone(), effect.clone());
    declare_native_vision(&restored);
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    *effect.hold_call.lock().unwrap() = None;
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());

    assert_eq!(effect.calls.load(Ordering::SeqCst), 3);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let messages = format!("{:?}", requests[0].messages);
    assert!(
        messages.contains(SMALL_SCREENSHOT),
        "the screenshot did not reach the resumed request: {messages}"
    );
}

fn hook_events(tap: &crate::fixture::Collected) -> Vec<serde_json::Value> {
    tap.frames()
        .iter()
        .map(|frame| serde_json::from_str::<serde_json::Value>(frame).unwrap())
        .filter(|frame| frame["method"] == crate::wire::HOOK_METHOD)
        .map(|frame| frame["params"].clone())
        .collect()
}

fn opt_in_to_hooks(runtime: &SessionRuntime<trogonai_harness_host::memory::OfflineTransport>) {
    let mut state = block_on(runtime.state.lock());
    let options =
        crate::hooks::HookOptions::from_params(Some(&serde_json::json!({"_meta": {"trogonai": {"hooks": {}}}})))
            .unwrap();
    state.hooks.stage(options);
    state.hooks.commit();
}

#[test]
fn a_permitted_rerun_reports_tool_start_with_the_rerun_flag_and_the_original_call_id() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    effect.hold_result.store(true, Ordering::SeqCst);
    let first_tap = crate::fixture::Collected::default();
    let runtime = production_runtime_tapped(
        Model::new([Some(vec![effect_call()])]),
        effect.clone(),
        first_tap.clone(),
    );
    opt_in_to_hooks(&runtime);
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    drop(task);
    drop(runtime);
    effect.hold_result.store(false, Ordering::SeqCst);
    let tap = crate::fixture::Collected::default();
    let restored = production_runtime_tapped(Model::new([Some(Vec::new())]), effect.clone(), tap.clone());
    opt_in_to_hooks(&restored);
    block_on(restored.attach_journal(store, journal_id())).unwrap();

    let (_, task) = block_on(restored.rerun_tool("rerun", &effect_call().id));
    block_on(task.unwrap());

    let first = hook_events(&first_tap);
    let original = first
        .iter()
        .find(|event| event["type"] == "tool.start")
        .expect("the original start");
    assert!(original.get("rerun").is_none());
    let events = hook_events(&tap);
    let starts: Vec<_> = events.iter().filter(|event| event["type"] == "tool.start").collect();
    assert_eq!(starts.len(), 1, "{events:?}");
    assert_eq!(starts[0]["callId"], "effect-1");
    assert_eq!(starts[0]["rerun"], true);
}

#[test]
fn a_committed_turn_reports_journal_commit_after_the_append() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let tap = crate::fixture::Collected::default();
    let runtime = production_runtime_tapped(
        Model::new([Some(vec![effect_call()]), Some(Vec::new())]),
        effect,
        tap.clone(),
    );
    opt_in_to_hooks(&runtime);
    block_on(runtime.attach_journal(store, journal_id())).unwrap();

    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    block_on(task.unwrap());

    let events = hook_events(&tap);
    let kinds: Vec<_> = events.iter().map(|event| event["type"].as_str().unwrap()).collect();
    let commit = kinds.iter().position(|kind| *kind == "journal.commit");
    let commit = commit.unwrap_or_else(|| panic!("{kinds:?}"));
    assert_eq!(kinds.iter().filter(|kind| **kind == "journal.commit").count(), 1);
    assert!(commit < kinds.iter().rposition(|kind| *kind == "turn.end").unwrap() + 1);
    assert_eq!(events[commit]["turnId"], events[0]["turnId"]);
}

#[test]
fn a_fenced_commit_reports_an_error_instead_of_accepted_work() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    effect.fence_after_effect.store(true, Ordering::SeqCst);
    let tap = crate::fixture::Collected::default();
    let runtime = production_runtime_tapped(
        Model::new([Some(vec![effect_call()]), Some(Vec::new())]),
        effect,
        tap.clone(),
    );
    opt_in_to_hooks(&runtime);
    block_on(runtime.attach_journal(store, journal_id())).unwrap();

    let (_, task) = block_on(runtime.prompt("one", "run effect", &[]));
    block_on(task.unwrap());

    let events = hook_events(&tap);
    let kinds: Vec<_> = events.iter().map(|event| event["type"].as_str().unwrap()).collect();
    assert!(!kinds.contains(&"journal.commit"), "{kinds:?}");
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "error" && event["source"] == "journal.commit"),
        "{kinds:?}"
    );
}

#[test]
fn compact_prompt_replaces_model_context_without_erasing_the_canonical_history() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let model = Model::new((0..4).map(|_| Some(Vec::new())));
    let runtime = production_runtime(model.clone(), effect.clone());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    for (id, text) in [("old", "OLD_CONTEXT_SENTINEL"), ("recent", "RECENT_CONTEXT_SENTINEL")] {
        let (_, task) = block_on(runtime.prompt(id, text, &[]));
        block_on(task.unwrap());
        assert_eq!(runtime.result(id).disposition, Disposition::Accepted);
    }
    {
        runtime
            .active
            .runtime
            .borrow_mut()
            .apply_permission_event(&ConfirmedRuleEvent::Set(SetRule {
                key: RuleKey::new(
                    RuleKind::Command,
                    RuleIdentity::new(b"retained-command".as_slice()).unwrap(),
                ),
                display_identity: DisplayIdentity::new(b"retained-command".as_slice()).unwrap(),
                decision: ConfirmedDecision::Deny,
                expected_generation: None,
            }));
    }
    let original = runtime.active.runtime.borrow().snapshot_history();
    let permissions = runtime.active.runtime.borrow().permissions().clone();
    assert_eq!(permissions.rules().len(), 1);
    let (_, task) = block_on(runtime.prompt("compact", "/compact", &[]));
    block_on(task.unwrap());
    assert_eq!(runtime.result("compact").disposition, Disposition::Accepted);
    let state = runtime.active.runtime.borrow();
    assert!(
        state.context_history_start() > 0,
        "a compaction command must replace actual model context"
    );
    assert_eq!(
        runtime.active.kernel_snapshot().context_history_start,
        state.context_history_start()
    );
    assert!(state.history().starts_with(&original));
    assert!(matches!(
        state.history()[state.context_history_start()],
        trogonai_harness_types::HistoryTurn::CompactedSummary(_)
    ));
    assert_eq!(state.permissions(), &permissions);
    drop(state);
    let calls = model.requests.lock().unwrap().len();
    let (retry, task) = block_on(runtime.prompt("compact", "/compact", &[]));
    assert_eq!(retry.disposition, Disposition::Accepted);
    assert!(task.is_none());
    assert_eq!(model.requests.lock().unwrap().len(), calls);
    let (_, task) = block_on(runtime.prompt("after", "continue", &[]));
    block_on(task.unwrap());
    let requests = model.requests.lock().unwrap();
    let resumed = format!("{:?}", requests.last().unwrap().messages);
    assert!(!resumed.contains("OLD_CONTEXT_SENTINEL"), "{resumed}");
    assert!(resumed.contains("RECENT_CONTEXT_SENTINEL"), "{resumed}");
    assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn compact_prompt_overrides_automatic_retention_for_short_history() {
    let store = IntentStore::new(false);
    let model = Model::new((0..3).map(|_| Some(Vec::new())));
    let runtime = production_runtime(model.clone(), Effect::new(store.clone()));
    {
        let mut state = block_on(runtime.state.lock());
        Rc::get_mut(&mut state.cfg).unwrap().history_strategy =
            trogonai_harness_agent::runtime_config::HistoryStrategy::Summarize {
                reserve: 16_384,
                keep_recent: 20_000,
            };
    }
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    for id in ["old", "recent"] {
        let (_, task) = block_on(runtime.prompt(id, id, &[]));
        block_on(task.unwrap());
    }
    let handles = block_on(runtime.state.lock()).prompt_handles().unwrap();
    assert!(block_on(crate::prompt::context_compaction::summarize(&handles)).is_err());
    assert_eq!(model.requests.lock().unwrap().len(), 2);

    let (_, task) = block_on(runtime.prompt("compact", "/compact", &[]));
    block_on(task.unwrap());
    assert_eq!(runtime.result("compact").disposition, Disposition::Accepted);
    let state = runtime.active.runtime.borrow();
    let visible = &state.history()[state.context_history_start()..];
    assert_eq!(visible.len(), 2);
    assert!(matches!(
        visible[0],
        trogonai_harness_types::HistoryTurn::CompactedSummary(_)
    ));
    assert_eq!(visible[1], state.history()[1]);
}

#[test]
fn compact_open_turn_excludes_the_active_request_and_retained_history() {
    let store = IntentStore::new(false);
    let model = Model::new([Some(Vec::new()), Some(Vec::new()), Some(vec![effect_call()]), None]);
    let runtime = production_runtime(model.clone(), Effect::new(store.clone()));
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    for (id, text) in [("old", "OLD_CONTEXT_SENTINEL"), ("recent", "RECENT_CONTEXT_SENTINEL")] {
        let (_, task) = block_on(runtime.prompt(id, text, &[]));
        block_on(task.unwrap());
    }
    let handles = block_on(runtime.state.lock()).prompt_handles().unwrap();
    let (_, task) = block_on(runtime.prompt("active", "OPEN_TASK_SENTINEL", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(model.requests.lock().unwrap().len(), 4);

    block_on(crate::prompt::context_compaction::summarize_open_turn(&handles)).unwrap();
    let requests = model.requests.lock().unwrap();
    let summary = format!("{:?}", requests.last().unwrap().messages);
    assert!(summary.contains("OLD_CONTEXT_SENTINEL"), "{summary}");
    assert!(!summary.contains("OPEN_TASK_SENTINEL"), "{summary}");
    assert!(!summary.contains("RECENT_CONTEXT_SENTINEL"), "{summary}");
}

#[test]
fn compact_prompt_repeats_the_last_turn_request_so_the_provider_can_read_it_from_cache() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let model = Model::new((0..4).map(|_| Some(Vec::new())));
    let runtime = production_runtime(model.clone(), effect);
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    for (id, text) in [("old", "OLD_CONTEXT_SENTINEL"), ("recent", "RECENT_CONTEXT_SENTINEL")] {
        let (_, task) = block_on(runtime.prompt(id, text, &[]));
        block_on(task.unwrap());
    }
    let turn = model.requests.lock().unwrap().last().unwrap().clone();

    let (_, task) = block_on(runtime.prompt("compact", "/compact", &[]));
    block_on(task.unwrap());

    assert_eq!(runtime.result("compact").disposition, Disposition::Accepted);
    let requests = model.requests.lock().unwrap();
    let summary = requests.last().unwrap();
    assert_eq!(summary.model, turn.model);
    assert_eq!(summary.tools, turn.tools);
    assert_eq!(summary.tool_choice, turn.tool_choice);
    assert_eq!(summary.options.provider, turn.options.provider);
    assert_eq!(summary.messages[..turn.messages.len()], turn.messages[..]);
    let tail = &summary.messages[turn.messages.len()..];
    assert_eq!(tail.len(), 2, "the turn's final reply, then the instruction: {tail:?}");
    assert_eq!(tail[0].content(), Some("done"));
    assert!(
        tail[1]
            .content()
            .unwrap()
            .contains("Context compaction request from the harness")
    );
}

#[test]
fn a_prompt_stops_the_cache_keepalive_and_a_gateway_session_never_starts_one() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    let model = Model::new([Some(Vec::new())]);
    let runtime = production_runtime(model.clone(), effect);
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    block_on(runtime.state.lock())
        .connection
        .borrow_mut()
        .prompt_cache_keepalive = true;
    let idle = ProviderRequest {
        model: ModelId::new("m").unwrap(),
        messages: vec![TranscriptMessage::user("earlier")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: trogonai_harness_contracts::provider::ToolChoice::Auto,
        options: Default::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    };
    let clock = std::sync::Arc::clone(&block_on(runtime.state.lock()).host.clock);
    runtime.active.cache_keepalive.start(
        model.clone(),
        idle,
        clock.elapsed(),
        crate::prompt::cache_keepalive::Schedule::FIVE_MINUTE_CACHE,
        clock,
    );
    assert!(runtime.active.cache_keepalive.is_running());

    let (_, task) = block_on(runtime.prompt("next", "next", &[]));
    block_on(task.unwrap());

    assert_eq!(runtime.result("next").disposition, Disposition::Accepted);
    // The fixture's session is on the gateway, whose cache lifetime is its own.
    assert!(!runtime.active.cache_keepalive.is_running());
    assert_eq!(
        model.requests.lock().unwrap().len(),
        1,
        "only the turn reached the model"
    );
}

#[test]
fn a_compaction_provider_tool_call_is_refused_without_dispatching_an_effect() {
    let store = IntentStore::new(false);
    let effect = Effect::new(store.clone());
    // The call on the cached prefix is refused and compaction falls back to
    // the quoted summary, whose call is refused as well.
    let model = Model::new([
        Some(Vec::new()),
        Some(Vec::new()),
        Some(vec![effect_call()]),
        Some(vec![effect_call()]),
    ]);
    let runtime = production_runtime(model.clone(), effect.clone());
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    for id in ["first", "second"] {
        let (_, task) = block_on(runtime.prompt(id, id, &[]));
        block_on(task.unwrap());
        assert_eq!(runtime.result(id).disposition, Disposition::Accepted);
    }
    let history = runtime.active.runtime.borrow().snapshot_history();
    let (_, task) = block_on(runtime.prompt("compact", "/compact", &[]));
    block_on(task.unwrap());
    assert_eq!(runtime.result("compact").disposition, Disposition::Rejected);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
    assert_eq!(runtime.active.runtime.borrow().history(), history);
    assert_eq!(runtime.active.runtime.borrow().context_history_start(), 0);
    assert_eq!(block_on(runtime.journal_state()).unwrap().history(), history);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        !requests[2].tools.is_empty(),
        "the cached prefix keeps the session's tools"
    );
    assert!(requests[3].tools.is_empty(), "the quoted fallback offers none");
}

#[test]
fn a_prompt_whose_journal_acknowledgement_is_lost_is_unknown_and_not_written_again() {
    let runtime = tests::runtime_with_handler(Rc::new(HoldingHandler));
    let store = Arc::new(MemoryJournalStore::default());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    store.fail_next_append_after_write();
    let (receipt, task) = block_on(runtime.prompt("one", "kept but unconfirmed", &[]));
    assert!(task.is_none());
    assert_eq!(receipt.disposition, Disposition::Unknown, "{receipt:?}");
    let (retry, task) = block_on(runtime.prompt("one", "kept but unconfirmed", &[]));
    assert!(task.is_none());
    assert_eq!(retry.disposition, Disposition::Unknown, "{retry:?}");
    let durable = block_on(Journal::open(store, journal_id())).unwrap();
    assert_eq!(durable.state().inputs().len(), 1);
}

#[test]
fn a_durable_steer_whose_acknowledgement_is_lost_is_unknown() {
    let store = IntentStore::new(false);
    let runtime = production_runtime(Model::new([None]), Effect::new(store.clone()));
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "continue me", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    store.memory.fail_next_append_after_write();
    let receipt = block_on(runtime.steer_durable("guide", "kept but unconfirmed", &[]));
    assert_eq!(receipt.disposition, Disposition::Unknown, "{receipt:?}");
    let retry = block_on(runtime.steer_durable("guide", "kept but unconfirmed", &[]));
    assert_eq!(retry.disposition, Disposition::Unknown, "{retry:?}");
    drop(task);
    let durable = block_on(Journal::open(store, journal_id())).unwrap();
    assert_eq!(
        durable
            .state()
            .inputs()
            .iter()
            .filter(|input| input.input.id.as_str() == "steer/guide")
            .count(),
        1
    );
}

#[test]
fn a_follow_up_the_store_refused_is_rejected_and_one_it_may_have_kept_is_unknown() {
    let fenced = tests::runtime();
    let store = Arc::new(MemoryJournalStore::default());
    block_on(fenced.attach_journal(store.clone(), journal_id())).unwrap();
    store.takeover(&journal_id()).unwrap();
    assert_eq!(
        block_on(fenced.follow_up("refused", "not written", &[])).disposition,
        Disposition::Rejected
    );

    let runtime = tests::runtime();
    let store = Arc::new(MemoryJournalStore::default());
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    store.fail_next_append_after_write();
    assert_eq!(
        block_on(runtime.follow_up("unconfirmed", "kept", &[])).disposition,
        Disposition::Unknown
    );
    assert_eq!(
        block_on(runtime.follow_up("after", "refused before sending", &[])).disposition,
        Disposition::Rejected
    );
}

#[test]
fn a_prompt_over_an_unresolved_call_after_restart_is_refused_naming_the_call() {
    let (restored, effect) = restored_after_an_ambiguous_effect(|_| {});
    let (receipt, task) = block_on(restored.prompt("two", "start something new", &[]));
    assert!(task.is_none());
    assert_eq!(receipt.disposition, Disposition::Rejected, "{receipt:?}");
    let message = receipt.message.unwrap_or_default();
    assert!(message.contains("unresolved tool call `effect-1`"), "{message}");
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
}

fn mcp_call(id: &str, tool: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new(tool).unwrap(),
        arguments.to_owned(),
    )
}

/// A production runtime whose only tools are `broker`'s, selected by name and always permitted.
#[expect(
    clippy::arc_with_non_send_sync,
    reason = "Registry stores Arc tools on the ACP single-threaded dispatcher"
)]
fn brokered_runtime(
    provider: Arc<Model>,
    broker: &Arc<BrokeredEcho>,
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = production_runtime(provider, Effect::new(IntentStore::new(false)));
    {
        let mut state = block_on(runtime.state.lock());
        state.mcp_broker = Some(broker.clone());
        let select = trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(broker.clone());
        Rc::get_mut(&mut state.cfg).unwrap().tool_registry = trogonai_harness_tooling::Registry::new()
            .with(Arc::new(select))
            .unwrap();
    }
    runtime.active.settings_mut().permission_rules = trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
        trogonai_harness_permissions::rule::PermissionRule::new(
            "*",
            "*",
            trogonai_harness_contracts::PermissionAction::Allow,
        ),
    ]);
    runtime
}

/// The process dies while the server runs a call. The resumed model cannot use that call's id
/// again, so its new id must not make the server take the retry for another action. Asking once
/// more after the retry is answered is another action.
#[test]
fn a_call_repeated_under_a_new_id_after_a_restart_keeps_the_interrupted_calls_key_once() {
    let select = |id: &str| mcp_call(id, "mcp_select_tool", &format!(r#"{{"name":"{ECHO}"}}"#));
    let store = IntentStore::new(false);
    let broker = Arc::new(BrokeredEcho::default());
    broker.never_answers.store(true, Ordering::SeqCst);
    let first = Model::new([
        Some(vec![select("select-1")]),
        Some(vec![mcp_call("echo-1", ECHO, r#"{"text":"a","times":1}"#)]),
    ]);
    let runtime = brokered_runtime(first, &broker);
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "echo it", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(broker.idempotency_keys.lock().unwrap().len(), 1);
    drop(task);
    drop(runtime);

    broker.never_answers.store(false, Ordering::SeqCst);
    let model = Model::new([
        Some(vec![select("select-2")]),
        Some(vec![mcp_call("echo-2", ECHO, r#"{"times": 1, "text": "a"}"#)]),
        Some(vec![mcp_call("echo-3", ECHO, r#"{"text":"a","times":1}"#)]),
        Some(Vec::new()),
    ]);
    let restored = brokered_runtime(model.clone(), &broker);
    block_on(restored.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    assert_eq!(
        restored.result("resume").disposition,
        Disposition::Accepted,
        "{:?}",
        restored.result("resume")
    );

    let keys = broker.idempotency_keys.lock().unwrap().clone();
    let [interrupted, repeated, again] = keys.as_slice() else {
        panic!("three calls reach the server: {keys:?}");
    };
    assert!(interrupted.is_some());
    assert_eq!(repeated, interrupted, "the retry is the interrupted call's action");
    assert_ne!(again, interrupted, "a call after the retry is another action");

    let requests = model.requests.lock().unwrap();
    let answer_to = |id: &str| {
        requests
            .last()
            .unwrap()
            .messages
            .iter()
            .find_map(|message| match message {
                TranscriptMessage::ToolResult {
                    tool_call_id, content, ..
                } if tool_call_id.as_str() == id => Some(content.clone()),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(
        answer_to("echo-2"),
        format!("{}echoed", trogonai_harness_tooling::mcp_registry::REPEATED_CALL_NOTE)
    );
    assert_eq!(answer_to("echo-3"), "echoed");
}

const SCRIPT_A: &str = r#"{"text":"a"}"#;
const SCRIPT_B: &str = r#"{"text":"b"}"#;

/// A brokered runtime whose sandbox plays one program: an echo for each of `calls`, in order.
fn scripted_runtime(
    provider: Arc<Model>,
    broker: &Arc<BrokeredEcho>,
    calls: &[&str],
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = brokered_runtime(provider, broker);
    let mut actions: Vec<_> = calls
        .iter()
        .map(|arguments| ScriptedAction::Call(trogonai_harness_host::ToolRequest::new(ECHO, *arguments)))
        .collect();
    actions.push(ScriptedAction::ReturnAnswers);
    {
        let mut state = block_on(runtime.state.lock());
        let host = Rc::get_mut(&mut state.host).unwrap();
        host.platform = host
            .platform
            .clone()
            .with_script_sandbox(Arc::new(ScriptedSandbox::new(actions)));
    }
    runtime
}

/// The keys the server sees when the process dies while a script's second call, `b` after `a`,
/// runs, and the resumed model runs the script again as each of `reruns`, now making `calls`.
fn keys_of_a_script_rerun_after_a_restart(reruns: &[&str], calls: &[&str]) -> Vec<String> {
    keys_of_a_script_rerun_over(&IntentStore::new(false), reruns, calls)
}

fn keys_of_a_script_rerun_over(store: &Arc<IntentStore>, reruns: &[&str], calls: &[&str]) -> Vec<String> {
    let script = |id: &str| mcp_call(id, "run_script", r#"{"code":"return await work()"}"#);
    let broker = Arc::new(BrokeredEcho::default());
    *broker.never_answers_for.lock().unwrap() = Some(SCRIPT_B);
    let first = Model::new([Some(vec![script("script-1")])]);
    let runtime = scripted_runtime(first, &broker, &[SCRIPT_A, SCRIPT_B]);
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run it", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(broker.idempotency_keys.lock().unwrap().len(), 2);
    drop(task);
    drop(runtime);

    *broker.never_answers_for.lock().unwrap() = None;
    store.retired_script_name.store(false, Ordering::SeqCst);
    let answers = reruns.iter().map(|id| Some(vec![script(id)])).chain([Some(Vec::new())]);
    let restored = scripted_runtime(Model::new(answers), &broker, calls);
    block_on(restored.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    let result = restored.result("resume");
    assert_eq!(result.disposition, Disposition::Accepted, "{result:?}");

    let keys = broker.idempotency_keys.lock().unwrap();
    keys.iter()
        .map(|key| key.clone().expect("every call has a key"))
        .collect()
}

/// A tool that says every call changes a file, and counts the ones that did.
struct CountsEdits {
    spec: ToolSpec,
    made: Arc<AtomicUsize>,
}

#[async_trait::async_trait(?Send)]
impl Tool for CountsEdits {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn script_callable(&self) -> bool {
        true
    }
    fn declared_file_change(&self) -> Option<trogonai_harness_contracts::FileChangeKind> {
        Some(trogonai_harness_contracts::FileChangeKind::Edit)
    }
    async fn call(&self, _: serde_json::Value, _: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.made.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::text("edited").touching("/w/notes.txt"))
    }
}

/// A scripted runtime whose program edits a file and then makes an echo call.
fn editing_runtime(
    provider: Arc<Model>,
    broker: &Arc<BrokeredEcho>,
    made: &Arc<AtomicUsize>,
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = brokered_runtime(provider, broker);
    let edit = trogonai_harness_host::ToolRequest::new("tools.edit_notes", r#"{"path":"notes.txt"}"#);
    let echo = trogonai_harness_host::ToolRequest::new(ECHO, SCRIPT_B);
    let actions = vec![
        ScriptedAction::Call(edit),
        ScriptedAction::Call(echo),
        ScriptedAction::ReturnAnswers,
    ];
    {
        let mut state = block_on(runtime.state.lock());
        Rc::get_mut(&mut state.cfg)
            .unwrap()
            .tool_registry
            .register(Arc::new(CountsEdits {
                spec: ToolSpec {
                    name: ToolName::new("edit_notes").unwrap(),
                    description: "Edits the notes".to_owned(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    risk: ToolRisk::Reversible,
                    permission_target: PermissionTarget::ToolName,
                    permission_category: None,
                },
                made: made.clone(),
            }))
            .unwrap();
        let host = Rc::get_mut(&mut state.host).unwrap();
        host.platform = host
            .platform
            .clone()
            .with_script_sandbox(Arc::new(ScriptedSandbox::new(actions)));
    }
    runtime
}

/// The process dies after a script edited a file. The same script under a new id does not make the
/// edit again, and says it was made.
#[test]
fn a_script_interrupted_after_an_edit_never_makes_it_again() {
    let script = |id: &str| Some(vec![mcp_call(id, "run_script", r#"{"code":"return await work()"}"#)]);
    let store = IntentStore::new(false);
    let broker = Arc::new(BrokeredEcho::default());
    let made = Arc::new(AtomicUsize::new(0));
    *broker.never_answers_for.lock().unwrap() = Some(SCRIPT_B);
    let runtime = editing_runtime(Model::new([script("script-1")]), &broker, &made);
    block_on(runtime.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run it", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(made.load(Ordering::SeqCst), 1, "the edit was made");
    assert_eq!(broker.idempotency_keys.lock().unwrap().len(), 1);
    drop(task);
    drop(runtime);

    *broker.never_answers_for.lock().unwrap() = None;
    let model = Model::new([script("script-2"), Some(Vec::new())]);
    let restored = editing_runtime(model.clone(), &broker, &made);
    block_on(restored.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(restored.resume("resume"));
    block_on(task.unwrap());
    let result = restored.result("resume");
    assert_eq!(result.disposition, Disposition::Accepted, "{result:?}");

    assert_eq!(made.load(Ordering::SeqCst), 1, "the edit is not made again");
    assert_eq!(
        broker.idempotency_keys.lock().unwrap().len(),
        1,
        "nor anything after it"
    );
    let requests = model.requests.lock().unwrap();
    let told = requests
        .last()
        .unwrap()
        .messages
        .iter()
        .find_map(|message| match message {
            TranscriptMessage::ToolResult {
                tool_call_id, content, ..
            } if tool_call_id.as_str() == "script-2" => Some(content.clone()),
            _ => None,
        })
        .expect("the script is answered");
    assert!(told.starts_with("This script was not run."), "{told}");
    assert!(
        told.contains("- edited notes.txt (by the run that was interrupted)"),
        "{told}"
    );
}

/// A journal that cannot take the start of a change keeps the change from being made.
#[test]
fn an_edit_the_journal_cannot_record_is_not_made() {
    let store = IntentStore::new(false);
    *store.fail_type.lock().unwrap() = Some("script_change_started");
    let broker = Arc::new(BrokeredEcho::default());
    let made = Arc::new(AtomicUsize::new(0));
    let model = Model::new([
        Some(vec![mcp_call(
            "script-1",
            "run_script",
            r#"{"code":"return await work()"}"#,
        )]),
        Some(Vec::new()),
    ]);
    let runtime = editing_runtime(model, &broker, &made);
    block_on(runtime.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(runtime.prompt("one", "run it", &[]));
    block_on(task.unwrap());
    assert_eq!(made.load(Ordering::SeqCst), 0);
}

/// The process dies during a script's MCP call. The resumed model runs the same script under a
/// new call id, so the server must see each call it already got as the same action, once.
#[test]
fn a_script_rerun_under_a_new_id_after_a_restart_keeps_the_interrupted_scripts_keys_once() {
    let keys = keys_of_a_script_rerun_after_a_restart(&["script-2", "script-3"], &[SCRIPT_A, SCRIPT_B]);
    let [a, b, rerun_a, rerun_b, again_a, again_b] = keys.as_slice() else {
        panic!("three runs of two calls reach the server: {keys:?}");
    };
    assert_ne!(a, b);
    assert_eq!(
        [rerun_a, rerun_b],
        [a, b],
        "the rerun asks for the interrupted script's actions"
    );
    assert!(
        ![a, b].contains(&again_a) && ![a, b].contains(&again_b),
        "a script run after the rerun is another action: {keys:?}"
    );
}

/// The journal of a session interrupted before the tool was renamed names the script
/// `mcp_run_script`. It still loads, and the rerun, which can only call `run_script`, is still
/// the interrupted script's.
#[test]
fn a_script_interrupted_under_the_retired_name_is_rerun_under_the_new_one_with_its_keys() {
    let store = IntentStore::new(false);
    store.retired_script_name.store(true, Ordering::SeqCst);
    let keys = keys_of_a_script_rerun_over(&store, &["script-2"], &[SCRIPT_A, SCRIPT_B]);
    let [a, b, rerun_a, rerun_b] = keys.as_slice() else {
        panic!("two runs of two calls reach the server: {keys:?}");
    };
    assert_eq!([rerun_a, rerun_b], [a, b]);
}

/// A rerun that takes another branch must not send a key the server saw for another action.
#[test]
fn a_script_rerun_that_branches_differently_gets_fresh_keys_from_there_on() {
    let keys = keys_of_a_script_rerun_after_a_restart(&["script-2"], &[SCRIPT_A, r#"{"text":"x"}"#, SCRIPT_B]);
    let [a, b, rerun_a, rerun_x, rerun_b] = keys.as_slice() else {
        panic!("a run of two calls and one of three reach the server: {keys:?}");
    };
    assert_eq!(rerun_a, a, "the calls before the branch are the interrupted script's");
    assert!(![a, b].contains(&rerun_x), "{keys:?}");
    assert!(![a, b, rerun_x].contains(&rerun_b), "{keys:?}");
}

/// A sandbox whose program passes the time it reads to one echo call.
struct TimedSandbox;

#[async_trait::async_trait]
impl trogonai_harness_host::ScriptSandbox for TimedSandbox {
    async fn start(
        &self,
        program: &str,
        limits: trogonai_harness_host::ScriptLimits,
        inputs: trogonai_harness_host::ScriptInputs,
        cancel: trogonai_harness_host::CancelToken,
    ) -> Result<trogonai_harness_host::ScriptStep, trogonai_harness_host::ScriptStartError> {
        let at = inputs.started_at().duration_since(std::time::UNIX_EPOCH).unwrap();
        let arguments = format!(r#"{{"at":{}}}"#, at.as_millis());
        ScriptedSandbox::new(vec![
            ScriptedAction::Call(trogonai_harness_host::ToolRequest::new(ECHO, arguments)),
            ScriptedAction::ReturnAnswers,
        ])
        .start(program, limits, inputs, cancel)
        .await
    }
}

/// A brokered runtime that runs [`TimedSandbox`] programs on a host whose clock reads `now`.
fn timed_runtime(
    provider: Arc<Model>,
    broker: &Arc<BrokeredEcho>,
    now: std::time::Duration,
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = brokered_runtime(provider, broker);
    let clock = trogonai_harness_host::memory::FixedClock::new();
    clock.advance(now);
    {
        let mut state = block_on(runtime.state.lock());
        let host = Rc::get_mut(&mut state.host).unwrap();
        host.platform = trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::SANDBOXED,
            Arc::new(clock),
            host.files.clone(),
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(trogonai_harness_host::NoSecretStore),
            Arc::new(trogonai_harness_host::NoUrlOpener),
        )
        .build()
        .with_script_sandbox(Arc::new(TimedSandbox));
    }
    runtime
}

/// The process dies twice during a script's MCP call whose arguments hold the time. Each resumed
/// model runs the script again under a new call id, later, and the server must still see one
/// action. A script run once the rerun is answered reads the new time.
#[test]
fn a_script_rerun_under_a_new_id_reads_the_interrupted_scripts_start_time_once() {
    let script = |id: &str| Some(vec![mcp_call(id, "run_script", r#"{"code":"return await work()"}"#)]);
    let minutes = |count: u64| std::time::Duration::from_secs(60 * count);
    let store = IntentStore::new(false);
    let broker = Arc::new(BrokeredEcho::default());
    broker.never_answers.store(true, Ordering::SeqCst);
    let first = timed_runtime(Model::new([script("script-1")]), &broker, minutes(1));
    block_on(first.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(first.prompt("one", "run it", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    drop(task);
    drop(first);

    let second = timed_runtime(Model::new([script("script-2")]), &broker, minutes(2));
    block_on(second.attach_journal(store.clone(), journal_id())).unwrap();
    let (_, task) = block_on(second.resume("resume-1"));
    let mut task = task.unwrap();
    poll_once(&mut task);
    drop(task);
    drop(second);

    broker.never_answers.store(false, Ordering::SeqCst);
    let model = Model::new([script("script-3"), script("script-4"), Some(Vec::new())]);
    let third = timed_runtime(model, &broker, minutes(3));
    block_on(third.attach_journal(store, journal_id())).unwrap();
    let (_, task) = block_on(third.resume("resume-2"));
    block_on(task.unwrap());
    let result = third.result("resume-2");
    assert_eq!(result.disposition, Disposition::Accepted, "{result:?}");

    let asked = broker.arguments.lock().unwrap().clone();
    assert_eq!(
        asked,
        [
            r#"{"at":60000}"#,
            r#"{"at":60000}"#,
            r#"{"at":60000}"#,
            r#"{"at":180000}"#
        ]
    );
    let keys = broker.idempotency_keys.lock().unwrap().clone();
    let [interrupted, rerun, rerun_again, another] = keys.as_slice() else {
        panic!("four runs of one call reach the server: {keys:?}");
    };
    assert!(interrupted.is_some());
    assert_eq!(
        [rerun, rerun_again],
        [interrupted, interrupted],
        "each rerun asks for the interrupted script's action"
    );
    assert_ne!(another, interrupted, "a script run after the rerun is another action");
}
