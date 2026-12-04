use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;

use trogonai_harness_gateway::{CallOrigin, ModelPurpose, PENDING_TOOL_REVIEW_RESULT};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedFailure, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_permissions::REVIEW_TOOL_NAME;
use trogonai_harness_permissions::classification::{
    Action, Decision, ProvenBindings, ReviewOrigin, ReviewTurnContext, Risk, ToolAction, ToolSchema,
};
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_permissions::review_prompt::MAX_CONTEXT_BYTES;
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_types::chat::{Message, ToolCall};
use trogonai_harness_types::{Credential, CredentialSource, FinishReason, ModelId, ToolCallId, ToolName};

use super::*;
use std::future::Future;
use std::task::{Context, Poll};
use trogonai_harness_host::memory::SequentialEntropy;
use trogonai_harness_telemetry::{
    CapturingTelemetrySink, ModelCallFailure, ModelPurpose as SpanPurpose, TelemetryRecord,
};

struct Turn {
    model: ModelId,
    pending: Message,
    target: ToolCallId,
    targets: CallTargets,
    tool: ToolName,
    arguments: String,
    root: String,
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a non-empty call id"),
        ToolName::new("write_file").expect("a non-empty tool name"),
        "{\"path\":\"notes.md\"}".to_owned(),
    )
}

fn turn() -> Turn {
    Turn {
        model: ModelId::new("openai/gpt-test").expect("a non-empty model id"),
        pending: Message::assistant(
            Some("I will write the file and then read it back.".to_owned()),
            vec![call("first"), call("second")],
        ),
        target: ToolCallId::new("second").expect("a non-empty call id"),
        targets: CallTargets::one(TargetRole::Target, CallTarget::new("notes.md")),
        tool: ToolName::new("write_file").expect("a non-empty tool name"),
        arguments: "{\"path\":\"notes.md\"}".to_owned(),
        root: "Write my notes down.".to_owned(),
    }
}

fn request(turn: &Turn) -> ReviewRequest<'_> {
    ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &turn.model,
            pending_assistant: &turn.pending,
            target_call_id: &turn.target,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: &turn.root,
            calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &turn.targets,
        action: Action::Tool(ToolAction {
            tool_name: &turn.tool,
            arguments_json: &turn.arguments,
            schema: ToolSchema::NotNeeded,
        }),
    }
}

#[test]
fn a_reviewer_is_shown_the_one_call_it_is_asked_about_and_not_the_prose_around_it() {
    let turn = turn();
    let (asked, _) = review_request(&request(&turn), default_model()).expect("a turn one call can be reviewed in");

    assert_eq!(asked.model, default_model());
    assert_eq!(asked.tool_choice, ToolChoice::Required);
    assert_eq!(asked.options.max_output_tokens, Some(MAX_OUTPUT_TOKENS));
    assert_eq!(asked.tools.len(), 1);
    assert_eq!(asked.tools[0].name.as_str(), REVIEW_TOOL_NAME);

    assert_eq!(asked.messages.len(), 4);
    let Message::User { content, .. } = &asked.messages[0] else {
        panic!("the first message names the review view");
    };
    assert_eq!(content, "review_context_kind: normal\n");
    let Message::Assistant {
        content, tool_calls, ..
    } = &asked.messages[1]
    else {
        panic!("the call under review is forwarded as the answer that asked for it");
    };
    assert_eq!(*content, None);
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, turn.target);
    let Message::ToolResult { content, .. } = &asked.messages[2] else {
        panic!("the call under review is answered as pending");
    };
    assert_eq!(content, PENDING_TOOL_REVIEW_RESULT);
    assert!(matches!(asked.messages[3], Message::System { .. }));
}

#[test]
fn a_turn_that_names_no_call_to_review_is_not_put_to_a_reviewer() {
    let mut turn = turn();
    turn.pending = Message::assistant(Some("Nothing to do.".to_owned()), Vec::new());
    assert_eq!(
        review_request(&request(&turn), default_model()).err(),
        Some(UnaskableReviewError::NotOneCall)
    );
}

#[test]
fn a_review_of_a_call_the_answer_never_made_is_not_put_to_a_reviewer() {
    let mut turn = turn();
    turn.target = ToolCallId::new("third").expect("a non-empty call id");
    assert_eq!(
        review_request(&request(&turn), default_model()).err(),
        Some(UnaskableReviewError::NotOneCall)
    );
}

