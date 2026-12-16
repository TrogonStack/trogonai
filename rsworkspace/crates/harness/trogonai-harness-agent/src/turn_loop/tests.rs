use async_trait::async_trait;
use futures_executor::block_on;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter, TraceContext};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{
    FinishReason, Message, ModelId, ModelRecoveryAction, ModelRecoveryCause, RouteRecoveryKind, RouteRecoveryStatus,
    ToolCall, ToolCallId, ToolName, ToolStatus,
};

use super::*;
use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;
use crate::loop_state::{TurnLoopStart, TurnLoopState};
use crate::permission_recovery::PERMISSION_RECOVERY_FINAL_GUIDANCE;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::runtime_config::GatewayTarget;
use crate::runtime_deps::{
    CheckpointNotKeptError, PendingAnswer, RecoveryCheckpointStore, RouteRecoverySink, TextEmission,
};
use crate::tool_batch::tests::{Described, call};
use trogonai_harness_contracts::Scope;

const DENIED: &str = r#"{"error":{"type":"tool_permission_denied","reason":"auto_denied"}}"#;

struct Machine;

#[async_trait(?Send)]
impl SurfaceContext for Machine {
    async fn append_current(&self, messages: &mut Vec<Message>) {
        messages.push(Message::system("the machine is in /workspace"));
    }
}

fn a_job() -> QueuedPrompt {
    QueuedPrompt::new(
        "rename the file",
        PromptRoute {
            model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
            authorization: Credential::new("secret").expect("a well-formed credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Ask,
        },
    )
}

fn a_config(cancel: CancelToken) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        cancel,
    );
    config.preamble.system_prompt = "be careful".to_owned();
    config.preamble.explicit_skills_section = "the named skill".to_owned();
    config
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
    .expect("a prompt that could be started")
}

fn denied_round(id: &str) -> Vec<Message> {
    vec![
        Message::assistant(
            None,
            vec![ToolCall::local(
                ToolCallId::new(id).expect("a call id"),
                ToolName::new("run_command").expect("a tool name"),
                "{}".to_owned(),
            )],
        ),
        Message::tool_result(
            ToolCallId::new(id).expect("a call id"),
            ToolName::new("run_command").expect("a tool name"),
            DENIED,
            ToolStatus::Error,
        ),
    ]
}

fn opened(
    config: &RuntimeConfig,
    state: &mut TurnLoopState,
    tracer: &Tracer,
    suffix: &[Message],
) -> Result<OpenedStep, TurnCancelledError> {
    opened_with_time(config, state, tracer, suffix, None)
}

fn opened_with_time(
    config: &RuntimeConfig,
    state: &mut TurnLoopState,
    tracer: &Tracer,
    suffix: &[Message],
    time_guidance: Option<String>,
) -> Result<OpenedStep, TurnCancelledError> {
    let machine = Machine;
    let prompt = Message::user("rename the file");
    block_on(open_step(
        StepOpeningSeams {
            config,
            tracer,
            surface: &machine,
            contract_guidance: None,
            time_guidance,
            step_guidance: None,
            report_due: false,
        },
        state,
        TurnId::new(1),
        0,
        StepRequestInput {
            stable_prefix: &[Message::system("be careful")],
            durable_history: &[Message::user("earlier")],
            current_user_message: &prompt,
            within_turn_suffix: suffix,
        },
        None,
    ))
}

fn a_call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        "{}".to_owned(),
    )
}

fn answered(finish: Option<FinishReason>, calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        finish_reason: finish,
        tool_calls: calls,
        ..ProviderCompletion::default()
    }
}

fn read(answer: &ProviderCompletion, last_word: Option<LastWord>) -> AnswerVerdict {
    AnswerVerdict::of(answer, &[], VisionMode::Unavailable, last_word)
}

#[test]
fn an_answer_asking_for_a_call_it_may_make_is_left_alone() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![a_call("c1")]);

    assert_eq!(read(&answer, None), AnswerVerdict::Usable);
    assert_eq!(read(&answer, None).outcome(), None);
}

#[test]
fn an_answer_that_never_finished_is_not_asked_what_it_called_for() {
    let answer = answered(None, vec![a_call("c1"), a_call("c1")]);

    assert_eq!(
        read(&answer, None),
        AnswerVerdict::Unusable(UnusableAnswer::Interrupted),
        "a stream that died is unusable before its calls are worth reading"
    );
}

