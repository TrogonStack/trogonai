//! Unit tests for the `ask::subagent_executor` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_agent::runtime_deps::ToolExecutor;
use trogonai_harness_agent::tool_contracts::ToolExecutionRequest;
use trogonai_harness_host::memory::{OfflineTransport, RequestGate};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolLifecycleId, ToolName, TurnId};

use crate::ask::run::{AskContext, ProcessQueuedPromptError, ProcessQueuedPromptFn};
use crate::ask::subagent_provider::AskSubagentProvider;
use crate::ask::subagent_registry::register_native_subagent_tool;
use crate::ask::test_fixtures::{
    ScriptedAskConfigDeps, SharedScriptedTransport, TestAskConfigDeps, test_prompt_run_deps_scripted,
    test_prompt_run_deps_with_process, test_save_under_memory_home,
};
use futures_executor::block_on;
use trogonai_harness_agent::tool_contracts::ToolExecutionStatus;
use trogonai_harness_host::memory::{MemoryFileSystem, ScriptedReply, ScriptedTransport};

fn inspect_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"inspect":{"id":"00000000-0000-4000-8000-000000000099","sections":["status"]}}}"#.into(),
    )
}

fn with_executor_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    with_executor_context_drawing(None, body)
}

fn with_executor_context_drawing<Body, Out>(
    entropy: Option<Arc<dyn trogonai_harness_host::entropy::Entropy>>,
    body: Body,
) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    test_save_under_memory_home(&mut deps);
    if let Some(entropy) = entropy {
        deps.entropy = entropy;
    }
    let provider = AskSubagentProvider::<OfflineTransport>::new();
    register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    futures_executor::block_on(ctx.initialize_session_stores()).expect("session stores open");
    body(&mut ctx)
}

fn subagent_request<'a>(
    call: ToolCall,
    session_grants: &'a SessionGrants,
    lifecycle_id: Option<ToolLifecycleId>,
) -> ToolExecutionRequest<'a> {
    let mut request = ToolExecutionRequest::new(call, ToolExecutionAuthority::Ordinary, session_grants, &[], 8192);
    request.lifecycle_id = lifecycle_id;
    request
}

#[test]
fn executor_clears_invocation_after_a_subagent_tool_error() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = inspect_tool_call("call-exec-1");
        let call_id = call.id.clone();
        let request = subagent_request(call, &session_grants, None);
        let _ = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(provider.take_completion(&call_id).is_none());
    });
}

#[test]
fn executor_finishes_inspect_without_host_unavailable() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = inspect_tool_call("call-exec-2");
        let lifecycle_id =
            ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("call-exec-2").expect("a tool call id"));
        let request = subagent_request(call, &session_grants, Some(lifecycle_id));
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "inspect calls return a tool result");
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_synthesizes_a_lifecycle_id_for_subagent_calls() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = inspect_tool_call("call-exec-3");
        let call_id = call.id.clone();
        let request = subagent_request(call, &session_grants, None);
        let _ = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(provider.take_completion(&call_id).is_none());
    });
}

fn create_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"create":{"name":"reviewer","mode":"one_off","prompt":"review auth"}}}"#.into(),
    )
}

fn lifecycle_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"lifecycle":{"id":"00000000-0000-4000-8000-000000000099","action":"cancel"}}}"#.into(),
    )
}

#[test]
fn executor_create_command_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = create_tool_call("call-exec-create");
        let request = subagent_request(call, &session_grants, None);
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "create calls return a tool result");
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_lifecycle_cancel_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = lifecycle_tool_call("call-exec-lifecycle");
        let request = subagent_request(call, &session_grants, None);
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "lifecycle calls return a tool result");
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

fn message_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"message":{"send":{"id":"00000000-0000-4000-8000-000000000099","content":"hello"}}}}"#.into(),
    )
}

fn configure_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"configure":{"id":"00000000-0000-4000-8000-000000000099","model":"openai/gpt-5"}}}"#.into(),
    )
}

fn lifecycle_resume_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"lifecycle":{"id":"00000000-0000-4000-8000-000000000099","action":"resume"}}}"#.into(),
    )
}

fn run_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"review the diff"}"#.into(),
    )
}

