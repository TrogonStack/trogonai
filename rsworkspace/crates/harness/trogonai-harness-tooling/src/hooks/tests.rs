use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::{AttentionKind, PostTurnEndInput, Scope};
use trogonai_harness_types::{Disposition, StepId, ToolName, TurnId, TurnPresentationOutcome};

use super::*;

type Log = Arc<Mutex<Vec<String>>>;

fn name(raw: &str) -> HandlerName {
    HandlerName::new(raw).expect("a test handler name is valid")
}

fn invocation() -> Invocation {
    Invocation::new(Scope::interactive("/tmp/workspace")).in_turn(TurnId::new(42))
}

fn tool_call(arguments_json: &str) -> PreToolUseInput {
    PreToolUseInput {
        invocation: invocation(),
        step: StepId::new(1),
        call_id: ToolCallId::new("q-call").expect("a test call id is not empty"),
        tool: ToolName::new("read_file").expect("a test tool name is not empty"),
        arguments_json: arguments_json.to_owned(),
    }
}

fn stop(can_continue: bool) -> StopInput {
    StopInput {
        invocation: invocation(),
        step: StepId::new(3),
        assistant_text: "candidate".to_owned(),
        provider_disposition: Disposition::Completed,
        can_continue,
    }
}

fn turn_end() -> PostTurnEndInput {
    PostTurnEndInput {
        invocation: invocation(),
        outcome: TurnPresentationOutcome::Completed,
        provider_disposition: Some(Disposition::LengthLimited),
    }
}

fn attention() -> AttentionRequiredInput {
    AttentionRequiredInput {
        invocation: invocation(),
        kind: AttentionKind::Permission,
    }
}

struct Scripted<A> {
    name: HandlerName,
    log: Log,
    answer: Result<A, HandlerError>,
}

impl<A> Scripted<A> {
    fn new(raw: &str, log: &Log, answer: Result<A, HandlerError>) -> Arc<Self> {
        Arc::new(Self {
            name: name(raw),
            log: Arc::clone(log),
            answer,
        })
    }

    fn note(&self, detail: &str) {
        self.log
            .lock()
            .expect("no test panics while holding the log")
            .push(format!("{}:{detail}", self.name));
    }
}

impl<A: Send + Sync> Hook for Scripted<A> {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait::async_trait]
impl PreToolUseHandler for Scripted<PreToolUseAction> {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        self.note(&input.arguments_json);
        self.answer.clone()
    }
}

#[async_trait::async_trait]
impl StopHandler for Scripted<StopAction> {
    async fn run(&self, input: StopInput) -> Result<StopAction, HandlerError> {
        self.note(&input.assistant_text);
        self.answer.clone()
    }
}

#[async_trait::async_trait]
impl PostTurnEndHandler for Scripted<()> {
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
        self.note(input.invocation.scope.kind().label());
        self.answer.clone()
    }
}

#[async_trait::async_trait]
impl AttentionRequiredHandler for Scripted<()> {
    async fn run(&self, input: AttentionRequiredInput) -> Result<(), HandlerError> {
        self.note(match input.kind {
            AttentionKind::Permission => "permission",
            AttentionKind::Question => "question",
            AttentionKind::RouteRecovery => "route_recovery",
        });
        self.answer.clone()
    }
}

#[async_trait::async_trait]
impl TurnStartHandler for Scripted<()> {
    async fn run(&self, input: TurnStartInput) -> Result<(), HandlerError> {
        self.note(&format!("turn_start {}", input.invocation.scope.kind().label()));
        self.answer.clone()
    }
}

#[async_trait::async_trait]
impl SessionStartHandler for Scripted<()> {
    async fn run(&self, input: SessionStartInput) -> Result<(), HandlerError> {
        self.note(&format!("session_start resumable={}", input.resumable));
        self.answer.clone()
    }
}

#[async_trait::async_trait]
impl SessionEndHandler for Scripted<()> {
    async fn run(&self, _input: SessionEndInput) -> Result<(), HandlerError> {
        self.note("session_end");
        self.answer.clone()
    }
}

fn turn_start() -> TurnStartInput {
    TurnStartInput {
        invocation: invocation(),
    }
}

fn session_start(resumable: bool) -> SessionStartInput {
    SessionStartInput {
        invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
        resumable,
    }
}

fn session_end() -> SessionEndInput {
    SessionEndInput {
        invocation: Invocation::new(Scope::interactive("/tmp/workspace")),
    }
}

fn runtime() -> HookRuntime {
    HookRuntime::new(Arc::new(Tracer::disabled()))
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().expect("no test panics while holding the log").clone()
}

