use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    AttentionRequiredHandler, HandlerError, HandlerName, Hook, PostTurnEndHandler, PreToolUseHandler, StopHandler,
};
use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::HookRuntime;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

struct Scripted<A> {
    name: HandlerName,
    answer: Mutex<Option<Result<A, HandlerError>>>,
    seen: Mutex<Vec<Invocation>>,
    cancel_on_entry: Option<CancelToken>,
}

impl<A> Scripted<A> {
    fn answering(answer: Result<A, HandlerError>) -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("scripted").expect("a usable handler name"),
            answer: Mutex::new(Some(answer)),
            seen: Mutex::new(Vec::new()),
            cancel_on_entry: None,
        })
    }

    fn cancelling(answer: Result<A, HandlerError>, cancel: &CancelToken) -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("scripted").expect("a usable handler name"),
            answer: Mutex::new(Some(answer)),
            seen: Mutex::new(Vec::new()),
            cancel_on_entry: Some(cancel.clone()),
        })
    }

    fn firings(&self) -> Vec<Invocation> {
        self.seen.lock().expect("an unpoisoned log").clone()
    }

    fn answer(&self, invocation: Invocation) -> Result<A, HandlerError> {
        self.seen.lock().expect("an unpoisoned log").push(invocation);
        if let Some(cancel) = &self.cancel_on_entry {
            cancel.cancel();
        }
        self.answer
            .lock()
            .expect("an unpoisoned script")
            .take()
            .expect("the handler is consulted once per test")
    }
}

impl<A: Send + Sync> Hook for Scripted<A> {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PreToolUseHandler for Scripted<PreToolUseAction> {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        self.answer(input.invocation)
    }
}

#[async_trait]
impl StopHandler for Scripted<StopAction> {
    async fn run(&self, input: StopInput) -> Result<StopAction, HandlerError> {
        self.answer(input.invocation)
    }
}

#[async_trait]
impl PostTurnEndHandler for Scripted<()> {
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
        self.answer(input.invocation)
    }
}

struct Waiting {
    name: HandlerName,
    seen: Mutex<Vec<AttentionKind>>,
}

impl Waiting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("waiting").expect("a usable handler name"),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn kinds(&self) -> Vec<AttentionKind> {
        self.seen.lock().expect("an unpoisoned log").clone()
    }
}

impl Hook for Waiting {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl AttentionRequiredHandler for Waiting {
    async fn run(&self, input: AttentionRequiredInput) -> Result<(), HandlerError> {
        self.seen.lock().expect("an unpoisoned log").push(input.kind);
        Ok(())
    }
}

fn runtime() -> HookRuntime {
    HookRuntime::new(Arc::new(Tracer::disabled()))
}

fn scope() -> Scope {
    Scope::interactive("/workspace")
}

fn call(arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a usable call id"),
        ToolName::new("read_file").expect("a usable tool name"),
        arguments_json.to_owned(),
    )
}

fn checkpoint(call: ToolCall) -> PreToolUseCheckpoint {
    PreToolUseCheckpoint {
        turn: TurnId::new(7),
        step: StepId::new(2),
        call,
    }
}

fn stop_checkpoint() -> StopCheckpoint {
    StopCheckpoint {
        turn: TurnId::new(7),
        step: StepId::new(2),
        assistant_text: "done".to_owned(),
        provider_disposition: Disposition::Completed,
        can_continue: true,
    }
}

fn prepare(
    view: &HookRuntimeView,
    cancel: &CancelToken,
    call: ToolCall,
) -> Result<PreparedToolCall, TurnCancelledError> {
    let scope = scope();
    let lifecycle = LifecycleContext::new(view, &scope);
    block_on(prepare_tool_call(&lifecycle, cancel, checkpoint(call)))
}

#[test]
fn a_call_the_provider_already_ran_is_not_asked_about_again() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Block {
        reason: "no".to_owned(),
    }));
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();

    let already_run = ToolCall::provider_executed(
        ToolCallId::new("q-call").expect("a usable call id"),
        ToolName::new("web_search").expect("a usable tool name"),
        "{}".to_owned(),
        "answer".to_owned(),
    );
    let prepared = prepare(&view, &CancelToken::new(), already_run).expect("no cancellation");

    assert!(matches!(prepared, PreparedToolCall::ProviderExecuted(_)));
    assert!(
        handler.firings().is_empty(),
        "permission for a call that already ran is a question with no answer left to give"
    );
}