#[test]
fn executor_message_send_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = message_tool_call("call-exec-message");
        let request = subagent_request(call, &session_grants, None);
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "message calls return a tool result");
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_configure_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = configure_tool_call("call-exec-configure");
        let request = subagent_request(call, &session_grants, None);
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "configure calls return a tool result");
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_lifecycle_resume_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = lifecycle_resume_tool_call("call-exec-resume");
        let request = subagent_request(call, &session_grants, None);
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "resume calls return a tool result");
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_run_action_with_lifecycle_id_finishes() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = run_tool_call("call-exec-run");
        let call_id = call.id.clone();
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        let request = subagent_request(call, &session_grants, Some(lifecycle_id));
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        assert!(result.is_ok(), "legacy run calls return a tool result");
        let _ = provider.take_completion(&call_id);
    });
}

#[test]
fn executor_inspect_missing_child_is_not_host_unavailable() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let session_grants = SessionGrants::new();
        let call = inspect_tool_call("call-exec-missing");
        let request = subagent_request(call, &session_grants, None);
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx, request,
        ));
        let body = result.expect("a tool result").model_output;
        assert!(!body.contains("host_unavailable"), "{body}");
    });
}

fn lifecycle_close_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"lifecycle":{"id":"00000000-0000-4000-8000-000000000099","action":"close"}}}"#.into(),
    )
}

fn lifecycle_reopen_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"lifecycle":{"id":"00000000-0000-4000-8000-000000000099","action":"reopen"}}}"#.into(),
    )
}

fn relationship_detach_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"relationship":{"action":"detach","id":"00000000-0000-4000-8000-000000000099"}}}"#.into(),
    )
}

fn milestone_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"message":{"milestone":{"name":"auth reviewed"}}}}"#.into(),
    )
}

fn persistent_create_tool_call(call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"command":{"create":{"name":"reviewer","mode":"persistent","prompt":"stay ready"}}}"#.into(),
    )
}

#[test]
fn executor_lifecycle_close_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx,
            subagent_request(
                lifecycle_close_tool_call("call-exec-close"),
                &SessionGrants::new(),
                None,
            ),
        ));
        assert!(result.is_ok());
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_lifecycle_reopen_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx,
            subagent_request(
                lifecycle_reopen_tool_call("call-exec-reopen"),
                &SessionGrants::new(),
                None,
            ),
        ));
        assert!(result.is_ok());
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_relationship_detach_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx,
            subagent_request(
                relationship_detach_tool_call("call-exec-detach"),
                &SessionGrants::new(),
                None,
            ),
        ));
        assert!(result.is_ok());
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_milestone_message_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx,
            subagent_request(milestone_tool_call("call-exec-milestone"), &SessionGrants::new(), None),
        ));
        assert!(result.is_ok());
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_persistent_create_reaches_the_host() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let result = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx,
            subagent_request(
                persistent_create_tool_call("call-exec-persistent"),
                &SessionGrants::new(),
                None,
            ),
        ));
        assert!(result.is_ok());
        assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    });
}

#[test]
fn executor_lifecycle_cancel_clears_invocation_without_completion() {
    with_executor_context(|ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let call_id = ToolCallId::new("call-exec-cancel").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        let call = lifecycle_tool_call("call-exec-cancel");
        let _ = block_on(<AskContext<'_, OfflineTransport> as ToolExecutor>::execute(
            ctx,
            subagent_request(call, &SessionGrants::new(), Some(lifecycle_id)),
        ));
        assert!(provider.take_completion(&call_id).is_none());
    });
}

fn named_create_call(call_id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        format!(r#"{{"command":{{"create":{{"name":"{name}","mode":"one_off","prompt":"review {name}"}}}}}}"#),
    )
}

#[derive(Default)]
struct SiblingGate {
    open: std::cell::Cell<bool>,
    waiting: std::cell::RefCell<Option<std::task::Waker>>,
}

impl SiblingGate {
    pub fn open(&self) {
        self.open.set(true);
        if let Some(waker) = self.waiting.borrow_mut().take() {
            waker.wake();
        }
    }