#[test]
fn a_hook_refuses_a_name_it_already_carries() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new("guard", &log, Ok(PreToolUseAction::Unchanged)))
        .expect("the first registration is the only one");

    let duplicate = runtime.register_pre_tool_use(Scripted::new("guard", &log, Ok(PreToolUseAction::Unchanged)));

    assert_eq!(duplicate, Err(DuplicateHandlerName { name: name("guard") }));
}

#[test]
fn the_same_name_may_sit_on_two_different_hooks() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new("guard", &log, Ok(PreToolUseAction::Unchanged)))
        .expect("a free name registers");
    runtime
        .register_stop(Scripted::new("guard", &log, Ok(StopAction::Allow)))
        .expect("the other hook has its own names");
}

#[test]
fn an_empty_view_answers_every_hook_without_asking_anyone() {
    for view in [runtime().freeze(), HookRuntimeView::empty()] {
        assert!(!view.has_pre_tool_use());
        assert!(!view.has_stop());
        assert!(!view.has_post_turn_end());
        assert!(!view.has_attention_required());
        assert!(!view.has_turn_start());
        assert!(!view.has_session_start());
        assert!(!view.has_session_end());

        assert_eq!(
            block_on(view.run_pre_tool_use(tool_call("{}"))),
            Ok(PreToolUseAction::Unchanged)
        );
        assert_eq!(block_on(view.run_stop(stop(true))), StopAction::Allow);
        block_on(view.run_post_turn_end(turn_end()));
        block_on(view.run_attention_required(attention()));
        block_on(view.run_turn_start(turn_start()));
        block_on(view.run_session_start(session_start(true)));
        block_on(view.run_session_end(session_end()));
    }
}

#[test]
fn lifecycle_observers_run_every_handler_in_order_past_a_failure() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    for (raw, answer) in [
        (
            "first",
            Err(HandlerError::Failed {
                message: "broken".to_owned(),
            }),
        ),
        ("second", Ok(())),
    ] {
        let handler = Scripted::new(raw, &log, answer);
        runtime
            .register_turn_start(Arc::clone(&handler) as Arc<dyn TurnStartHandler>)
            .expect("a free name registers");
        runtime
            .register_session_start(Arc::clone(&handler) as Arc<dyn SessionStartHandler>)
            .expect("a free name registers");
        runtime
            .register_session_end(handler as Arc<dyn SessionEndHandler>)
            .expect("a free name registers");
    }
    let view = runtime.freeze();
    assert!(view.has_turn_start() && view.has_session_start() && view.has_session_end());

    block_on(view.run_session_start(session_start(false)));
    block_on(view.run_turn_start(turn_start()));
    block_on(view.run_session_end(session_end()));

    assert_eq!(
        entries(&log),
        [
            "first:session_start resumable=false",
            "second:session_start resumable=false",
            "first:turn_start interactive",
            "second:turn_start interactive",
            "first:session_end",
            "second:session_end",
        ]
    );
}

#[test]
fn pre_tool_use_chains_rewrites_in_registration_order_and_the_first_block_wins() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new(
            "first",
            &log,
            Ok(PreToolUseAction::Rewrite {
                arguments_json: r#"{"a":1}"#.to_owned(),
            }),
        ))
        .expect("a free name registers");
    runtime
        .register_pre_tool_use(Scripted::new(
            "second",
            &log,
            Ok(PreToolUseAction::Rewrite {
                arguments_json: r#"{"b":2}"#.to_owned(),
            }),
        ))
        .expect("a free name registers");
    runtime
        .register_pre_tool_use(Scripted::new(
            "block",
            &log,
            Ok(PreToolUseAction::Block {
                reason: "blocked by policy".to_owned(),
            }),
        ))
        .expect("a free name registers");
    runtime
        .register_pre_tool_use(Scripted::new("never", &log, Ok(PreToolUseAction::Unchanged)))
        .expect("a free name registers");

    let outcome = block_on(runtime.freeze().run_pre_tool_use(tool_call(r#"{"original":true}"#)));

    assert_eq!(
        outcome,
        Ok(PreToolUseAction::Block {
            reason: "blocked by policy".to_owned()
        })
    );
    assert_eq!(
        entries(&log),
        vec![
            r#"first:{"original":true}"#.to_owned(),
            r#"second:{"a":1}"#.to_owned(),
            r#"block:{"b":2}"#.to_owned(),
        ]
    );
}

#[test]
fn pre_tool_use_reports_the_last_rewrite() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new(
            "rewrite",
            &log,
            Ok(PreToolUseAction::Rewrite {
                arguments_json: r#"{"x":1}"#.to_owned(),
            }),
        ))
        .expect("a free name registers");

    assert_eq!(
        block_on(runtime.freeze().run_pre_tool_use(tool_call("{}"))),
        Ok(PreToolUseAction::Rewrite {
            arguments_json: r#"{"x":1}"#.to_owned()
        })
    );
}