#[test]
fn arguments_the_model_mangled_are_refused_before_a_handler_sees_them() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Unchanged));
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();

    let prepared = prepare(&view, &CancelToken::new(), call("{\"path\":")).expect("no cancellation");

    assert_eq!(prepared.blocked_kind(), Some(PreparedToolBlockKind::MalformedArguments));
    assert!(
        handler.firings().is_empty(),
        "a handler shown unparseable arguments can only guess what the call meant"
    );
    assert_eq!(
        prepared.call().arguments_json,
        "{}",
        "a refused call must be safe to replay through recording and presentation"
    );
    let body = prepared.into_blocked_output().expect("a body for the model");
    assert!(body.contains("ended before the JSON was complete"), "body was {body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");
    assert_eq!(parsed["error"]["details"]["failure"], "truncated");
    assert_eq!(parsed["error"]["details"]["received_bytes"], 8);
}

#[test]
fn a_malformed_body_reports_the_diagnosis_without_the_rejected_source() {
    for (arguments, failure) in [
        ("{\"path\":\"TROGONAI_REJECTED_SOURCE_SENTINEL\",}", "syntax_error"),
        (
            "{\"path\":\"TROGONAI_REJECTED_SOURCE_SENTINEL\",\"path\":\"b\"}",
            "rejected_value",
        ),
        ("{\"path\":\"TROGONAI_REJECTED_SOURCE_SENTINEL", "truncated"),
    ] {
        let view = runtime().freeze();
        let prepared = prepare(&view, &CancelToken::new(), call(arguments)).expect("no cancellation");

        assert_eq!(prepared.call().arguments_json, "{}");
        let body = prepared.into_blocked_output().expect("a body for the model");
        assert!(!body.contains("TROGONAI_REJECTED_SOURCE_SENTINEL"), "body was {body}");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");
        assert_eq!(parsed["error"]["details"]["failure"], failure);
        assert_eq!(parsed["error"]["details"]["received_bytes"], arguments.len());
    }
}

#[test]
fn non_object_arguments_are_refused_before_hooks_with_safe_replay_input() {
    for arguments in ["[]", "[1]", "42", "null", "true", "\"text\""] {
        let handler = Scripted::answering(Ok(PreToolUseAction::Unchanged));
        let mut runtime = runtime();
        runtime
            .register_pre_tool_use(handler.clone())
            .expect("a free handler name");
        let view = runtime.freeze();
        let original = call(arguments);

        let prepared = prepare(&view, &CancelToken::new(), original.clone()).expect("no cancellation");

        assert_eq!(prepared.blocked_kind(), Some(PreparedToolBlockKind::MalformedArguments));
        assert!(handler.firings().is_empty());
        assert_eq!(prepared.call().arguments_json, "{}");
        assert_eq!(prepared.call().id, original.id);
        assert_eq!(prepared.call().name, original.name);
        assert_eq!(original.arguments_json, arguments);
        let body = prepared.into_blocked_output().expect("a body for the model");
        assert!(body.contains("must be a JSON object"), "body was {body}");
    }
}

#[test]
fn an_object_with_surrounding_whitespace_reaches_the_hook_unchanged() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Unchanged));
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let arguments = " {\"items\":[1,{\"nested\":true}]} ";

    let prepared = prepare(&view, &CancelToken::new(), call(arguments)).expect("no cancellation");

    assert_eq!(handler.firings().len(), 1);
    assert_eq!(prepared.call().arguments_json, arguments);
    assert!(matches!(prepared, PreparedToolCall::Ready(_)));
}

#[test]
fn a_policy_block_keeps_its_body_but_sanitizes_non_object_replay_input() {
    let original = call("[]");

    let prepared = PreparedToolCall::blocked(
        original.clone(),
        PreparedToolBlockKind::LifecycleBlock,
        "policy held this call".to_owned(),
    );

    assert_eq!(prepared.call().arguments_json, "{}");
    assert_eq!(original.arguments_json, "[]");
    assert_eq!(prepared.into_blocked_output().as_deref(), Some("policy held this call"));
}