    async fn wait(&self) {
        std::future::poll_fn(|context| {
            if self.open.get() {
                std::task::Poll::Ready(())
            } else {
                *self.waiting.borrow_mut() = Some(context.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await;
    }
}

struct SlowFirstChild<'a> {
    inner: trogonai_harness_agent::parallel_execution::ParallelGroupRunner<'a>,
    slow: ToolCallId,
    gate: &'a SiblingGate,
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_agent::parallel_execution::ParallelToolRunner for SlowFirstChild<'_> {
    async fn execute(
        &self,
        call: &ToolCall,
        index: usize,
    ) -> Result<
        trogonai_harness_agent::tool_contracts::ToolExecutionResult,
        trogonai_harness_agent::parallel_execution::ToolRunError,
    > {
        if call.id == self.slow {
            self.gate.wait().await;
        }
        self.inner.execute(call, index).await
    }

    fn format_error(
        &self,
        tool_name: &ToolName,
        error: &trogonai_harness_agent::parallel_execution::ToolRunError,
    ) -> String {
        self.inner.format_error(tool_name, error)
    }
}

struct Observed<'a> {
    gate: &'a SiblingGate,
    answers: std::cell::RefCell<Vec<(String, bool)>>,
}

impl trogonai_harness_agent::parallel_execution::ParallelAttemptObserver for Observed<'_> {
    fn observe(
        &self,
        call: &ToolCall,
        attempt: &trogonai_harness_agent::parallel_execution::ParallelToolAttempt,
        _index: usize,
    ) {
        let completed = attempt
            .completed()
            .is_some_and(|result| result.execution.subagent_completion.is_some());
        self.answers.borrow_mut().push((call.id.as_str().to_owned(), completed));
        self.gate.open();
    }
}

#[test]
fn a_fast_child_is_answered_with_its_own_completion_before_its_slower_sibling_runs() {
    let entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    with_executor_context_drawing(Some(entropy), |ctx| {
        let provider = ctx.deps.subagent_provider.as_ref().expect("a subagent provider");
        provider.bind_turn();
        let calls = [
            named_create_call("call-slow", "storage-auditor"),
            named_create_call("call-fast", "auth-inspector"),
        ];
        let session_grants = SessionGrants::new();
        let gate = SiblingGate::default();
        let runner = SlowFirstChild {
            inner: trogonai_harness_agent::parallel_execution::ParallelGroupRunner {
                executor: &*ctx,
                turn: TurnId::new(1),
                root_user_intent_context: "",
                current_turn_messages: &[],
                session_grants: &session_grants,
                advertised_dynamic_tool_names: &[],
                advertised_mcp_bindings: &[],
                max_tool_result_bytes: 8192,
                classification_complete: &[],
                telemetry: None,
            },
            slow: calls[0].id.clone(),
            gate: &gate,
        };
        let observed = Observed {
            gate: &gate,
            answers: std::cell::RefCell::default(),
        };

        let run = futures_executor::block_on(
            trogonai_harness_agent::parallel_execution::run_parallel_read_only_calls(
                &calls,
                &runner,
                None,
                Some(&observed),
            ),
        );

        assert_eq!(
            *observed.answers.borrow(),
            vec![("call-fast".to_owned(), true), ("call-slow".to_owned(), true),],
            "the fast child is answered, carrying the status its own host run published, \
                 while its slower sibling is still waiting"
        );
        let ids: Vec<&str> = run
            .attempts()
            .iter()
            .map(|attempt| attempt.completed().expect("neither child was stopped").call_id.as_str())
            .collect();
        assert_eq!(ids, ["call-slow", "call-fast"], "results stay in call order");
        for call in &calls {
            assert!(
                provider.take_completion(&call.id).is_none(),
                "each call's binding is released once its own result is taken"
            );
        }
    });
}

const CHILD_DONE_TURN: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);

fn child_turns(count: usize) -> trogonai_harness_host::memory::ScriptedTransport {
    (0..count).fold(trogonai_harness_host::memory::ScriptedTransport::new(), |script, _| {
        script.answering(trogonai_harness_host::memory::ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes()))
    })
}