#[test]
fn pre_tool_use_refuses_a_rewrite_that_is_not_exactly_one_json_object() {
    for candidate in ["[]", "1", "null", "{", "{} trailing", r#""text""#] {
        let log: Log = Log::default();
        let mut runtime = runtime();
        runtime
            .register_pre_tool_use(Scripted::new(
                "invalid",
                &log,
                Ok(PreToolUseAction::Rewrite {
                    arguments_json: candidate.to_owned(),
                }),
            ))
            .expect("a free name registers");

        assert_eq!(
            block_on(runtime.freeze().run_pre_tool_use(tool_call("{}"))),
            Err(MutationDispatchError::InvalidHandlerOutput { name: name("invalid") }),
            "{candidate} is not one JSON object"
        );
    }
}

#[test]
fn pre_tool_use_refuses_a_rewrite_over_the_argument_limit() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new(
            "oversized",
            &log,
            Ok(PreToolUseAction::Rewrite {
                arguments_json: " ".repeat(MAX_HOOK_ARGUMENTS_JSON_BYTES + 1),
            }),
        ))
        .expect("a free name registers");

    assert_eq!(
        block_on(runtime.freeze().run_pre_tool_use(tool_call("{}"))),
        Err(MutationDispatchError::HandlerOutputTooLarge {
            name: name("oversized"),
            bytes: MAX_HOOK_ARGUMENTS_JSON_BYTES + 1,
            limit: MAX_HOOK_ARGUMENTS_JSON_BYTES,
        })
    );
}

#[test]
fn pre_tool_use_refuses_a_block_with_nothing_to_tell_the_model() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new(
            "empty",
            &log,
            Ok(PreToolUseAction::Block { reason: String::new() }),
        ))
        .expect("a free name registers");

    assert_eq!(
        block_on(runtime.freeze().run_pre_tool_use(tool_call("{}"))),
        Err(MutationDispatchError::InvalidHandlerOutput { name: name("empty") })
    );
}

#[test]
fn pre_tool_use_refuses_a_block_reason_over_the_reason_limit() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_pre_tool_use(Scripted::new(
            "oversized",
            &log,
            Ok(PreToolUseAction::Block {
                reason: "x".repeat(MAX_HOOK_REASON_BYTES + 1),
            }),
        ))
        .expect("a free name registers");

    assert_eq!(
        block_on(runtime.freeze().run_pre_tool_use(tool_call("{}"))),
        Err(MutationDispatchError::HandlerOutputTooLarge {
            name: name("oversized"),
            bytes: MAX_HOOK_REASON_BYTES + 1,
            limit: MAX_HOOK_REASON_BYTES,
        })
    );
}

#[test]
fn a_failing_pre_tool_use_handler_names_itself_and_ends_the_chain() {
    for (answer, expected) in [
        (
            Err(HandlerError::Failed {
                message: "policy service is down".to_owned(),
            }),
            MutationDispatchError::HandlerFailed {
                name: name("broken"),
                message: "policy service is down".to_owned(),
            },
        ),
        (
            Err(HandlerError::Cancelled),
            MutationDispatchError::Cancelled { name: name("broken") },
        ),
    ] {
        let log: Log = Log::default();
        let mut runtime = runtime();
        runtime
            .register_pre_tool_use(Scripted::new("broken", &log, answer))
            .expect("a free name registers");
        runtime
            .register_pre_tool_use(Scripted::new("never", &log, Ok(PreToolUseAction::Unchanged)))
            .expect("a free name registers");

        assert_eq!(
            block_on(runtime.freeze().run_pre_tool_use(tool_call("{}"))),
            Err(expected)
        );
        assert_eq!(entries(&log), vec!["broken:{}".to_owned()]);
    }
}