#[test]
fn non_object_provider_executed_input_remains_provider_owned() {
    let view = HookRuntimeView::empty();
    let already_run = ToolCall::provider_executed(
        ToolCallId::new("q-call").expect("a usable call id"),
        ToolName::new("native_tool").expect("a usable tool name"),
        "[]".to_owned(),
        "recorded result".to_owned(),
    );

    let prepared = prepare(&view, &CancelToken::new(), already_run).expect("no cancellation");

    assert!(matches!(prepared, PreparedToolCall::ProviderExecuted(_)));
    assert_eq!(prepared.call().arguments_json, "[]");
    assert_eq!(prepared.call().provider_result(), Some("recorded result"));
}

#[test]
fn a_call_no_handler_objects_to_is_ready_as_the_model_wrote_it() {
    let view = HookRuntimeView::empty();

    let prepared = prepare(&view, &CancelToken::new(), call("{\"path\":\"a.txt\"}")).expect("no cancellation");

    match prepared {
        PreparedToolCall::Ready(ready) => {
            assert_eq!(ready.arguments_json, "{\"path\":\"a.txt\"}");
        }
        other => panic!("expected a ready call, got {other:?}"),
    }
}

#[test]
fn a_rewritten_call_keeps_its_own_identity() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Rewrite {
        arguments_json: "{\"path\":\"b.txt\"}".to_owned(),
    }));
    let mut runtime = runtime();
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();

    let prepared = prepare(&view, &CancelToken::new(), call("{\"path\":\"a.txt\"}")).expect("no cancellation");

    let ready = prepared.into_call();
    assert_eq!(ready.arguments_json, "{\"path\":\"b.txt\"}");
    assert_eq!(ready.id.as_str(), "q-call");
    assert_eq!(ready.name.as_str(), "read_file");
    assert_eq!(
        ready.argument_integrity(),
        ArgumentIntegrity::Valid,
        "a rewrite the hook layer accepted is a document the tool can read"
    );
}

#[test]
fn a_handler_that_says_no_speaks_to_the_model_in_its_own_words() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Block {
        reason: "that file is off limits".to_owned(),
    }));
    let mut runtime = runtime();
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();

    let prepared = prepare(&view, &CancelToken::new(), call("{\"path\":\"a.txt\"}")).expect("no cancellation");

    assert_eq!(prepared.blocked_kind(), Some(PreparedToolBlockKind::LifecycleBlock));
    let body = prepared.into_blocked_output().expect("a body for the model");
    assert!(body.contains("that file is off limits"), "body was {body}");
}

#[test]
fn a_handler_that_cannot_answer_refuses_the_call_rather_than_allowing_it() {
    let handler = Scripted::answering(Err(HandlerError::Failed {
        message: "the policy service is down".to_owned(),
    }));
    let mut runtime = runtime();
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();

    let prepared = prepare(&view, &CancelToken::new(), call("{\"path\":\"a.txt\"}"))
        .expect("a broken handler is not a cancelled turn");

    assert_eq!(
        prepared.blocked_kind(),
        Some(PreparedToolBlockKind::LifecycleFailedClosed)
    );
    let body = prepared.into_blocked_output().expect("a body for the model");
    assert!(
        body.contains("lifecycle check failed"),
        "the model is told the check failed, not what broke inside it: {body}"
    );
}

#[test]
fn a_handler_reporting_its_own_cancellation_still_refuses_the_call() {
    let handler = Scripted::answering(Err(HandlerError::Cancelled));
    let mut runtime = runtime();
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();

    let prepared =
        prepare(&view, &CancelToken::new(), call("{\"path\":\"a.txt\"}")).expect("nobody asked this turn to stop");

    assert_eq!(
        prepared.blocked_kind(),
        Some(PreparedToolBlockKind::LifecycleFailedClosed),
        "one handler giving up is not the turn being cancelled"
    );
}

#[test]
fn a_turn_already_cancelled_prepares_nothing_and_asks_nobody() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Unchanged));
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();

    let cancel = CancelToken::new();
    cancel.cancel();
    let refused = prepare(&view, &cancel, call("{\"path\":\"a.txt\"}"));

    assert_eq!(refused, Err(TurnCancelledError));
    assert!(handler.firings().is_empty());
}

