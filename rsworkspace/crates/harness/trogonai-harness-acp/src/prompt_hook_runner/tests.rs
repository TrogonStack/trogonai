use std::cell::RefCell;
use std::collections::VecDeque;

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_types::TurnId;

use super::*;
use crate::prompt_hooks::PromptHookConfig;

#[derive(Default)]
struct ScriptedTool {
    answers: RefCell<VecDeque<Answer>>,
    calls: RefCell<Vec<(String, String, Value)>>,
}

enum Answer {
    Text(String),
    Fail,
    Hang,
}

impl ScriptedTool {
    fn answering(answers: impl IntoIterator<Item = Answer>) -> Self {
        Self {
            answers: RefCell::new(answers.into_iter().collect()),
            calls: RefCell::default(),
        }
    }
}

impl HookToolCaller for ScriptedTool {
    fn call_hook_tool<'call>(
        &'call self,
        server: &'call str,
        tool: &'call str,
        arguments: String,
    ) -> LocalBoxFuture<'call, Result<HookToolResult, HookCallError>> {
        self.calls.borrow_mut().push((
            server.to_owned(),
            tool.to_owned(),
            serde_json::from_str(&arguments).expect("json arguments"),
        ));
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .unwrap_or(Answer::Text(String::new()));
        match answer {
            Answer::Text(text) => Box::pin(std::future::ready(Ok(HookToolResult::text(text)))),
            Answer::Fail => Box::pin(std::future::ready(Err(HookCallError::ToolError))),
            Answer::Hang => Box::pin(std::future::pending()),
        }
    }
}

struct Instant;

#[async_trait::async_trait]
impl Timer for Instant {
    async fn sleep(&self, _duration: Duration) {}
}

struct Never;

#[async_trait::async_trait]
impl Timer for Never {
    async fn sleep(&self, _duration: Duration) {
        std::future::pending::<()>().await;
    }
}

static CLOCK: std::sync::LazyLock<trogonai_harness_host::memory::FixedClock> =
    std::sync::LazyLock::new(trogonai_harness_host::memory::FixedClock::new);
static TRACER: std::sync::LazyLock<Tracer> = std::sync::LazyLock::new(Tracer::disabled);

fn hooks(points: &[&str]) -> Rc<PromptHooks> {
    let config = PromptHookConfig::from_params(Some(&json!({"_meta": {"trogonai": {"promptHooks": {"hooks": [{
            "server": "peer",
            "tool": "peer_prompt_hook",
            "points": points,
            "arguments": {"session_id": "${session_id}", "prompt_id": "${prompt_id}", "hook_event_name": "UserPromptSubmit"},
        }]}}}})))
        .expect("valid")
        .expect("present");
    PromptHooks::new(config)
}

fn run<'a>(hooks: &Rc<PromptHooks>, tool: &'a ScriptedTool, timer: &'a dyn Timer) -> HookRun<'a> {
    HookRun {
        hooks: Rc::clone(hooks),
        caller: tool,
        timer,
        clock: &*CLOCK,
        tracer: &TRACER,
        session_id: "s-1",
    }
}

fn hook_output(context: &str) -> String {
    json!({"hookSpecificOutput": {"additionalContext": context, "hookEventName": "UserPromptSubmit"}}).to_string()
}

fn wrapped(text: &str) -> String {
    trogonai_harness_agent::runtime_execution_memory::hook_context_message(text)
}

fn continued(result: SteeringBoundaryResult) -> Vec<String> {
    match result {
        SteeringBoundaryResult::ContinueTurn(messages) => messages,
        other => panic!("expected steering, got {other:?}"),
    }
}

#[test]
fn the_first_model_boundary_runs_turn_start_hooks_and_later_ones_tool_result_hooks() {
    let hooks = hooks(&["turn_start", "tool_result"]);
    let first = hook_output("mail one");
    let second = hook_output("mail two");
    let tool = ScriptedTool::answering([Answer::Text(first), Answer::Text(second)]);
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Never)));

    block_on(boundary.prepare_steering_boundary(7, SteeringBoundaryKind::Model));
    assert_eq!(
        continued(boundary.take_steering_boundary(7, SteeringBoundaryKind::Model)),
        vec![wrapped("mail one")]
    );
    block_on(boundary.prepare_steering_boundary(7, SteeringBoundaryKind::Model));
    assert_eq!(
        continued(boundary.take_steering_boundary(7, SteeringBoundaryKind::Model)),
        vec![wrapped("mail two")]
    );
    let calls = tool.calls.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "peer");
    assert_eq!(calls[0].1, "peer_prompt_hook");
    assert_eq!(calls[0].2["session_id"], "s-1");
    assert_eq!(calls[0].2["prompt_id"], "t7-turn_start-1");
    assert_eq!(calls[1].2["prompt_id"], "t7-tool_result-2");
}

#[test]
fn a_hook_only_runs_at_the_points_it_names() {
    let hooks = hooks(&["tool_result"]);
    let tool = ScriptedTool::default();
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(1));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Never)));

    block_on(boundary.prepare_steering_boundary(1, SteeringBoundaryKind::Model));
    block_on(boundary.prepare_steering_boundary(1, SteeringBoundaryKind::Finalizing));
    block_on(boundary.prepare_steering_boundary(1, SteeringBoundaryKind::Cancelled));
    assert!(tool.calls.borrow().is_empty());
    block_on(boundary.prepare_steering_boundary(1, SteeringBoundaryKind::Model));
    assert_eq!(tool.calls.borrow().len(), 1);
}