#[test]
fn stop_takes_the_first_continuation_and_asks_nobody_after_it() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_stop(Scripted::new("allow", &log, Ok(StopAction::Allow)))
        .expect("a free name registers");
    runtime
        .register_stop(Scripted::new(
            "continue",
            &log,
            Ok(StopAction::ContinueOnce {
                context: "one more".to_owned(),
            }),
        ))
        .expect("a free name registers");
    runtime
        .register_stop(Scripted::new("never", &log, Ok(StopAction::Allow)))
        .expect("a free name registers");

    assert_eq!(
        block_on(runtime.freeze().run_stop(stop(true))),
        StopAction::ContinueOnce {
            context: "one more".to_owned()
        }
    );
    assert_eq!(
        entries(&log),
        vec!["allow:candidate".to_owned(), "continue:candidate".to_owned()]
    );
}

#[test]
fn a_continuation_the_turn_cannot_honor_lets_the_turn_end() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_stop(Scripted::new(
            "continue",
            &log,
            Ok(StopAction::ContinueOnce {
                context: "one more".to_owned(),
            }),
        ))
        .expect("a free name registers");

    assert_eq!(block_on(runtime.freeze().run_stop(stop(false))), StopAction::Allow);
}

#[test]
fn a_continuation_over_the_context_limit_lets_the_turn_end() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_stop(Scripted::new(
            "continue",
            &log,
            Ok(StopAction::ContinueOnce {
                context: "x".repeat(MAX_HOOK_CONTEXT_BYTES + 1),
            }),
        ))
        .expect("a free name registers");

    assert_eq!(block_on(runtime.freeze().run_stop(stop(true))), StopAction::Allow);
}

#[test]
fn a_broken_stop_handler_no_longer_silences_the_handlers_after_it() {
    for answer in [
        Err(HandlerError::Failed {
            message: "handler crashed".to_owned(),
        }),
        Err(HandlerError::Cancelled),
    ] {
        let log: Log = Log::default();
        let mut runtime = runtime();
        runtime
            .register_stop(Scripted::new("broken", &log, answer))
            .expect("a free name registers");
        runtime
            .register_stop(Scripted::new(
                "continue",
                &log,
                Ok(StopAction::ContinueOnce {
                    context: "one more".to_owned(),
                }),
            ))
            .expect("a free name registers");

        assert_eq!(
            block_on(runtime.freeze().run_stop(stop(true))),
            StopAction::ContinueOnce {
                context: "one more".to_owned()
            }
        );
        assert_eq!(
            entries(&log),
            vec!["broken:candidate".to_owned(), "continue:candidate".to_owned()]
        );
    }
}

#[test]
fn a_stop_hook_with_only_broken_handlers_lets_the_turn_end() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_stop(Scripted::new(
            "broken",
            &log,
            Err(HandlerError::Failed {
                message: "handler crashed".to_owned(),
            }),
        ))
        .expect("a free name registers");

    assert_eq!(block_on(runtime.freeze().run_stop(stop(true))), StopAction::Allow);
}

#[test]
fn post_turn_end_runs_every_handler_in_order_past_a_failure() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_post_turn_end(Scripted::new("first", &log, Ok(())))
        .expect("a free name registers");
    runtime
        .register_post_turn_end(Scripted::new(
            "failing",
            &log,
            Err(HandlerError::Failed {
                message: "notifier is down".to_owned(),
            }),
        ))
        .expect("a free name registers");
    runtime
        .register_post_turn_end(Scripted::new("cancelled", &log, Err(HandlerError::Cancelled)))
        .expect("a free name registers");
    runtime
        .register_post_turn_end(Scripted::new("last", &log, Ok(())))
        .expect("a free name registers");

    block_on(runtime.freeze().run_post_turn_end(turn_end()));

    assert_eq!(
        entries(&log),
        vec![
            "first:interactive".to_owned(),
            "failing:interactive".to_owned(),
            "cancelled:interactive".to_owned(),
            "last:interactive".to_owned(),
        ]
    );
}

#[test]
fn attention_required_runs_every_handler_in_order_past_a_failure() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_attention_required(Scripted::new("failing", &log, Err(HandlerError::Cancelled)))
        .expect("a free name registers");
    runtime
        .register_attention_required(Scripted::new("last", &log, Ok(())))
        .expect("a free name registers");

    block_on(runtime.freeze().run_attention_required(attention()));

    assert_eq!(
        entries(&log),
        vec!["failing:permission".to_owned(), "last:permission".to_owned()]
    );
}

#[test]
fn a_frozen_view_is_shared_rather_than_rebuilt() {
    let log: Log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_stop(Scripted::new("allow", &log, Ok(StopAction::Allow)))
        .expect("a free name registers");
    let view = runtime.freeze();
    let shared = view.clone();

    assert_eq!(block_on(view.run_stop(stop(true))), StopAction::Allow);
    assert_eq!(block_on(shared.run_stop(stop(true))), StopAction::Allow);
    assert_eq!(
        entries(&log),
        vec!["allow:candidate".to_owned(), "allow:candidate".to_owned()]
    );
}