fn with_gated_executor_context<Body, Out>(
    script: trogonai_harness_host::memory::ScriptedTransport,
    gate: &Arc<RequestGate>,
    body: Body,
) -> Out
where
    Body: FnOnce(&mut AskContext<'_, SharedScriptedTransport>, &SharedScriptedTransport) -> Out,
{
    let transport = SharedScriptedTransport::new(script).held_by(Arc::clone(gate));
    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_scripted(transport.clone(), process);
    test_save_under_memory_home(&mut deps);
    deps.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    let provider = AskSubagentProvider::<SharedScriptedTransport>::new();
    register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    ctx.api_key = "rust-fixture-key".to_owned();
    futures_executor::block_on(ctx.initialize_session_stores()).expect("session stores open");
    body(&mut ctx, &transport)
}

fn sent_prompts(transport: &SharedScriptedTransport, name: &str) -> usize {
    let marker = format!("review {name}");
    transport
        .sent()
        .iter()
        .filter(|request| {
            request
                .body
                .as_ref()
                .is_some_and(|body| String::from_utf8_lossy(body).contains(&marker))
        })
        .count()
}

/// One call's answer as the group hands it on, with how many gated child
/// requests were still parked inside the host at that moment.
#[derive(Debug, PartialEq, Eq)]
struct Settlement {
    call: String,
    parked_requests: usize,
    error_code: Option<String>,
    carries_completion: bool,
}

impl Settlement {
    pub fn new(call: &str, parked_requests: usize, error_code: Option<&str>, carries_completion: bool) -> Self {
        Self {
            call: call.to_owned(),
            parked_requests,
            error_code: error_code.map(str::to_owned),
            carries_completion,
        }
    }
}

struct HostGateObserver<'a> {
    gate: &'a RequestGate,
    on_fast: Box<dyn Fn() + 'a>,
    settled: std::cell::RefCell<Vec<Settlement>>,
}

impl<'a> HostGateObserver<'a> {
    pub fn new(gate: &'a RequestGate, on_fast: impl Fn() + 'a) -> Self {
        Self {
            gate,
            on_fast: Box::new(on_fast),
            settled: std::cell::RefCell::default(),
        }
    }
}

impl trogonai_harness_agent::parallel_execution::ParallelAttemptObserver for HostGateObserver<'_> {
    fn observe(
        &self,
        call: &ToolCall,
        attempt: &trogonai_harness_agent::parallel_execution::ParallelToolAttempt,
        _index: usize,
    ) {
        let execution = &attempt.completed().expect("the call settled with a result").execution;
        let output: serde_json::Value = serde_json::from_str(&execution.model_output).expect("a JSON tool result");
        self.settled.borrow_mut().push(Settlement::new(
            call.id.as_str(),
            self.gate.held(),
            output["error_code"].as_str(),
            execution.subagent_completion.is_some(),
        ));
        if call.id.as_str() == "call-fast" {
            (self.on_fast)();
        }
    }
}

fn group_runner<'a>(
    ctx: &'a AskContext<'_, SharedScriptedTransport>,
    session_grants: &'a SessionGrants,
) -> trogonai_harness_agent::parallel_execution::ParallelGroupRunner<'a> {
    trogonai_harness_agent::parallel_execution::ParallelGroupRunner {
        executor: ctx,
        turn: TurnId::new(1),
        root_user_intent_context: "",
        current_turn_messages: &[],
        session_grants,
        advertised_dynamic_tool_names: &[],
        advertised_mcp_bindings: &[],
        max_tool_result_bytes: 8192,
        classification_complete: &[],
        telemetry: None,
    }
}

fn settled_ids(run: &trogonai_harness_agent::parallel_execution::ParallelRun) -> Vec<String> {
    run.attempts()
        .iter()
        .map(|attempt| {
            attempt
                .completed()
                .expect("neither call was stopped")
                .call_id
                .as_str()
                .to_owned()
        })
        .collect()
}

#[test]
fn a_fast_child_is_answered_while_its_sibling_is_still_parked_inside_the_host() {
    let gate = RequestGate::holding("review storage-auditor");
    with_gated_executor_context(child_turns(2), &gate, |ctx, transport| {
        let provider = ctx.deps.subagent_provider.clone().expect("a subagent provider");
        provider.bind_turn();
        let calls = [
            named_create_call("call-slow", "storage-auditor"),
            named_create_call("call-fast", "auth-inspector"),
        ];
        let session_grants = SessionGrants::new();
        let runner = group_runner(ctx, &session_grants);
        let observer = HostGateObserver::new(&gate, || gate.open());

        let run = futures_executor::block_on(
            trogonai_harness_agent::parallel_execution::run_parallel_read_only_calls(
                &calls,
                &runner,
                None,
                Some(&observer),
            ),
        );

        assert_eq!(
            *observer.settled.borrow(),
            vec![
                Settlement::new("call-fast", 1, None, true),
                Settlement::new("call-slow", 0, None, true),
            ],
            "the fast child settles while the slow child's model request is parked inside \
                 the host, and each call settles exactly once"
        );
        assert_eq!(sent_prompts(transport, "storage-auditor"), 1);
        assert_eq!(sent_prompts(transport, "auth-inspector"), 1);
        assert_eq!(
            settled_ids(&run),
            ["call-slow", "call-fast"],
            "results stay in call order"
        );
        for call in &calls {
            assert!(provider.take_completion(&call.id).is_none());
        }
    });
}