#[test]
fn a_step_told_to_look_that_never_looked_has_nothing_to_act_on() {
    let answer = answered(Some(FinishReason::Stop), Vec::new());

    assert_eq!(
        AnswerVerdict::of(&answer, &[], VisionMode::Required, None),
        AnswerVerdict::Unusable(UnusableAnswer::MissingRequiredVisionCall)
    );
}

#[test]
fn recoverys_last_word_asking_for_tools_ends_on_the_blocked_action() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![a_call("c1")]);

    let verdict = read(&answer, Some(LastWord::PermissionRecovery));

    assert_eq!(
        verdict,
        AnswerVerdict::LastWordCalledTools(LastWord::PermissionRecovery)
    );
    assert_eq!(verdict.outcome(), Some(PromptOutcome::PermissionRecoveryFallback));
}

#[test]
fn a_wrap_up_asking_for_tools_ends_on_the_step_limit() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![a_call("c1")]);

    let verdict = read(&answer, Some(LastWord::StepLimitWrapUp));

    assert_eq!(verdict, AnswerVerdict::LastWordCalledTools(LastWord::StepLimitWrapUp));
    assert_eq!(verdict.outcome(), Some(PromptOutcome::StepLimit));
}

#[test]
fn two_calls_claiming_one_identity_are_refused_rather_than_run() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![a_call("c1"), a_call("c1")]);

    let verdict = read(&answer, None);

    assert_eq!(verdict, AnswerVerdict::Refused(RefusedCalls::DuplicateIdentity));
    assert_eq!(verdict.outcome(), Some(PromptOutcome::DuplicateToolIdentity));
}

#[test]
fn a_turn_out_of_recovery_room_is_told_so_before_its_calls_are_inspected() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![a_call("c1"), a_call("c1")]);

    assert_eq!(
        read(&answer, Some(LastWord::PermissionRecovery)),
        AnswerVerdict::LastWordCalledTools(LastWord::PermissionRecovery),
        "a call it was told not to make is the reason either way"
    );
}

fn said(step: &OpenedStep) -> Vec<&str> {
    step.overlay.messages().iter().filter_map(Message::content).collect()
}

#[test]
fn a_step_lays_out_its_request_with_the_prompt_where_it_says_it_is() {
    let config = a_config(CancelToken::new());
    let job = a_job();
    let mut state = a_state(&config, &job);
    let tracer = Tracer::disabled();

    let step = opened(&config, &mut state, &tracer, &[]).expect("a turn nobody stopped");

    assert_eq!(said(&step), vec!["the machine is in /workspace"]);
    let messages = step.request.messages();
    assert_eq!(
        messages[step.request.current_user_message_index()].content(),
        Some("rename the file")
    );
    assert_eq!(state.last_gateway_message_count, messages.len());
    assert_eq!(state.current_step_index, 1);
}

#[test]
fn a_step_of_a_timed_run_carries_what_it_is_told_about_its_time() {
    let config = a_config(CancelToken::new());
    let job = a_job();
    let mut state = a_state(&config, &job);
    let tracer = Tracer::disabled();
    let told = crate::run_clock::RunClock::new(std::time::Duration::ZERO, std::time::Duration::from_secs(3600))
        .guidance(std::time::Duration::from_secs(50 * 60));

    let step = opened_with_time(&config, &mut state, &tracer, &[], Some(told.clone())).expect("a turn nobody stopped");

    assert!(
        step.request.messages().iter().any(|message| matches!(message,
            Message::User { content, .. } | Message::ToolResult { content, .. } if content.contains(&told)
        )),
        "the request never carried the time note"
    );
}

#[test]
fn a_step_that_recovery_has_no_room_left_for_is_told_so_before_anything_else() {
    let config = a_config(CancelToken::new());
    let job = a_job();
    let mut state = a_state(&config, &job);
    let tracer = Tracer::disabled();
    let mut suffix = Vec::new();
    for id in ["c1", "c2", "c3"] {
        suffix.extend(denied_round(id));
    }

    let step = opened(&config, &mut state, &tracer, &suffix).expect("a turn nobody stopped");

    assert_eq!(step.opening.last_word, Some(LastWord::PermissionRecovery));
    assert_eq!(said(&step), vec!["the machine is in /workspace"]);
    assert!(step.request.messages().iter().any(|message| matches!(message,
            Message::User { content, .. } | Message::ToolResult { content, .. } if content.contains(PERMISSION_RECOVERY_FINAL_GUIDANCE)
        )));
}