#[async_trait::async_trait]
impl PrepareRequestHandler for Scripted<PrepareRequestAction> {
    async fn run(&self, input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError> {
        self.note(&format!(
            "{}|{}|{}",
            input.model, input.system_prompt, input.turn_guidance
        ));
        self.answer.clone()
    }
}

fn prepare_request() -> PrepareRequestInput {
    PrepareRequestInput {
        invocation: invocation(),
        model: "gpt".to_owned(),
        system_prompt: "shipped prompt".to_owned(),
        turn_guidance: "shipped guidance".to_owned(),
    }
}

fn replace(system_prompt: Option<&str>, turn_guidance: Option<&str>) -> PrepareRequestAction {
    PrepareRequestAction::Replace {
        system_prompt: system_prompt.map(str::to_owned),
        turn_guidance: turn_guidance.map(str::to_owned),
    }
}

#[test]
fn an_empty_view_sends_the_instructions_unchanged() {
    assert_eq!(
        block_on(HookRuntimeView::empty().run_prepare_request(prepare_request())),
        PrepareRequestAction::Unchanged
    );
    assert!(!HookRuntimeView::empty().has_prepare_request());
}

#[test]
fn prepare_request_shows_each_handler_what_the_ones_before_it_replaced() {
    let log = Log::default();
    let mut runtime = runtime();
    for handler in [
        Scripted::new("prompt", &log, Ok(replace(Some("house prompt"), None))),
        Scripted::new("watcher", &log, Ok(PrepareRequestAction::Unchanged)),
        Scripted::new("guidance", &log, Ok(replace(None, Some("house guidance")))),
    ] {
        runtime.register_prepare_request(handler).expect("distinct names");
    }
    let view = runtime.freeze();

    let action = block_on(view.run_prepare_request(prepare_request()));

    assert_eq!(action, replace(Some("house prompt"), Some("house guidance")));
    assert_eq!(
        entries(&log),
        [
            "prompt:gpt|shipped prompt|shipped guidance",
            "watcher:gpt|house prompt|shipped guidance",
            "guidance:gpt|house prompt|shipped guidance",
        ]
    );
}

#[test]
fn a_broken_or_oversized_prepare_request_handler_keeps_the_instructions_it_was_given() {
    let log = Log::default();
    let mut runtime = runtime();
    let oversized = "x".repeat(MAX_HOOK_INSTRUCTIONS_BYTES + 1);
    for handler in [
        Scripted::new("broken", &log, Err(HandlerError::Cancelled)),
        Scripted::new("oversized", &log, Ok(replace(Some("dropped"), Some(&oversized)))),
        Scripted::new("after", &log, Ok(PrepareRequestAction::Unchanged)),
    ] {
        runtime.register_prepare_request(handler).expect("distinct names");
    }
    let view = runtime.freeze();

    let action = block_on(view.run_prepare_request(prepare_request()));

    assert_eq!(action, PrepareRequestAction::Unchanged);
    assert_eq!(
        entries(&log).last().map(String::as_str),
        Some("after:gpt|shipped prompt|shipped guidance"),
        "an oversized answer is dropped whole, so its smaller half does not leak through"
    );
}

#[test]
fn a_replacement_with_the_text_already_there_is_no_replacement() {
    let log = Log::default();
    let mut runtime = runtime();
    runtime
        .register_prepare_request(Scripted::new(
            "steady",
            &log,
            Ok(replace(Some("shipped prompt"), Some("new guidance"))),
        ))
        .expect("one name");
    let view = runtime.freeze();

    assert_eq!(
        block_on(view.run_prepare_request(prepare_request())),
        replace(None, Some("new guidance")),
        "an unchanged system prompt is reported as kept, so the turn's cached prefix stays put"
    );
}

#[test]
fn instructions_a_later_handler_restores_are_no_replacement() {
    let log = Log::default();
    let mut runtime = runtime();
    for handler in [
        Scripted::new("house", &log, Ok(replace(Some("house prompt"), Some("house guidance")))),
        Scripted::new("restore", &log, Ok(replace(Some("shipped prompt"), None))),
    ] {
        runtime.register_prepare_request(handler).expect("distinct names");
    }
    let view = runtime.freeze();

    assert_eq!(
        block_on(view.run_prepare_request(prepare_request())),
        replace(None, Some("house guidance")),
        "the model is sent the shipped prompt, so the turn must not report it as replaced"
    );
}