#[test]
fn cancelling_mid_group_settles_the_parked_child_once_and_only_after_it_stops() {
    let gate = RequestGate::holding("review storage-auditor");
    with_gated_executor_context(child_turns(1), &gate, |ctx, transport| {
        let provider = ctx.deps.subagent_provider.clone().expect("a subagent provider");
        provider.bind_turn();
        let cancel = ctx.cancel.clone();
        let calls = [
            named_create_call("call-slow", "storage-auditor"),
            named_create_call("call-fast", "auth-inspector"),
        ];
        let session_grants = SessionGrants::new();
        let runner = group_runner(ctx, &session_grants);
        let observer = HostGateObserver::new(&gate, || cancel.cancel());

        let run = futures_executor::block_on(
            trogonai_harness_agent::parallel_execution::run_parallel_read_only_calls(
                &calls,
                &runner,
                Some(&cancel),
                Some(&observer),
            ),
        );

        assert_eq!(
            *observer.settled.borrow(),
            vec![
                Settlement::new("call-fast", 1, None, true),
                Settlement::new("call-slow", 0, Some("child_cancelled"), true),
            ],
            "cancel is raised while the slow child is parked inside the host, and that call \
                 settles once, as cancelled, only after its child's request is gone"
        );
        assert_eq!(
            sent_prompts(transport, "storage-auditor"),
            0,
            "the parked request never reached the model"
        );
        assert_eq!(
            settled_ids(&run),
            ["call-slow", "call-fast"],
            "results stay in call order"
        );
        for call in &calls {
            assert!(provider.take_completion(&call.id).is_none());
        }
    });
}

#[test]
fn child_failure_and_step_exhaustion_reach_the_parent_as_failed_tool_results() {
    let unfinished_tool_turn = concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"t-read\",",
        "\"toolName\":\"grep_files\",\"input\":{\"pattern\":\"needle\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    for (reply, expected) in [
        (
            ScriptedReply::new(400).body(br#"{"error":{"message":"invalid request"}}"#),
            ToolExecutionStatus::Failure,
        ),
        (
            ScriptedReply::new(200).body(unfinished_tool_turn.as_bytes()),
            ToolExecutionStatus::Failure,
        ),
        (
            ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes()),
            ToolExecutionStatus::Success,
        ),
    ] {
        let gate = RequestGate::holding("an unrelated request");
        with_gated_executor_context(ScriptedTransport::new().answering(reply), &gate, |ctx, transport| {
            ctx.agent_step_limit = trogonai_harness_config::MaxAgentSteps::from_count(1);
            ctx.deps.host = trogonai_harness_host::Host::builder(
                trogonai_harness_host::Capabilities::current(),
                Arc::clone(&ctx.clock) as Arc<dyn trogonai_harness_host::Clock>,
                Arc::new(MemoryFileSystem::new().with_file("/w/input.txt", "needle"))
                    as Arc<dyn trogonai_harness_host::fs::FileSystem>,
                Arc::new(OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
                Arc::new(trogonai_harness_host::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
                Arc::new(trogonai_harness_host::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
            )
            .build();
            let provider = ctx.deps.subagent_provider.as_ref().expect("the registered provider");
            provider.bind_turn();
            let call = named_create_call("child-result", "acceptance-review");
            let call_id = call.id.clone();
            let grants = SessionGrants::new();
            let execution =
                futures_executor::block_on(<AskContext<'_, SharedScriptedTransport> as ToolExecutor>::execute(
                    ctx,
                    subagent_request(
                        call,
                        &grants,
                        Some(ToolLifecycleId::new(TurnId::new(1), call_id.clone())),
                    ),
                ))
                .expect("a settled parent tool result");
            let body: serde_json::Value =
                serde_json::from_str(&execution.model_output).expect("the managed child result");
            assert_eq!(execution.status, expected, "{body}");
            assert_eq!(body["ok"], expected == ToolExecutionStatus::Success);
            if expected == ToolExecutionStatus::Failure {
                assert_eq!(body["error_code"], "child_failed");
            } else {
                assert!(body["result"].as_str().expect("child answer").contains("done"));
            }
            assert_eq!(transport.sent().len(), 1);
            assert!(provider.take_completion(&call_id).is_none());
        });
    }
}