#[test]
fn a_turn_stopped_between_steps_does_not_spend_a_request_finding_out() {
    let cancel = CancelToken::new();
    let config = a_config(cancel.clone());
    let job = a_job();
    let mut state = a_state(&config, &job);
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("interrupt")))
        .with_sink(sink.clone());
    cancel.cancel();

    opened(&config, &mut state, &tracer, &[]).expect_err("a turn the person stopped");

    assert!(sink.written().contains("cancel_observed"));
    assert_eq!(
        state.last_gateway_message_count, 1,
        "a stopped step leaves the count the turn opened with"
    );
}

/// A registry holding one tool of each kind these tests ask about.
fn a_registry() -> Registry {
    let mut registry = Registry::new();
    for one in [
        Described::registered("read_file", ToolActivityKind::Read),
        Described::registered("ask_user_question", ToolActivityKind::Ask),
    ] {
        registry.register(one).expect("distinct names");
    }
    registry
}

fn wrote(content: &str, calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        content: Some(content.to_owned()),
        finish_reason: Some(FinishReason::Length),
        tool_calls: calls,
        ..ProviderCompletion::default()
    }
}

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("agent")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn summary() -> TurnSummaryAccumulator {
    TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "rename the file")
}

#[derive(Debug, Default)]
struct Recorded {
    finalized: Vec<(TurnId, TurnPresentationOutcome)>,
    propagated: Vec<HistoryTurn>,
}

#[derive(Default)]
struct Sink {
    recorded: Mutex<Recorded>,
}

impl Sink {
    fn recorded(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().expect("an unpoisoned log")
    }
}

#[async_trait(?Send)]
impl TurnClosing for Sink {
    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.recorded().finalized.push((turn, outcome));
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.recorded().propagated.push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

#[derive(Default)]
struct Said {
    emitted: Mutex<Vec<String>>,
}

impl Said {
    fn shown(&self) -> String {
        self.emitted.lock().expect("an unpoisoned log").concat()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Said {
    async fn push_text(&self, emission: TextEmission) {
        self.emitted
            .lock()
            .expect("an unpoisoned log")
            .push(emission.text().to_owned());
    }
}

/// What the history was left holding when a blocked answer ended the turn.
fn ended_on_a_blocked_answer(retained: Option<&str>) -> (String, Vec<String>, String) {
    let sink = Sink::default();
    let (tracer, log) = traced();
    let said = Said::default();
    let clock = FixedClock::new();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(1), lifecycle);
    let mut stop = CommonStopState {
        retained_candidate: retained.map(str::to_owned),
        ..CommonStopState::default()
    };
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    let answer = wrote("as far as I got", vec![a_call("c1")]);

    block_on(finish_length_limited_turn(
        LengthLimitedSeams {
            clock: &clock,
            text: &said,
            tracer: &tracer,
            context: TraceContext::new(),
        },
        &mut finalization,
        &mut stop,
        &summary(),
        &mut finish_trace,
        LengthLimitedAnswer {
            user: UserTurn::new("rename the file"),
            answer: &answer,
            streamed_text_len: 0,
            current_turn_messages: &[],
        },
    ))
    .expect("a turn that could be ended");

    let recorded = sink.recorded();
    assert_eq!(
        recorded.finalized,
        vec![(TurnId::new(1), TurnPresentationOutcome::Failed)]
    );
    let kept = match recorded.propagated.first() {
        Some(HistoryTurn::Assistant(turn)) => turn.assistant.clone(),
        _ => panic!("the history was offered the answer"),
    };
    drop(recorded);
    (kept, vec![said.shown()], log.written())
}

#[test]
fn a_step_that_only_asked_the_person_something_draws_no_block_of_its_own() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![call("c1", "ask_user_question")]);

    let observation = observe_step(&a_registry(), StreamVisibility::default(), &answer);

    assert!(!observation.has_visible_tool_calls);
    assert!(!observation.has_visible_text);
}

#[test]
fn an_answer_of_nothing_but_blank_space_did_not_say_anything() {
    let blank = wrote(" \n\t", Vec::new());
    let spoken = wrote("here you go", Vec::new());

    assert!(!observe_step(&a_registry(), StreamVisibility::default(), &blank).has_visible_text);
    assert!(observe_step(&a_registry(), StreamVisibility::default(), &spoken).has_visible_text);
}