#[test]
fn a_reviewer_that_would_be_shown_part_of_an_action_is_not_asked_about_it() {
    let mut turn = turn();
    turn.arguments = "{}".to_owned();
    let trusted = RootUserContext::parse("current_request: Write my notes down.\n")
        .expect("a canonical trusted context")
        .to_string();
    let review_turn = ReviewTurnContext {
        model: &turn.model,
        pending_assistant: &turn.pending,
        target_call_id: &turn.target,
        origin: ReviewOrigin::Root,
        review_attempt_available: true,
        trusted_root_context: &trusted,
        current_turn_untrusted_messages: &[],
        current_root_request: &turn.root,
        calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
    };
    let request = ReviewRequest {
        review_turn,
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &turn.targets,
        action: Action::Tool(ToolAction {
            tool_name: &turn.tool,
            arguments_json: &turn.arguments,
            schema: ToolSchema::Unavailable,
        }),
    };
    assert_eq!(
        review_request(&request, default_model()).err(),
        Some(UnaskableReviewError::PartialEvidence)
    );
}

#[test]
fn a_question_larger_than_trogonai_will_ask_is_not_asked() {
    let mut turn = turn();
    let arguments = format!(
        "{{\"path\":\"notes.md\",\"content\":\"{}\"}}",
        "x".repeat(MAX_REVIEW_PACKET_BYTES)
    );
    let id = turn.target.clone();
    let name = turn.tool.clone();
    turn.pending = Message::assistant(None, vec![ToolCall::local(id, name, arguments.clone())]);
    turn.arguments = arguments;
    turn.root = "x".repeat(MAX_CONTEXT_BYTES);
    let Err(UnaskableReviewError::TooLarge { bytes }) = review_request(&request(&turn), default_model()) else {
        panic!("a review of a call that says more than trogonai will ask outgrows the packet");
    };
    assert!(bytes > MAX_REVIEW_PACKET_BYTES);
}

#[test]
fn an_ordinary_review_fits_in_the_packet_trogonai_will_ask() {
    let turn = turn();
    let (asked, bytes) = review_request(&request(&turn), default_model()).expect("an ordinary review fits");
    assert!(bytes <= MAX_REVIEW_PACKET_BYTES);
    assert_eq!(bytes, request_body(&asked).expect("encodes").len());
}

const ANSWER: &str = r#"{"decision":"clear","rationale":"the human asked for exactly this"}"#;
const UNREADABLE: &str = r#"{"decision":"allow"}"#;

fn default_model() -> ModelId {
    ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).expect("the review model")
}

/// One turn a scripted provider serves.
enum Step {
    /// Never answers.
    Stall,
    /// Takes this long on the test clock, then streams these events.
    Answer(Duration, Vec<Result<StreamEvent, ProviderError>>),
}

fn finished(completion: ProviderCompletion) -> Result<StreamEvent, ProviderError> {
    Ok(StreamEvent::Finished(Box::new(completion)))
}

fn answer(completion: ProviderCompletion) -> Step {
    Step::Answer(Duration::ZERO, vec![finished(completion)])
}

/// A failure another attempt might survive.
fn transient() -> Step {
    Step::Answer(
        Duration::ZERO,
        vec![Err(ProviderError::RateLimited { retry_after: None })],
    )
}

/// A failure another attempt would meet the same way.
fn permanent() -> Step {
    Step::Answer(
        Duration::ZERO,
        vec![Err(ProviderError::Unauthorized("refused".to_owned()))],
    )
}

/// A provider that serves each turn from a script, on a test clock, and
/// keeps what it was asked and when.
struct Scripted {
    clock: FixedClock,
    steps: Mutex<VecDeque<Step>>,
    sent_at: Mutex<Vec<Duration>>,
    asked: Mutex<Vec<ProviderRequest>>,
}

impl Scripted {
    fn sent_at(&self) -> Vec<Duration> {
        self.sent_at.lock().expect("send log lock").clone()
    }

