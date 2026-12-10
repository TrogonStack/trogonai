use std::cell::RefCell;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::{
    ModelFailureDiagnostic, ModelId, RouteRecoveryStatus, ToolActivityKind, ToolCallId, ToolLifecycleEvent, ToolName,
    ToolOutcomeKind, ToolStatus,
};

use crate::loop_state::{TurnLoopStart, TurnLoopState};
use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use crate::recovery::Strategy;
use crate::runtime_config::{GatewayTarget, RuntimeConfig};
use crate::tool_presentation::ProvisionalRow;

use super::*;

fn a_job() -> QueuedPrompt {
    QueuedPrompt::new(
        "rename the file",
        PromptRoute {
            model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
            authorization: Credential::new("secret").expect("a well-formed credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    )
}

fn a_config() -> RuntimeConfig {
    RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        CancelToken::new(),
    )
}

fn a_state(config: &RuntimeConfig, job: &QueuedPrompt) -> TurnLoopState {
    TurnLoopState::begin(TurnLoopStart {
        config,
        job,
        context_enabled: false,
        turn_context: TraceContext::new(),
        stable_prefix: &[],
        history_messages: &[],
        project_notes: None,
    })
    .expect("a prompt that can be run")
}

fn a_call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a usable call id"),
        ToolName::new("read_file").expect("a usable tool name"),
        r#"{"path":"a.txt"}"#.to_owned(),
    )
}

fn a_provider_call(id: &str) -> ToolCall {
    ToolCall::provider_executed(
        ToolCallId::new(id).expect("a usable call id"),
        ToolName::new("web_search").expect("a usable tool name"),
        r#"{"query":"trogonai"}"#.to_owned(),
        "what it found".to_owned(),
    )
}

fn already_answered(id: &str) -> Vec<Message> {
    vec![Message::ToolResult {
        tool_call_id: ToolCallId::new(id).expect("a usable call id"),
        tool_name: ToolName::new("web_search").expect("a usable tool name"),
        content: "what it found".to_owned(),
        status: ToolStatus::Success,
        memory: None,
        created_at: None,
    }]
}

#[derive(Debug, Default)]
struct Screen {
    drawn: Mutex<Vec<RouteRecoveryStatus>>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.drawn.lock().expect("nothing else holds this").push(status);
    }

    async fn clear(&self) {}
}

#[derive(Default)]
struct Rows {
    events: RefCell<Vec<ToolLifecycleEvent>>,
}

impl ToolLifecycleSink for Rows {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.events.borrow_mut().push(event);
        Ok(())
    }
}