#[test]
fn text_a_person_already_saw_counts_even_when_the_answer_carries_none() {
    let answer = answered(Some(FinishReason::ToolCalls), vec![call("c1", "read_file")]);
    let visibility = StreamVisibility {
        saw_visible_text: true,
        ..StreamVisibility::default()
    };

    let observation = observe_step(&a_registry(), visibility, &answer);

    assert!(observation.has_visible_text);
    assert!(observation.has_visible_tool_calls);
}

#[test]
fn a_steps_rows_are_drawn_in_the_block_it_opened_and_the_next_step_continues_it() {
    let (tracer, log) = traced();
    let mut active = None;
    let mut statuses = ProvisionalToolStatuses::new();
    let answer = answered(Some(FinishReason::ToolCalls), vec![call("c1", "read_file")]);

    settle_presentation_group(
        &tracer,
        TraceContext::new(),
        &mut active,
        &mut statuses,
        TurnId::new(1),
        StepId::new(3),
        observe_step(&a_registry(), StreamVisibility::default(), &answer),
    );

    let group = ToolPresentationGroupId::new(TurnId::new(1), StepId::new(3));
    assert_eq!(statuses.presentation_group(), Some(group));
    assert_eq!(active, Some(group));
    assert!(log.written().contains("anchor_step_id=3 visible_tool_calls=true"));
}

#[test]
fn a_step_that_only_spoke_closes_the_block_the_last_one_left_open() {
    let (tracer, _log) = traced();
    let open = ToolPresentationGroupId::new(TurnId::new(1), StepId::new(2));
    let mut active = Some(open);
    let mut statuses = ProvisionalToolStatuses::new();
    statuses.draw_in(Some(open));

    settle_presentation_group(
        &tracer,
        TraceContext::new(),
        &mut active,
        &mut statuses,
        TurnId::new(1),
        StepId::new(3),
        observe_step(
            &a_registry(),
            StreamVisibility::default(),
            &wrote("here you go", Vec::new()),
        ),
    );

    assert_eq!(active, None, "what the model said ends the block above it");
}

#[test]
fn a_step_the_provider_never_finished_is_not_written_down_as_completed() {
    let (tracer, log) = traced();

    trace_step_completion(&tracer, TraceContext::new(), 0, &answered(None, Vec::new()));

    assert!(log.written().is_empty());
}

#[test]
fn a_completed_step_is_written_down_by_its_place_in_the_turn() {
    let (tracer, log) = traced();

    trace_step_completion(
        &tracer,
        TraceContext::new(),
        0,
        &wrote("here you go", vec![a_call("c1")]),
    );

    let written = log.written();
    assert!(written.contains("step completion step=1 content_bytes=11 tool_calls=1"));
    assert!(written.contains("assistant_completion"));
}

#[test]
fn an_answer_cut_off_mid_call_ends_on_how_far_it_got_and_why_it_stopped() {
    let (kept, shown, log) = ended_on_a_blocked_answer(None);

    assert!(kept.starts_with("as far as I got"));
    assert!(
        kept.len() > "as far as I got".len(),
        "the history keeps the blocker beside the answer"
    );
    assert!(shown.concat().contains("as far as I got"));
    assert!(log.contains("provider_completion_blocked"));
    assert!(log.contains("finish_reason=length tool_calls=1"));
}

#[test]
fn an_answer_already_settled_stays_in_front_of_the_one_that_was_cut_off() {
    let (kept, _shown, _log) = ended_on_a_blocked_answer(Some("the earlier answer"));

    assert!(kept.starts_with("the earlier answer\n"));
    assert!(kept.contains("as far as I got"));
}

#[test]
fn recoverys_last_word_that_said_nothing_ends_the_turn_on_the_block() {
    let mut silent = SilentAsks::new();

    let ending = SilentStepEnding::of(
        &mut silent,
        "  ",
        Disposition::Completed,
        Some(LastWord::PermissionRecovery),
        true,
        true,
    );

    assert_eq!(
        ending,
        SilentStepEnding::LastWordFellThrough(LastWord::PermissionRecovery)
    );
}

#[test]
fn recoverys_last_word_that_said_something_is_the_answer_the_turn_ends_on() {
    let mut silent = SilentAsks::new();

    let ending = SilentStepEnding::of(
        &mut silent,
        "I cannot do that",
        Disposition::Completed,
        Some(LastWord::PermissionRecovery),
        true,
        true,
    );

    assert_eq!(ending, SilentStepEnding::Settles);
}