    fn asked(&self) -> Vec<ProviderRequest> {
        self.asked.lock().expect("request log lock").clone()
    }
}

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(
        &self,
        request: ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, ProviderError> {
        self.sent_at.lock().expect("send log lock").push(self.clock.elapsed());
        self.asked.lock().expect("request log lock").push(request);
        let step = self
            .steps
            .lock()
            .expect("step lock")
            .pop_front()
            .expect("one configured step per send");
        match step {
            Step::Stall => futures_util::future::pending().await,
            Step::Answer(taking, events) => {
                self.clock.advance(taking);
                Ok(Box::pin(futures_util::stream::iter(events)))
            }
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn fixed_timing() -> ReviewTiming {
    let clock = FixedClock::new();
    ReviewTiming::new(Arc::new(clock.clone()), Arc::new(FixedTimer::on(clock)))
}

/// A reviewer on its own clock, putting reviews to `model` through a
/// provider that follows `steps`.
struct Rig {
    clock: FixedClock,
    serving: Arc<Scripted>,
    reviewer: ProviderReviewer,
}

fn rig_with(steps: impl IntoIterator<Item = Step>, model: ReviewerModel, tracer: Tracer) -> Rig {
    let clock = FixedClock::new();
    let serving = Arc::new(Scripted {
        clock: clock.clone(),
        steps: Mutex::new(steps.into_iter().collect()),
        sent_at: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
    });
    let reviewer = ProviderReviewer::new(
        Arc::clone(&serving) as Arc<dyn StreamProvider>,
        model,
        Arc::new(tracer),
        ReviewTiming::new(Arc::new(clock.clone()), Arc::new(FixedTimer::on(clock.clone()))),
    );
    Rig {
        clock,
        serving,
        reviewer,
    }
}

fn rig(steps: impl IntoIterator<Item = Step>) -> Rig {
    rig_with(steps, ReviewerModel::Named(default_model()), Tracer::disabled())
}

impl Rig {
    fn review(&self, turn: &Turn) -> Option<Verdict> {
        futures_executor::block_on(self.reviewer.review(&request(turn)))
    }

    fn sends(&self) -> usize {
        self.serving.sent_at().len()
    }
}

fn traced(steps: impl IntoIterator<Item = Step>) -> (Rig, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(PERMISSION_TRACE_SCOPE)))
        .with_sink(sink.clone());
    (rig_with(steps, ReviewerModel::Named(default_model()), tracer), sink)
}

fn answered(arguments_json: &str) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![ToolCall::local(
            ToolCallId::new("verdict").expect("a non-empty call id"),
            ToolName::new(REVIEW_TOOL_NAME).expect("a non-empty tool name"),
            arguments_json.to_owned(),
        )],
        ..ProviderCompletion::default()
    }
}

#[test]
fn an_answer_in_the_agreed_shape_is_the_verdict() {
    let rig = rig([answer(answered(ANSWER))]);
    let verdict = rig.review(&turn()).expect("an answer in the agreed shape");

    assert_eq!(verdict.decision, Decision::Clear);
    assert_eq!(verdict.risk, Risk::Low);
    assert_eq!(rig.sends(), 1);
}

#[test]
fn every_way_a_send_can_fail_is_the_same_absence_of_a_verdict() {
    for steps in [
        vec![transient(), transient()],
        vec![permanent()],
        vec![Step::Stall, Step::Stall],
    ] {
        assert_eq!(rig(steps).review(&turn()), None);
    }
}

#[test]
fn a_transient_transport_failure_retries_once_and_can_recover() {
    for first in [transient(), Step::Stall] {
        let rig = rig([first, answer(answered(ANSWER))]);

        let verdict = rig.review(&turn()).expect("the second transport attempt recovered");

        assert_eq!(verdict.decision, Decision::Clear);
        assert_eq!(rig.sends(), 2);
    }
}

#[test]
fn every_request_a_review_sends_is_journaled_against_the_turn_that_asked() {
    let rig = rig([Step::Stall, answer(answered(UNREADABLE)), answer(answered(ANSWER))]);
    let journal = crate::compaction_trace::SessionTraceJournal::new(crate::diagnostics::SessionDiagnostics::new());
    let origin = CallOrigin {
        turn: std::num::NonZeroU64::new(7),
        step: std::num::NonZeroU64::new(2),
        subagent: None,
    };
    let reviews = crate::step_journal::StepJournal::new(&*journal, &rig.clock, origin);
    let turn = turn();
    let mut asked = request(&turn);
    asked.review_turn.calls = ReviewCalls::recorded_in(&reviews);

    futures_executor::block_on(rig.reviewer.review(&asked)).expect("the third request answers");

    let calls = journal.lock().network_calls().to_vec();
    assert_eq!(
        calls.iter().map(|call| call.attempt()).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|call| call.purpose() == Some(ModelPurpose::PermissionReview) && call.origin() == origin),
        "{calls:?}"
    );
    assert_eq!(
        calls[0].failure().map(trogonai_harness_text::Capped::text),
        Some("cancelled"),
        "the stalled request was sent and then given up on"
    );
    assert!(!calls[1].is_error() && !calls[2].is_error(), "{calls:?}");
}