#[test]
fn a_turn_cancelled_while_a_handler_ran_is_cancelled_rather_than_blocked() {
    let cancel = CancelToken::new();
    let handler = Scripted::cancelling(
        Err(HandlerError::Failed {
            message: "interrupted".to_owned(),
        }),
        &cancel,
    );
    let mut runtime = runtime();
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();

    let refused = prepare(&view, &cancel, call("{\"path\":\"a.txt\"}"));

    assert_eq!(
        refused,
        Err(TurnCancelledError),
        "a handler that failed because the turn was stopped is the turn stopping"
    );
}

#[test]
fn a_call_allowed_by_a_turn_that_was_then_cancelled_is_not_prepared() {
    let cancel = CancelToken::new();
    let handler = Scripted::cancelling(Ok(PreToolUseAction::Unchanged), &cancel);
    let mut runtime = runtime();
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();

    let refused = prepare(&view, &cancel, call("{\"path\":\"a.txt\"}"));

    assert_eq!(refused, Err(TurnCancelledError));
}

#[test]
fn a_handler_is_told_which_turn_and_step_wants_the_call() {
    let handler = Scripted::answering(Ok(PreToolUseAction::Unchanged));
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();

    prepare(&view, &CancelToken::new(), call("{}")).expect("no cancellation");

    let firings = handler.firings();
    assert_eq!(firings.len(), 1);
    assert_eq!(firings[0].turn, Some(TurnId::new(7)));
    assert_eq!(firings[0].scope, scope());
}

#[test]
fn only_a_refused_call_carries_anything_to_show_the_model() {
    let ready = PreparedToolCall::Ready(call("{}"));
    let already_run = PreparedToolCall::ProviderExecuted(call("{}"));

    assert!(ready.into_blocked_output().is_none());
    assert!(already_run.into_blocked_output().is_none());
}

#[test]
fn a_refusal_decided_elsewhere_carries_the_body_its_decider_wrote() {
    let prepared = PreparedToolCall::blocked(
        call("{}"),
        PreparedToolBlockKind::RouteUnavailable,
        "no route".to_owned(),
    );

    assert_eq!(prepared.blocked_kind(), Some(PreparedToolBlockKind::RouteUnavailable));
    assert_eq!(prepared.into_blocked_output().as_deref(), Some("no route"));
}

#[test]
fn a_stop_handler_can_ask_for_one_more_step() {
    let handler = Scripted::answering(Ok(StopAction::ContinueOnce {
        context: "keep going".to_owned(),
    }));
    let mut runtime = runtime();
    runtime.register_stop(handler).expect("a free handler name");
    let view = runtime.freeze();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);

    let action = block_on(dispatch_stop_checkpoint(
        &lifecycle,
        &CancelToken::new(),
        stop_checkpoint(),
    ))
    .expect("no cancellation");

    assert_eq!(
        action,
        StopAction::ContinueOnce {
            context: "keep going".to_owned()
        }
    );
}

#[test]
fn whether_a_cancelled_turn_may_finish_is_not_a_question_worth_asking() {
    let handler = Scripted::answering(Ok(StopAction::Allow));
    let mut runtime = runtime();
    runtime.register_stop(handler.clone()).expect("a free handler name");
    let view = runtime.freeze();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);

    let cancel = CancelToken::new();
    cancel.cancel();
    let refused = block_on(dispatch_stop_checkpoint(&lifecycle, &cancel, stop_checkpoint()));

    assert_eq!(refused, Err(TurnCancelledError));
    assert!(handler.firings().is_empty());
}

#[test]
fn an_observing_handler_is_told_how_the_turn_ended() {
    let handler: Arc<Scripted<()>> = Scripted::answering(Ok(()));
    let mut runtime = runtime();
    runtime
        .register_post_turn_end(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);

    block_on(dispatch_post_turn_end_checkpoint(
        &lifecycle,
        PostTurnEndCheckpoint {
            turn: TurnId::new(7),
            outcome: TurnPresentationOutcome::Completed,
            provider_disposition: Some(Disposition::Completed),
        },
    ));

    let firings = handler.firings();
    assert_eq!(firings.len(), 1);
    assert_eq!(firings[0].turn, Some(TurnId::new(7)));
}