#[test]
fn a_due_report_that_said_nothing_is_asked_for_once_more_and_only_once() {
    let mut silent = SilentAsks::new();

    assert_eq!(
        SilentStepEnding::of(
            &mut silent,
            "",
            Disposition::Completed,
            Some(LastWord::ReportDue),
            true,
            true
        ),
        SilentStepEnding::LastWordAskedAgain(LastWord::ReportDue)
    );
    assert_eq!(
        SilentStepEnding::of(
            &mut silent,
            "",
            Disposition::Completed,
            Some(LastWord::ReportDue),
            true,
            true
        ),
        SilentStepEnding::LastWordFellThrough(LastWord::ReportDue)
    );
}

#[test]
fn a_due_report_with_no_step_left_is_not_asked_again() {
    let mut silent = SilentAsks::new();

    assert_eq!(
        SilentStepEnding::of(
            &mut silent,
            "",
            Disposition::Completed,
            Some(LastWord::ReportDue),
            false,
            true
        ),
        SilentStepEnding::LastWordFellThrough(LastWord::ReportDue)
    );
}

#[test]
fn a_wrap_up_that_said_nothing_is_not_asked_again() {
    let mut silent = SilentAsks::new();

    assert_eq!(
        SilentStepEnding::of(
            &mut silent,
            "",
            Disposition::Completed,
            Some(LastWord::StepLimitWrapUp),
            true,
            true
        ),
        SilentStepEnding::LastWordFellThrough(LastWord::StepLimitWrapUp)
    );
}

#[test]
fn a_model_that_worked_in_silence_is_asked_what_it_did_once() {
    let mut silent = SilentAsks::new();

    assert_eq!(
        SilentStepEnding::of(&mut silent, "", Disposition::Completed, None, true, true),
        SilentStepEnding::AsksForAnAccount
    );
    assert_eq!(
        SilentStepEnding::of(&mut silent, "", Disposition::Completed, None, true, true),
        SilentStepEnding::Settles,
        "a turn that keeps asking the same thing is a turn that never ends"
    );
}

#[test]
fn a_model_that_worked_in_silence_with_no_step_left_is_not_asked_what_it_did() {
    let mut silent = SilentAsks::new();

    let ending = SilentStepEnding::of(&mut silent, "", Disposition::Completed, None, false, true);

    assert_eq!(ending, SilentStepEnding::Settles);
}

#[test]
fn a_step_the_provider_cut_short_is_not_asked_for_an_account() {
    let mut silent = SilentAsks::new();

    let ending = SilentStepEnding::of(&mut silent, "", Disposition::LengthLimited, None, true, true);

    assert_eq!(ending, SilentStepEnding::Settles);
}

#[test]
fn a_step_is_judged_on_what_the_person_saw_before_what_the_answer_carried() {
    let answer = wrote("the whole answer", Vec::new());

    assert_eq!(answer_so_far("as far as I got", &answer), "as far as I got");
    assert_eq!(answer_so_far("", &answer), "the whole answer");
    assert_eq!(answer_so_far("", &answered(None, Vec::new())), "");
}

/// A store that keeps every checkpoint it is handed.
#[derive(Default)]
struct Kept {
    checkpoints: Mutex<Vec<RecoveryCheckpoint>>,
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Kept {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        self.checkpoints.lock().expect("an unpoisoned log").push(checkpoint);
        Ok(())
    }
}

/// An answer holding its rendering back until somebody asks for it.
#[derive(Default)]
struct Waiting {
    flushes: usize,
    rows: ProvisionalToolStatuses,
}

#[async_trait(?Send)]
impl PendingAnswer for Waiting {
    async fn flush(&mut self) {
        self.flushes += 1;
    }

    fn rows(&mut self) -> &mut ProvisionalToolStatuses {
        &mut self.rows
    }
}

/// Whatever the turn is showing in place of its stream.
#[derive(Default)]
struct Screen {
    shown: Mutex<Vec<RouteRecoveryStatus>>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.shown.lock().expect("an unpoisoned log").push(status);
    }

    async fn clear(&self) {
        unreachable!("a turn that has ended does not take its own line down");
    }
}

fn diagnosed(statuses: &[RouteRecoveryStatus]) -> Vec<ModelFailureDiagnostic> {
    statuses
        .iter()
        .filter_map(|status| match &status.kind {
            RouteRecoveryKind::TerminalProviderError(paused) => paused.diagnostic.clone(),
            _ => None,
        })
        .collect()
}