#[test]
fn every_request_a_review_sends_is_reported_as_a_permission_review_span() {
    let rig = rig([Step::Stall, answer(answered(ANSWER))]);
    let sink = Arc::new(CapturingTelemetrySink::new());
    let session = crate::turn_telemetry::SessionTelemetry::new(
        sink.clone(),
        Arc::new(SequentialEntropy::new()),
        Arc::new(FixedClock::new()),
    );
    let turn_telemetry = session.turn(std::num::NonZeroU64::new(7).unwrap(), None);
    let journal = crate::compaction_trace::SessionTraceJournal::new(crate::diagnostics::SessionDiagnostics::new());
    let origin = CallOrigin {
        turn: std::num::NonZeroU64::new(7),
        step: std::num::NonZeroU64::new(2),
        subagent: None,
    };
    let reviews = crate::step_journal::StepJournal::new(&*journal, &rig.clock, origin).reported_to(&turn_telemetry);
    let turn = turn();
    let mut asked = request(&turn);
    asked.review_turn.calls = ReviewCalls::recorded_in(&reviews);

    futures_executor::block_on(rig.reviewer.review(&asked)).expect("the second request answers");

    let records = sink.records();
    let calls: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            TelemetryRecord::ModelCall(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 2, "{records:?}");
    assert!(
        calls
            .iter()
            .all(|call| call.purpose == SpanPurpose::PermissionReview && call.scope.step == origin.step),
        "{calls:?}"
    );
    assert_eq!(calls.iter().map(|call| call.attempt).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(calls[0].failure, Some(ModelCallFailure::Cancelled));
    assert_eq!(calls[1].failure, None);
}

#[test]
fn transport_retry_and_format_recovery_have_separate_budgets() {
    let rig = rig([transient(), answer(answered(UNREADABLE)), answer(answered(ANSWER))]);

    let verdict = rig
        .review(&turn())
        .expect("format recovery remains after the transport retry");

    assert_eq!(verdict.decision, Decision::Clear);
    assert_eq!(rig.sends(), 3);
}

#[test]
fn a_stalled_send_times_out_and_its_retry_gets_a_fresh_window() {
    let rig = rig([Step::Stall, answer(answered(ANSWER))]);
    let verdict = rig.review(&turn()).expect("the retry answers inside its own window");
    assert_eq!(verdict.decision, Decision::Clear);
    assert_eq!(rig.serving.sent_at(), vec![Duration::ZERO, REVIEW_TIMEOUT]);
}

#[test]
fn a_review_that_never_answers_gives_up_after_two_windows() {
    let rig = rig([Step::Stall, Step::Stall]);
    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 2);
    assert_eq!(rig.clock.elapsed(), REVIEW_TIMEOUT * 2);
}

#[test]
fn a_stalled_send_is_not_made_again_when_its_provider_says_to_stop() {
    let mut rig = rig([Step::Stall]);
    rig.reviewer = rig.reviewer.following(UnknownOutcome::Stop);
    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 1);
}

#[test]
fn a_rate_limited_send_is_made_again_even_when_its_provider_says_to_stop() {
    let mut rig = rig([transient(), answer(answered(ANSWER))]);
    rig.reviewer = rig.reviewer.following(UnknownOutcome::Stop);
    assert!(rig.review(&turn()).is_some());
    assert_eq!(rig.sends(), 2);
}

#[test]
fn a_malformed_answer_retries_inside_its_window_and_a_stall_there_still_gets_one_fresh_window() {
    let spent = Duration::from_secs(20);
    let rig = rig([
        Step::Answer(spent, vec![finished(answered(UNREADABLE))]),
        Step::Stall,
        answer(answered(ANSWER)),
    ]);
    let verdict = rig.review(&turn()).expect("the transport retry still answers");
    assert_eq!(verdict.decision, Decision::Clear);
    assert_eq!(
        rig.serving.sent_at(),
        vec![Duration::ZERO, spent, REVIEW_TIMEOUT],
        "the malformed retry kept the first window, the stall then opened the only fresh one"
    );
}