fn a_started_row(rows: &Rows, id: &str) -> ProvisionalToolStatuses {
    let mut statuses = ProvisionalToolStatuses::new();
    statuses
        .publish(
            rows,
            &Tracer::disabled(),
            TurnId::new(7),
            ProvisionalRow {
                tool_id: id,
                tool_name: &ToolName::new("read_file").expect("a well-formed name"),
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("the row publishes");
    rows.events.borrow_mut().clear();
    statuses
}

#[test]
fn an_answer_asking_for_nothing_the_turn_already_ran_stands_as_it_arrived() {
    let calls = vec![a_call("c1")];

    let settled = settle_provider_calls(
        &[],
        &calls,
        Some(FinishReason::ToolCalls),
        "",
        &Tracer::disabled(),
        TraceContext::default(),
    );

    assert_eq!(settled.calls.len(), 1);
    assert_eq!(settled.remaining, RemainingAnswer::AsSent);
}

#[test]
fn an_answer_only_asking_for_what_already_ran_is_not_an_answer_at_all() {
    let calls = vec![a_provider_call("c1")];

    let settled = settle_provider_calls(
        &already_answered("c1"),
        &calls,
        Some(FinishReason::ToolCalls),
        "  \n ",
        &Tracer::disabled(),
        TraceContext::default(),
    );

    assert!(settled.calls.is_empty());
    assert_eq!(settled.remaining, RemainingAnswer::NothingNew);
}

#[test]
fn an_answer_that_said_something_besides_stands_on_what_it_said() {
    let calls = vec![a_provider_call("c1")];

    let settled = settle_provider_calls(
        &already_answered("c1"),
        &calls,
        Some(FinishReason::ToolCalls),
        "here is what I found",
        &Tracer::disabled(),
        TraceContext::default(),
    );

    assert_eq!(settled.remaining, RemainingAnswer::TextAlone);
}

#[test]
fn a_turn_that_never_failed_says_nothing_about_having_recovered() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    let screen = Screen::default();
    let rows = Rows::default();
    let mut line = RouteRecoveryLine::new();
    let mut statuses = ProvisionalToolStatuses::new();

    block_on(accept_answer(
        AcceptedAnswerSeams {
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &screen,
            rows: &mut statuses,
            lifecycle: &rows,
            registry: &Registry::new(),
        },
        &mut state,
        AbandonedToolStart::default(),
        &[],
    ))
    .expect("an answer the turn could accept");

    assert!(screen.drawn.lock().expect("the log").is_empty());
    assert!(!line.shown());
}

#[test]
fn a_turn_that_got_there_by_recovering_says_so_once_and_then_forgets_it() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    state.latest_recovery_diagnostic = Some(ModelFailureDiagnostic::new("StreamInterrupted"));
    state.recovery.attempt = 1;
    state.recovery.strategy = Some(Strategy::RetryRequest);
    let screen = Screen::default();
    let rows = Rows::default();
    let mut line = RouteRecoveryLine::new();
    let mut statuses = ProvisionalToolStatuses::new();

    block_on(accept_answer(
        AcceptedAnswerSeams {
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &screen,
            rows: &mut statuses,
            lifecycle: &rows,
            registry: &Registry::new(),
        },
        &mut state,
        AbandonedToolStart::default(),
        &[],
    ))
    .expect("an answer the turn could accept");

    let drawn = screen.drawn.lock().expect("the log");
    assert_eq!(drawn.len(), 1);
    assert_eq!(
        drawn[0].reported_attempt().expect("a recovered line counts attempts"),
        Attempt::new(2, state.recovery.attempt_limit)
    );
    assert!(state.recovery.strategy.is_none());
    assert!(state.latest_recovery_diagnostic.is_none());
}

#[test]
fn a_row_the_answer_asks_for_again_is_left_open_for_it() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    let screen = Screen::default();
    let rows = Rows::default();
    let mut statuses = a_started_row(&rows, "c1");
    let mut line = RouteRecoveryLine::new();
    let mut abandoned = AbandonedToolStart::default();
    abandoned.opened();

    block_on(accept_answer(
        AcceptedAnswerSeams {
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &screen,
            rows: &mut statuses,
            lifecycle: &rows,
            registry: &Registry::new(),
        },
        &mut state,
        abandoned,
        &[a_call("c1")],
    ))
    .expect("an answer the turn could accept");

    assert!(
        rows.events.borrow().is_empty(),
        "the call the model asked for again keeps its row"
    );
}

#[test]
fn a_row_nothing_claims_is_closed_as_never_having_run() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    let screen = Screen::default();
    let rows = Rows::default();
    let mut statuses = a_started_row(&rows, "c1");
    let mut line = RouteRecoveryLine::new();
    let mut abandoned = AbandonedToolStart::default();
    abandoned.opened();

    block_on(accept_answer(
        AcceptedAnswerSeams {
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &screen,
            rows: &mut statuses,
            lifecycle: &rows,
            registry: &Registry::new(),
        },
        &mut state,
        abandoned,
        &[a_call("c2")],
    ))
    .expect("an answer the turn could accept");

    assert_eq!(rows.events.borrow().len(), 1);
}

#[test]
fn a_row_for_a_call_the_answer_dropped_is_closed_as_never_having_run() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    let screen = Screen::default();
    let rows = Rows::default();
    let mut statuses = a_started_row(&rows, "declined");
    let mut line = RouteRecoveryLine::new();

    block_on(accept_answer(
        AcceptedAnswerSeams {
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &screen,
            rows: &mut statuses,
            lifecycle: &rows,
            registry: &Registry::new(),
        },
        &mut state,
        AbandonedToolStart::default(),
        &[a_call("answered")],
    ))
    .expect("an answer the turn could accept");

    let events = rows.events.borrow();
    let [ToolLifecycleEvent::Terminal(finished)] = events.as_slice() else {
        panic!("one ending for the dropped call's row, got {events:?}");
    };
    assert_eq!(finished.id.call.as_str(), "declined");
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Failed);
    assert_eq!(finished.outcome.summary, "read_file did not run: the answer dropped it");
}