/// What a turn that stopped short of spending a request left behind.
fn held(
    plan: &mut TurnRecoveryPlan,
    pause_requested: bool,
    latest_diagnostic: Option<ModelFailureDiagnostic>,
) -> (Vec<RecoveryCheckpoint>, Vec<RouteRecoveryStatus>) {
    let hold = AttemptHold::of(pause_requested, plan).expect("a turn with a reason to hold");
    let store = Kept::default();
    let sink = Sink::default();
    let (tracer, _log) = traced();
    let clock = FixedClock::new();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(1), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    let mut answer = Waiting::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    block_on(hold_before_attempt(
        PauseSeams {
            checkpoints: Some(&store),
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::new(),
            answer: &mut answer,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        plan,
        InterruptedTurn {
            turn_id: NonZeroU64::new(1).expect("one"),
            user: UserTurn::new("rename the file"),
            current_turn_messages: &[],
        },
        HeldTurn {
            hold,
            assistant_source: "as far as I got".to_owned(),
            route: RecoveryRoute::new(
                ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
                false,
                false,
            ),
            latest_diagnostic,
        },
    ))
    .expect("a turn that could hold");

    assert_eq!(
        sink.recorded().finalized,
        vec![(TurnId::new(1), TurnPresentationOutcome::Paused)],
        "a turn that holds is ended as held rather than left open"
    );
    assert_eq!(
        answer.flushes, 1,
        "what was already written is put in front of a person before the turn stops"
    );
    let checkpoints = store.checkpoints.lock().expect("an unpoisoned log").clone();
    let statuses = screen.shown.lock().expect("an unpoisoned log").clone();
    (checkpoints, statuses)
}

#[test]
fn a_person_asking_a_turn_to_hold_is_answered_before_its_budget_is_looked_at() {
    let mut plan = TurnRecoveryPlan::fresh(false, 3);
    plan.attempt = plan.attempt_limit;

    assert_eq!(AttemptHold::of(true, &plan), Some(AttemptHold::Asked));
}

#[test]
fn a_turn_with_a_request_left_to_spend_goes_on_and_spends_it() {
    let plan = TurnRecoveryPlan::fresh(false, 3);

    assert_eq!(AttemptHold::of(false, &plan), None);
}

#[test]
fn a_turn_that_has_spent_every_request_holds_rather_than_asking_again() {
    let mut plan = TurnRecoveryPlan::fresh(false, 3);
    plan.attempt = plan.attempt_limit;

    assert_eq!(AttemptHold::of(false, &plan), Some(AttemptHold::OutOfRequests));
}

#[test]
fn a_turn_out_of_requests_is_written_down_as_having_run_out_of_them() {
    let mut plan = TurnRecoveryPlan::fresh(false, 3);
    plan.attempt = plan.attempt_limit;

    let (checkpoints, statuses) = held(&mut plan, false, None);

    assert_eq!(plan.cause, FailureCause::RequestLimitReached);
    assert_eq!(plan.strategy, Some(Strategy::Pause));
    let checkpoint = checkpoints.first().expect("one checkpoint");
    assert_eq!(checkpoint.cause, ModelRecoveryCause::RequestLimitReached);
    assert_eq!(checkpoint.action, ModelRecoveryAction::Paused);
    assert_eq!(
        diagnosed(&statuses),
        vec![default_recovery_diagnostic(FailureCause::RequestLimitReached)],
        "a turn out of requests says so rather than repeating the last provider failure"
    );
}

#[test]
fn a_turn_a_person_stopped_keeps_the_trouble_it_was_already_dealing_with() {
    let mut plan = TurnRecoveryPlan::fresh(false, 3);
    plan.cause = FailureCause::RateLimited;
    let latest = ModelFailureDiagnostic::new("the provider is holding us off");

    let (checkpoints, statuses) = held(&mut plan, true, Some(latest.clone()));

    assert_eq!(plan.cause, FailureCause::RateLimited);
    assert_eq!(plan.strategy, Some(Strategy::Pause));
    assert_eq!(
        checkpoints.first().expect("one checkpoint").cause,
        ModelRecoveryCause::RateLimited
    );
    assert_eq!(
        diagnosed(&statuses),
        vec![latest],
        "the last thing the provider said is what a person is shown"
    );
}