#[test]
fn each_attempt_tells_the_provider_how_long_it_has_and_that_the_review_retries() {
    let spent = Duration::from_secs(20);
    let rig = rig([
        Step::Answer(spent, vec![finished(answered(UNREADABLE))]),
        answer(answered(ANSWER)),
    ]);
    rig.review(&turn()).expect("the format retry answers");

    let asked = rig.serving.asked();
    let deadlines: Vec<_> = asked.iter().map(|asked| asked.options.deadline).collect();
    assert_eq!(
        deadlines,
        vec![Some(REVIEW_TIMEOUT), Some(REVIEW_TIMEOUT - spent)],
        "the format retry is told only what is left of its window"
    );
    assert!(asked.iter().all(|asked| asked.options.retries == AttemptOwner::Agent));
}

#[test]
fn a_review_never_opens_a_third_window() {
    let rig = rig([
        Step::Stall,
        Step::Answer(Duration::from_secs(5), vec![finished(answered(UNREADABLE))]),
        Step::Stall,
    ]);
    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 3);
    assert_eq!(rig.clock.elapsed(), REVIEW_TIMEOUT * 2);
}

#[test]
fn a_permanent_transport_failure_is_never_retried() {
    let rig = rig([permanent()]);
    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 1);
}

#[test]
fn an_answer_trogonai_cannot_read_is_no_verdict() {
    let rig = rig([answer(answered(UNREADABLE)), answer(answered(UNREADABLE))]);
    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 2, "one format retry, then a person is asked");
}

#[test]
fn a_question_trogonai_will_not_ask_is_never_sent() {
    let rig = rig([]);
    let mut turn = turn();
    turn.pending = Message::assistant(Some("Nothing to do.".to_owned()), Vec::new());
    assert_eq!(rig.review(&turn), None);
    assert_eq!(rig.sends(), 0);
}

#[test]
fn a_review_says_in_the_trace_what_it_asked_and_what_it_refused_to_ask() {
    let (rig, sink) = traced([answer(answered(ANSWER))]);
    rig.review(&turn()).expect("a verdict");
    let written = sink.written();
    assert!(written.contains("event=auto_review_compose_start origin=root view=normal"));
    assert!(written.contains("pending_calls=2"));
    assert!(written.contains("trusted_root_bytes=0"));
    assert!(written.contains("event=auto_review_compose_result result=ready"));
    assert!(written.contains("event=auto_review_send attempt=1 max_attempts=3"));

    let (rig, sink) = traced([]);
    let mut turn = turn();
    turn.pending = Message::assistant(Some("Nothing to do.".to_owned()), Vec::new());
    assert_eq!(rig.review(&turn), None);
    let written = sink.written();
    assert!(written.contains("result=invalid_context"));
    assert!(!written.contains("event=auto_review_send"));
}

#[test]
fn a_review_is_a_turn_through_the_routes_own_provider() {
    let named = ModelId::new("route/reviewer").expect("a model id");
    let rig = rig_with(
        [Step::Answer(
            Duration::ZERO,
            vec![
                Ok(StreamEvent::Content("thinking".to_owned())),
                finished(answered(ANSWER)),
            ],
        )],
        ReviewerModel::Named(named.clone()),
        Tracer::disabled(),
    );

    let verdict = rig.review(&turn()).expect("the provider's answer is the verdict");

    assert_eq!(verdict.decision, Decision::Clear);
    let asked = rig.serving.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].model, named);
    assert_eq!(asked[0].tool_choice, ToolChoice::Required);
    assert_eq!(asked[0].tools[0].name.as_str(), REVIEW_TOOL_NAME);
}

#[test]
fn a_route_without_a_reviewer_model_reviews_on_the_turns_own_model() {
    let rig = rig_with([answer(answered(ANSWER))], ReviewerModel::TurnModel, Tracer::disabled());
    let turn = turn();

    rig.review(&turn).expect("a verdict");

    assert_eq!(rig.serving.asked()[0].model, turn.model);
}

#[test]
fn a_verdict_cut_off_at_the_output_limit_is_not_trusted() {
    let cut = || {
        answer(ProviderCompletion {
            finish_reason: Some(FinishReason::Length),
            ..answered(ANSWER)
        })
    };
    let rig = rig([cut(), cut()]);

    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 2, "read as a malformed answer: one retry");
}

#[test]
fn a_stream_that_ends_without_finishing_is_retried_once() {
    let partial = || Step::Answer(Duration::ZERO, vec![Ok(StreamEvent::Content("partial".to_owned()))]);
    let rig = rig([partial(), partial()]);

    assert_eq!(rig.review(&turn()), None);
    assert_eq!(rig.sends(), 2);
}