#[test]
fn a_batch_returned_again_is_injected_once() {
    let hooks = hooks(&["tool_result"]);
    let same = hook_output("batch-1");
    let tool = ScriptedTool::answering([Answer::Text(same.clone()), Answer::Text(same)]);
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(2));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Never)));

    block_on(boundary.prepare_steering_boundary(2, SteeringBoundaryKind::Model));
    block_on(boundary.prepare_steering_boundary(2, SteeringBoundaryKind::Model));
    assert_eq!(
        continued(boundary.take_steering_boundary(2, SteeringBoundaryKind::Model)),
        vec![wrapped("batch-1")]
    );
    block_on(boundary.prepare_steering_boundary(2, SteeringBoundaryKind::Model));
    assert_eq!(
        boundary.take_steering_boundary(2, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::None
    );
}

#[test]
fn a_failing_or_timed_out_hook_is_skipped_and_the_turn_goes_on() {
    let hooks = hooks(&["tool_result"]);
    let tool = ScriptedTool::answering([Answer::Fail, Answer::Hang]);
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(3));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Instant)));

    block_on(boundary.prepare_steering_boundary(3, SteeringBoundaryKind::Model));
    block_on(boundary.prepare_steering_boundary(3, SteeringBoundaryKind::Model));
    block_on(boundary.prepare_steering_boundary(3, SteeringBoundaryKind::Model));
    assert_eq!(tool.calls.borrow().len(), 2, "turn_start is not configured");
    assert_eq!(
        boundary.take_steering_boundary(3, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::None
    );
}

#[test]
fn stop_context_continues_the_turn_once() {
    let hooks = hooks(&["stop"]);
    let first = hook_output("late mail");
    let second = hook_output("later mail");
    let tool = ScriptedTool::answering([Answer::Text(first), Answer::Text(second)]);
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(4));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Never)));

    block_on(boundary.prepare_steering_boundary(4, SteeringBoundaryKind::Finalizing));
    assert_eq!(
        continued(boundary.take_steering_boundary(4, SteeringBoundaryKind::Finalizing)),
        vec![wrapped("late mail")]
    );
    block_on(boundary.prepare_steering_boundary(4, SteeringBoundaryKind::Finalizing));
    assert_eq!(tool.calls.borrow().len(), 1, "the second stop does not call");
    assert_eq!(
        boundary.take_steering_boundary(4, SteeringBoundaryKind::Finalizing),
        SteeringBoundaryResult::None
    );
}

#[test]
fn an_empty_stop_leaves_the_continuation_for_later_mail() {
    let hooks = hooks(&["stop"]);
    let mail = hook_output("mail");
    let tool = ScriptedTool::answering([Answer::Text(String::new()), Answer::Text(mail)]);
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(5));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Never)));

    block_on(boundary.prepare_steering_boundary(5, SteeringBoundaryKind::Finalizing));
    block_on(boundary.prepare_steering_boundary(5, SteeringBoundaryKind::Finalizing));
    assert_eq!(
        continued(boundary.take_steering_boundary(5, SteeringBoundaryKind::Finalizing)),
        vec![wrapped("mail")]
    );
}

#[test]
fn a_wake_holds_new_context_for_the_next_turn_start() {
    let hooks = hooks(&["wake"]);
    let mail = hook_output("idle mail");
    let tool = ScriptedTool::answering([Answer::Text(mail.clone()), Answer::Text(mail)]);
    assert_eq!(block_on(wake(&run(&hooks, &tool, &Never))), WakeOutcome::Pending);
    assert_eq!(
        block_on(wake(&run(&hooks, &tool, &Never))),
        WakeOutcome::Pending,
        "held context is still waiting"
    );

    let steering = SessionSteering::default();
    steering.begin(TurnId::new(6));
    let mut boundary = PromptHookBoundary::new(&steering, Some(run(&hooks, &tool, &Never)));
    block_on(boundary.prepare_steering_boundary(6, SteeringBoundaryKind::Model));
    assert_eq!(
        continued(boundary.take_steering_boundary(6, SteeringBoundaryKind::Model)),
        vec![wrapped("idle mail")],
        "held once, injected once"
    );
    let empty = ScriptedTool::default();
    assert_eq!(block_on(wake(&run(&hooks, &empty, &Never))), WakeOutcome::Empty);
}

#[test]
fn an_idle_wake_reports_only_context_that_newly_arrived() {
    let hooks = hooks(&["wake"]);
    let first = hook_output("mail 1");
    let tool = ScriptedTool::answering([
        Answer::Text(String::new()),
        Answer::Text(first.clone()),
        Answer::Text(first),
        Answer::Fail,
        Answer::Text(hook_output("mail 2")),
    ]);
    let arrivals: Vec<bool> = (0..5)
        .map(|_| block_on(hold_wake_context(&run(&hooks, &tool, &Never))))
        .collect();
    assert_eq!(
        arrivals,
        [false, true, false, false, true],
        "nothing, new mail, the same mail again, a failed call, newer mail"
    );
    assert_eq!(
        block_on(wake(&run(&hooks, &tool, &Never))),
        WakeOutcome::Pending,
        "what an idle wake held is still pending for the client's wake"
    );
}