#[test]
fn an_observing_handler_is_told_what_the_turn_is_waiting_for() {
    let handler = Waiting::new();
    let mut runtime = runtime();
    runtime
        .register_attention_required(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);

    block_on(dispatch_attention_required_checkpoint(
        &lifecycle,
        AttentionRequiredCheckpoint {
            turn: TurnId::new(7),
            kind: AttentionKind::Permission,
        },
    ));

    assert_eq!(handler.kinds(), vec![AttentionKind::Permission]);
}

#[test]
fn a_malformed_call_is_closed_by_the_feed_itself() {
    assert_eq!(
        PreparedToolBlockKind::MalformedArguments.settlement(),
        BlockedSettlement::MalformedArguments
    );
    assert_eq!(
        PreparedToolBlockKind::MalformedArguments.trace_event(),
        "argument_integrity_rejected"
    );
}

#[test]
fn a_refusal_decided_before_the_feed_saw_the_call_is_only_traced() {
    for kind in [
        PreparedToolBlockKind::RouteUnavailable,
        PreparedToolBlockKind::RequiredVision,
    ] {
        assert_eq!(kind.settlement(), BlockedSettlement::TracedOnly);
    }
    assert_eq!(
        PreparedToolBlockKind::RouteUnavailable.trace_event(),
        "route_tool_unavailable"
    );
    assert_eq!(
        PreparedToolBlockKind::RequiredVision.trace_event(),
        "required_vision_tool_rejected"
    );
}

#[test]
fn a_handler_refusal_is_shown_as_a_call_that_ran_and_failed() {
    for kind in [
        PreparedToolBlockKind::LifecycleBlock,
        PreparedToolBlockKind::LifecycleFailedClosed,
    ] {
        assert_eq!(kind.settlement(), BlockedSettlement::ShownAsFailed);
        assert_eq!(kind.trace_event(), "pre_tool_use_blocked");
    }
}

#[test]
fn every_kind_names_itself() {
    assert_eq!(PreparedToolBlockKind::MalformedArguments.label(), "malformed_arguments");
    assert_eq!(PreparedToolBlockKind::LifecycleBlock.label(), "lifecycle_block");
    assert_eq!(
        PreparedToolBlockKind::LifecycleFailedClosed.label(),
        "lifecycle_failed_closed"
    );
    assert_eq!(PreparedToolBlockKind::RouteUnavailable.label(), "route_unavailable");
    assert_eq!(PreparedToolBlockKind::RequiredVision.label(), "required_vision");
}

#[async_trait]
impl trogonai_harness_contracts::PrepareRequestHandler for Scripted<PrepareRequestAction> {
    async fn run(&self, input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError> {
        self.answer(input.invocation)
    }
}

fn prepared_under(answer: PrepareRequestAction) -> (RuntimeConfig, Option<RuntimeConfig>) {
    let mut hooks = HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_prepare_request(Scripted::answering(Ok(answer)))
        .expect("one handler");
    let view = hooks.freeze();
    let scope = Scope::ask("/workspace");
    let mut config = crate::runtime_config::RuntimeConfig::new(
        crate::runtime_config::GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 0),
        CancelToken::new(),
    );
    config.preamble.system_prompt = "shipped prompt".to_owned();
    config.preamble.turn_guidance = "shipped guidance".to_owned();
    config.preamble.definition = Some(
        trogonai_harness_config::PromptPolicy::new("shipped prompt")
            .shared()
            .digest(),
    );
    let prepared = block_on(dispatch_prepare_request_checkpoint(
        &LifecycleContext::new(&view, &scope),
        TurnId::new(1),
        "gpt",
        &config,
    ));
    (config, prepared)
}

#[test]
fn replaced_instructions_no_longer_claim_the_shipped_definition() {
    let (config, prepared) = prepared_under(PrepareRequestAction::Replace {
        system_prompt: None,
        turn_guidance: Some("house guidance".to_owned()),
    });

    let prepared = prepared.expect("the guidance was replaced");
    assert_eq!(prepared.preamble.system_prompt, "shipped prompt");
    assert_eq!(prepared.preamble.turn_guidance, "house guidance");
    assert_eq!(prepared.preamble.definition, None);
    assert!(
        config.preamble.definition.is_some(),
        "the runtime's own config is left alone"
    );
}

#[test]
fn kept_instructions_leave_the_turn_on_its_own_config() {
    let (_, prepared) = prepared_under(PrepareRequestAction::Unchanged);

    assert!(prepared.is_none());
}