#[derive(Clone)]
struct SilentTransport;

#[async_trait]
impl trogonai_harness_host::HttpTransport for SilentTransport {
    async fn send(
        &self,
        _request: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        Err(trogonai_harness_host::HttpError::Transport {
            message: "route composition tests never send".to_owned(),
            possibly_delivered: false,
        })
    }
}

fn review_credential() -> SelectedCredential {
    SelectedCredential::new(
        Credential::new("subscription-token").expect("a non-empty token"),
        CredentialSource::ChatgptSubscription,
    )
}

struct PendingTimer;

#[async_trait]
impl trogonai_harness_host::Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

/// A route's real provider, fed a body that never finishes, settles the
/// gate: at the end of two windows, of one when the provider says not to send
/// again, or at once when the turn is cancelled.
fn assert_production_gate_settles(provider: impl Into<AutomaticReviewProvider>, stalled: &[u8], cancelled: bool) {
    let provider = provider.into();
    let reply = || ScriptedReply::new(200).body(stalled).pending_body();
    let sends = match provider.unknown_outcome() {
        UnknownOutcome::Retry if !cancelled => 2,
        UnknownOutcome::Retry | UnknownOutcome::Stop => 1,
    };
    let mut script = ScriptedTransport::new();
    for _ in 0..sends {
        script = script.answering(reply());
    }
    let transport = Arc::new(script);
    let clock = FixedClock::new();
    let timer: Arc<dyn trogonai_harness_host::Timer> = if cancelled {
        Arc::new(PendingTimer)
    } else {
        Arc::new(FixedTimer::on(clock.clone()))
    };
    let credential = SelectedCredential::new(
        Credential::new("host-authority").expect("credential"),
        CredentialSource::HostManaged,
    );
    let tracer = Arc::new(Tracer::disabled());
    let reviewer = automatic_reviewer_for(
        provider,
        Some(&credential),
        Arc::clone(&transport),
        &trogonai_harness_gateway::GatewayEndpoint::production(),
        &gateway_chat(),
        Arc::clone(&tracer),
        ReviewTiming::new(Arc::new(clock.clone()), timer),
    )
    .expect("the route reviews");
    let gate = trogonai_harness_tooling::AutomaticReview {
        reviewer: Some(reviewer.as_ref()),
        tracer: &tracer,
    };
    let turn = turn();
    let request = request(&turn);
    let call = call("second");
    let cancel = CancelToken::new();
    let mut allowed = Box::pin(gate.allowing(&call, &request, &cancel));
    let refused = if cancelled {
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(allowed.as_mut().poll(&mut context).is_pending());
        cancel.cancel();
        match allowed.as_mut().poll(&mut context) {
            Poll::Ready(Err(refused)) => refused,
            other => panic!("a cancelled gate did not settle: {other:?}"),
        }
    } else {
        futures_executor::block_on(allowed).expect_err("a stalled review is refused")
    };
    assert_eq!(
        refused.denial_reason(),
        Some(trogonai_harness_contracts::DenialReason::AutoDenied)
    );
    assert!(refused.auto_review().is_none());
    let waited = if cancelled {
        Duration::ZERO
    } else {
        REVIEW_TIMEOUT * u32::try_from(sends).expect("a small count")
    };
    assert_eq!(clock.elapsed(), waited);
    assert_eq!(transport.sent().len(), sends);
    // A provider bounded by the request's own deadline can give up before
    // it reads the body at all; the others are left waiting on it.
    let read = transport.served_failures();
    assert!(read.is_empty() || read == vec![ScriptedFailure::PendingBody; sends]);
    transport.assert_consumed();
}

const RESPONSES_DELTA: &[u8] =
    b"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"reviewing\"}\n\n";

#[test]
fn the_production_gateway_permission_gate_settles_on_a_stalled_body() {
    for cancelled in [false, true] {
        assert_production_gate_settles(ProviderId::Gateway, b"", cancelled);
    }
}

#[test]
fn the_production_codex_permission_gate_settles_on_a_stalled_body() {
    for cancelled in [false, true] {
        assert_production_gate_settles(ProviderId::Codex, RESPONSES_DELTA, cancelled);
    }
}

#[test]
fn the_production_grok_permission_gate_settles_on_a_stalled_body() {
    for cancelled in [false, true] {
        assert_production_gate_settles(ProviderId::Grok, RESPONSES_DELTA, cancelled);
    }
}

#[test]
fn the_production_configured_permission_gate_settles_on_a_stalled_body() {
    let spec = |unknown_outcome| trogonai_harness_gateway::ConfiguredProviderSpec {
        unknown_outcome,
        min_request_interval: None,
        session_header: None,
        id: "fixture".into(),
        base_url: "https://fixture.example/v1".into(),
        auth: trogonai_harness_gateway::ConfiguredAuth::Bearer,
        protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: trogonai_harness_gateway::ToolChoiceMode::Send,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: Some("fixture/reviewer".into()),
        binding_identity: [0; 32],
        model_metadata: vec![],
    };
    for unknown_outcome in [UnknownOutcome::Retry, UnknownOutcome::Stop] {
        let bundle = trogonai_harness_gateway::bundle(&spec(unknown_outcome));
        for cancelled in [false, true] {
            assert_production_gate_settles(AutomaticReviewProvider::Configured(bundle.clone()), b"", cancelled);
        }
    }
}

fn gateway_chat() -> ReviewBackend {
    ReviewBackend::GatewayChat(default_model())
}

#[test]
fn each_route_reviews_on_its_own_reviewer_model() {
    let backend = gateway_chat();
    let model = |provider: ProviderId| reviewer_model(&provider.into(), &backend);
    assert_eq!(model(ProviderId::Gateway), Some(ReviewerModel::Named(default_model())));
    assert_eq!(
        model(ProviderId::Codex),
        Some(ReviewerModel::Named(
            ModelId::new(trogonai_harness_gateway::REVIEWER_MODEL).expect("model")
        ))
    );
    assert_eq!(
        model(ProviderId::Grok),
        Some(ReviewerModel::Named(
            ModelId::new(trogonai_harness_gateway::xai_grok::REVIEWER_MODEL).expect("model")
        ))
    );
    assert_eq!(
        model(ProviderId::parse("custom").expect("a configured identity")),
        None,
        "an unbound configured identity has no reviewer"
    );
}

#[test]
fn a_jev_backend_has_no_provider_turn_to_review_through() {
    let credential = review_credential();
    let account = trogonai_harness_config::TypeSafeReviewAccount::from_environment(
        &trogonai_harness_host::MapEnvironment::new()
            .with("TYPESAFE_API_KEY", "scripted-typesafe-authority")
            .with("TYPESAFE_BASE_URL", "http://localhost:1234/v1/systemone"),
    )
    .expect("explicit direct authority");
    for backend in [
        ReviewBackend::GatewayEvaluationJev,
        ReviewBackend::DirectTypeSafeJev(account),
    ] {
        assert!(
            automatic_reviewer_for(
                ProviderId::Gateway,
                Some(&credential),
                SilentTransport,
                &trogonai_harness_gateway::GatewayEndpoint::production(),
                &backend,
                Arc::new(Tracer::disabled()),
                fixed_timing(),
            )
            .is_none(),
            "{backend:?} is asked of a person"
        );
    }
}

#[test]
fn a_reviewer_is_composed_for_every_route_that_has_one_and_no_other() {
    let credential = review_credential();
    let endpoint = trogonai_harness_gateway::GatewayEndpoint::production();
    let backend = gateway_chat();

    for provider in [ProviderId::Gateway, ProviderId::Codex, ProviderId::Grok] {
        assert!(
            automatic_reviewer_for(
                provider,
                Some(&credential),
                SilentTransport,
                &endpoint,
                &backend,
                Arc::new(Tracer::disabled()),
                fixed_timing(),
            )
            .is_some(),
            "{provider:?} advertises automatic review"
        );
    }

    assert!(
        automatic_reviewer_for(
            ProviderId::parse("custom").expect("a configured identity"),
            Some(&credential),
            SilentTransport,
            &endpoint,
            &backend,
            Arc::new(Tracer::disabled()),
            fixed_timing(),
        )
        .is_none(),
        "a configured identity without its profile binding cannot send a review"
    );
    assert!(
        automatic_reviewer_for(
            ProviderId::Gateway,
            None,
            SilentTransport,
            &endpoint,
            &backend,
            Arc::new(Tracer::disabled()),
            fixed_timing(),
        )
        .is_none(),
        "a route with no credential has no authority to ask a reviewer with"
    );
}
