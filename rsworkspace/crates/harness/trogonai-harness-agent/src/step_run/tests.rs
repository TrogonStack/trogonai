use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::command_admission::VisionPathExecutionAuthority;
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{ToolCallId, ToolLifecycleEvent};

use super::*;
use std::path::Path;
use trogonai_harness_contracts::{PermissionTarget, is_permission_denied};
use trogonai_harness_subagent::authority::ResolveError;
use trogonai_harness_tooling::command_admission::HumanApprovalProvenance;
use trogonai_harness_tooling::tool_admission::CallPermissionIdentity;
use trogonai_harness_workspace::WorkspaceRoot;

use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::mutation::{
    FileIdentity, FileKind, FileTargetDisposition, PathSpan, PermissionTargetKind, PolicyEvaluatedFileTargets,
    ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor, TraversalDirectory, TraversalScope,
    TraversalState,
};
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_permissions::offer::structured_file_grant_offer;
use trogonai_harness_tooling::command_admission::VisionPathExecutionTarget;
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;
use trogonai_harness_types::TurnId;

use crate::tool_presentation::ToolActionDescriber;

use crate::lifecycle::PreparedToolBlockKind;
use crate::runtime_deps::LiveToolAuthorityDecision;
use crate::runtime_deps::ToolCallValidation;
use crate::tool_batch::tests::{Heard, Rows, batch_recording, markers, preparation, registry, rows};
use crate::tool_contracts::{LiveToolAuthority, SelectedDynamicTool, ToolExecutionStatus};
use crate::tool_preparation::tests::{call as prep_call, candidate, configured, workspace};
use crate::tool_preparation::{
    CallClassifier, CallbackTerminal, ClassifierError, NoClassification, TerminalKind, ToolStatus,
};
use trogonai_harness_permissions::grant::SessionGrants;

/// A host that refuses whatever it is asked about.
struct Refusing;

#[async_trait(?Send)]
impl ToolCallValidator for Refusing {
    async fn validate(&self, _call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailedError> {
        Ok(ToolCallValidation::Failure("no such shape".to_owned()))
    }
}

#[async_trait(?Send)]
impl ToolAvailability for Refusing {
    async fn unavailable(&self, _call: &ToolCall) -> Result<Option<String>, ToolInquiryFailedError> {
        Ok(Some("nothing answers there".to_owned()))
    }
}

/// A classifier that says the call was already made.
struct AlreadyMade;

#[async_trait(?Send)]
impl CallClassifier for AlreadyMade {
    async fn idempotent(&self, _call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(Some(CallbackTerminal {
            model_output: "nothing changed".to_owned(),
            status: ToolStatus::Success,
        }))
    }
}

/// What one run of the admission pass was given and what it settled.
struct Run {
    cancel: CancelToken,
    messages: Vec<Message>,
    validator: Option<Refusing>,
    classified: PreparedCalls,
}

impl Run {
    fn open() -> Self {
        Self {
            cancel: CancelToken::new(),
            messages: Vec::new(),
            validator: None,
            classified: PreparedCalls::default(),
        }
    }

    fn refusing(mut self) -> Self {
        self.validator = Some(Refusing);
        self
    }

    /// Classifies the run's calls the way the step's gate would have.
    fn classifying(mut self, calls: &[ToolCall], classifiers: &dyn CallClassifier) -> Self {
        let cancel = CancelToken::new();
        self.classified = configured(&workspace(), &[], classifiers, &cancel, |config| {
            let mut prepared = PreparedCalls::of(calls.len());
            for (index, one) in calls.iter().enumerate() {
                block_on(prepared.prepare(index, one, config)).expect("the call is classified");
            }
            prepared
        });
        self
    }

    fn admit(&self, sink: &Rows, prepared: &[PreparedToolCall]) -> AdmittedGroup {
        let registry = registry();
        let styles = markers();
        let rows = rows(sink, &registry, &styles);
        let mut statuses = ProvisionalToolStatuses::new();
        let tracer = Tracer::disabled();
        let seams = GroupAdmissionSeams {
            cancel: &self.cancel,
            current_turn_messages: &self.messages,
            advertised_dynamic: &[],
            validator: self.validator.as_ref().map(|one| one as &dyn ToolCallValidator),
            availability: self.validator.as_ref().map(|one| one as &dyn ToolAvailability),
            statuses: &mut statuses,
            rows: &rows,
            output: preparation(),
            tracer: &tracer,
            trace_context: TraceContext::default(),
        };
        block_on(admit_parallel_group(seams, &self.classified, 0, prepared)).expect("a host that answers")
    }
}

fn a_read(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("read_file").expect("a static tool name"),
        r#"{"path":"/w/note.txt"}"#.to_owned(),
    )
}

struct Yields(usize);

impl Future for Yields {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.0 == 0 {
            return Poll::Ready(());
        }
        self.0 -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

fn admitted(outcome: AdmittedGroup) -> ParallelGroup {
    match outcome {
        AdmittedGroup::Admitted(group) => group,
        AdmittedGroup::Stopped(_) => panic!("nothing stopped this run"),
    }
}

fn closed(sink: &Rows) -> Vec<String> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.id.call.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_turn_stopped_between_two_calls_closes_both_and_hands_over_what_was_typed() {
    let sink = Rows::default();
    let heard = Heard::default();
    let registry = registry();
    let styles = markers();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let running = a_read("a-call");
    let queued = a_read("b-call");
    batch.append_permission_feedback(&running.id, &["stop that"]);

    settle_stopped_step(
        StoppedStepSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
        },
        AuthoritativeStart::Published,
        &running,
        &[BatchCall {
            call: &queued,
            precomputed: None,
            start: AuthoritativeStart::Withheld,
            settled: false,
        }],
    )
    .expect("a sink that accepts everything");

    assert_eq!(
        closed(&sink),
        ["a-call", "b-call"],
        "the call the step was in and the one behind it both end"
    );
    assert!(
        batch.pending_feedback().is_empty(),
        "what a person typed is handed over rather than left behind"
    );
}

fn endings(sink: &Rows) -> Vec<ToolOutcomeKind> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.outcome.kind),
            _ => None,
        })
        .collect()
}

/// What the person answering says about every call of a run.
enum Says {
    Yes,
    No(DenialReason),
    ToolRefused(&'static str),
    Unusable,
    Nothing,
}

/// A person answering about a run, who may stop the turn while they answer.
struct Answering<'turn> {
    says: Says,
    asked: Mutex<Vec<String>>,
    stops: Option<&'turn CancelToken>,
}

impl<'turn> Answering<'turn> {
    fn saying(says: Says) -> Self {
        Self {
            says,
            asked: Mutex::new(Vec::new()),
            stops: None,
        }
    }

    fn stopping(mut self, cancel: &'turn CancelToken) -> Self {
        self.stops = Some(cancel);
        self
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no panic held the answers").clone()
    }
}

#[async_trait(?Send)]
impl CallPermission for Answering<'_> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        _change: &'grant CallChange,
        _authority: Option<&ResolvedLiveToolAuthority>,
        _revalidation: Option<&LivePermissionRevalidation<'grant>>,
        _review: Option<ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.asked
            .lock()
            .expect("no panic held the answers")
            .push(call.id.as_str().to_owned());
        if let Some(cancel) = self.stops {
            cancel.cancel();
        }
        match self.says {
            Says::Yes => Ok(PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary)),
            Says::No(reason) => Ok(PermissionOutcome::refused(reason)),
            Says::ToolRefused(message) => Ok(PermissionOutcome::tool_failure(message)),
            Says::Unusable => Ok(PermissionOutcome::admitted(ToolExecutionAuthority::VisionPaths(
                VisionPathExecutionAuthority { targets: Vec::new() },
            ))),
            Says::Nothing => Err(PermissionRequestFailedError::Unavailable(
                "nobody could answer".to_owned(),
            )),
        }
    }
}

/// Asks about a run whose members the admission pass left to be run.
fn dispatched(
    cancel: &CancelToken,
    permission: &dyn CallPermission,
    sink: &Rows,
    group: &mut ParallelGroup,
    prepared: &[PreparedToolCall],
) -> Result<GroupDispatch, GroupDispatchError> {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let mut statuses = ProvisionalToolStatuses::new();
    let tracer = Tracer::disabled();
    let model = trogonai_harness_types::ModelId::new("rust/test1").expect("a model id");
    let seams = GroupDispatchSeams {
        cancel,
        permission,
        review: crate::review_turn::StepReviewTurn {
            root: crate::review_turn::tests::ROOT,
            model: &model,
            messages: &[],
        },
        statuses: &mut statuses,
        rows: &rows,
        output: preparation(),
        tracer: &tracer,
        trace_context: TraceContext::default(),
        identical_failure_escalation: &mut crate::tool_admission::IdenticalFailureEscalationState::default(),
        registry: &registry,
    };
    block_on(dispatchable_group(seams, group, &PreparedCalls::default(), 0, prepared))
}

fn ready(outcome: GroupDispatch) -> Vec<ExecutableCall> {
    match outcome {
        GroupDispatch::Ready(calls) => calls,
        GroupDispatch::Stopped(_) => panic!("nothing stopped this run"),
    }
}

#[test]
fn a_call_a_person_allows_is_sent_to_its_tool() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());

    let outcome =
        dispatched(&cancel, &Answering::saying(Says::Yes), &sink, &mut group, &prepared).expect("a person who answers");

    assert_eq!(
        ready(outcome),
        vec![ExecutableCall {
            index: 0,
            classification_complete: false,
        }]
    );
    assert!(group.runs(0));
}

#[test]
fn a_call_a_person_refuses_never_reaches_its_tool() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());

    let outcome = dispatched(
        &cancel,
        &Answering::saying(Says::No(DenialReason::UserDenied)),
        &sink,
        &mut group,
        &prepared,
    )
    .expect("a person who answers");

    assert!(ready(outcome).is_empty());
    let refused = group.precomputed(0).expect("a refusal the model reads");
    assert!(refused.model_output.contains("tool_permission_denied"));
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Denied]);
}

#[test]
fn grouped_permission_refusals_project_denied_without_dispatch_or_disclosure() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![
        PreparedToolCall::Ready(a_read("a-call")),
        PreparedToolCall::Ready(a_read("b-call")),
    ];
    let mut group = ParallelGroup::of(prepared.len());
    let outcome = dispatched(
        &cancel,
        &Answering::saying(Says::No(DenialReason::UserDenied)),
        &sink,
        &mut group,
        &prepared,
    )
    .unwrap();
    assert!(ready(outcome).is_empty(), "no call is authorized for execution");
    let heard = Heard::default();
    let registry = registry();
    let styles = markers();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    block_on(crate::tool_batch::assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut statuses,
        &recording,
        preparation(),
        &group.rows(&prepared),
        &[],
    ))
    .unwrap();
    assert_eq!(suffix.messages().len(), 2);
    for message in suffix.messages() {
        let Message::ToolResult { content, status, .. } = message else {
            panic!("a tool result")
        };
        assert!(is_permission_denied(content));
        assert_eq!(
            *content,
            trogonai_harness_contracts::PermissionDenied::new(
                ToolName::new("read_file").unwrap(),
                DenialReason::UserDenied
            )
            .to_json()
        );
        assert_eq!(*status, trogonai_harness_types::ToolStatus::Denied);
    }
    assert_eq!(endings(&sink), [ToolOutcomeKind::Denied, ToolOutcomeKind::Denied]);
}

#[test]
fn a_tool_that_refuses_its_own_call_says_what_it_could_not_do() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());

    let outcome = dispatched(
        &cancel,
        &Answering::saying(Says::ToolRefused("that path is not readable")),
        &sink,
        &mut group,
        &prepared,
    )
    .expect("a person who answers");

    assert!(ready(outcome).is_empty());
    let refused = group.precomputed(0).expect("a refusal the model reads");
    assert_eq!(refused.model_output, "that path is not readable");
    assert_eq!(refused.status_detail.as_deref(), Some("preflight failed"));
}

#[test]
fn a_call_admitted_under_an_authority_a_parallel_run_cannot_use_is_refused() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());

    let failure = dispatched(
        &cancel,
        &Answering::saying(Says::Unusable),
        &sink,
        &mut group,
        &prepared,
    )
    .expect_err("an authority a parallel run cannot use");

    assert!(matches!(failure, GroupDispatchError::UnexpectedAuthority));
}

#[test]
fn a_run_whose_asking_fails_closes_the_row_it_opened_before_the_failure_ends_the_turn() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![
        PreparedToolCall::Ready(a_read("a-call")),
        PreparedToolCall::Ready(a_read("b-call")),
    ];
    let mut group = ParallelGroup::of(prepared.len());
    let answering = Answering::saying(Says::Nothing);

    let failure = dispatched(&cancel, &answering, &sink, &mut group, &prepared).expect_err("nobody could answer");

    assert!(matches!(failure, GroupDispatchError::Permission(_)));
    assert_eq!(answering.asked(), vec!["a-call".to_owned()]);
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Denied]);
}

#[test]
fn a_run_stopped_while_it_was_being_asked_about_closes_the_rows_it_had() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![
        PreparedToolCall::Ready(a_read("a-call")),
        PreparedToolCall::Ready(a_read("b-call")),
    ];
    let mut group = ParallelGroup::of(prepared.len());
    let answering = Answering::saying(Says::Yes).stopping(&cancel);

    let outcome = dispatched(&cancel, &answering, &sink, &mut group, &prepared).expect("a person who answers");

    assert!(matches!(outcome, GroupDispatch::Stopped(ref call) if call.id.as_str() == "a-call"));
    assert_eq!(answering.asked(), vec!["a-call".to_owned()]);
    assert_eq!(
        endings(&sink),
        vec![ToolOutcomeKind::Cancelled, ToolOutcomeKind::Cancelled]
    );
}

#[test]
fn a_member_the_admission_already_settled_is_never_asked_about() {
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());
    group.precompute(0, ToolExecutionResult::failure("already over"));
    let answering = Answering::saying(Says::Nothing);

    let outcome = dispatched(&cancel, &answering, &sink, &mut group, &prepared).expect("a person nobody had to ask");

    assert!(ready(outcome).is_empty());
    assert!(answering.asked().is_empty());
}

#[test]
fn a_call_the_lifecycle_refused_comes_back_with_what_the_model_is_told() {
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::blocked(
        a_read("a-call"),
        PreparedToolBlockKind::LifecycleBlock,
        "a handler said no".to_owned(),
    )];

    let group = admitted(Run::open().refusing().admit(&sink, &prepared));

    assert_eq!(
        group.precomputed(0).map(|result| result.model_output.as_str()),
        Some("a handler said no")
    );
}

#[test]
fn a_call_nothing_settled_is_left_for_the_run_to_make() {
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];

    let group = admitted(Run::open().admit(&sink, &prepared));

    assert!(group.runs(0));
    assert_eq!(group.len(), 1);
}

#[test]
fn a_tool_the_host_does_not_know_never_reaches_it() {
    let sink = Rows::default();
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];

    let group = admitted(Run::open().refusing().admit(&sink, &prepared));

    assert_eq!(
        group.precomputed(0).map(|result| result.model_output.as_str()),
        Some("no such shape")
    );
}

#[test]
fn a_classification_that_settled_a_call_answers_for_it() {
    let sink = Rows::default();
    let calls = vec![a_read("a-call")];
    let prepared = vec![PreparedToolCall::Ready(calls[0].clone())];

    let group = admitted(
        Run::open()
            .refusing()
            .classifying(&calls, &AlreadyMade)
            .admit(&sink, &prepared),
    );

    assert_eq!(
        group.precomputed(0).map(|result| result.model_output.as_str()),
        Some("nothing changed")
    );
}

#[test]
fn a_call_whose_classification_asked_everything_is_not_asked_again() {
    let sink = Rows::default();
    let calls = vec![a_read("a-call")];
    let prepared = vec![PreparedToolCall::Ready(calls[0].clone())];

    let group = admitted(
        Run::open()
            .refusing()
            .classifying(&calls, &NoClassification)
            .admit(&sink, &prepared),
    );

    assert!(group.runs(0), "the classification already asked the host");
}

#[test]
fn a_run_stopped_before_it_started_closes_the_rows_it_had() {
    let sink = Rows::default();
    let prepared = vec![
        PreparedToolCall::Ready(a_read("a-call")),
        PreparedToolCall::Ready(a_read("b-call")),
    ];
    let run = Run::open();
    run.cancel.cancel();

    let outcome = run.admit(&sink, &prepared);

    assert!(matches!(outcome, AdmittedGroup::Stopped(ref call) if call.id.as_str() == "a-call"));
    assert_eq!(
        endings(&sink),
        vec![ToolOutcomeKind::Cancelled, ToolOutcomeKind::Cancelled]
    );
}

/// A tool the run reaches, which says what it was asked to run.
struct Reached<'turn> {
    ran: Mutex<Vec<String>>,
    stops: Option<&'turn CancelToken>,
    /// Whether a completed member reports having resolved a dynamic
    /// tool, the way a real dynamic-tool dispatch's `ToolObservations`
    /// would (`tool_runtime::execution_result_from_dispatch`).
    resolves_dynamic: bool,
}

impl<'turn> Reached<'turn> {
    fn working() -> Self {
        Self {
            ran: Mutex::new(Vec::new()),
            stops: None,
            resolves_dynamic: false,
        }
    }

    fn stopping(cancel: &'turn CancelToken) -> Self {
        Self {
            ran: Mutex::new(Vec::new()),
            stops: Some(cancel),
            resolves_dynamic: false,
        }
    }

    /// A tool that reaches every member it runs and reports each one as
    /// having resolved a dynamic tool named after its call id.
    fn resolving_dynamic_tools() -> Self {
        Self {
            ran: Mutex::new(Vec::new()),
            stops: None,
            resolves_dynamic: true,
        }
    }

    fn ran(&self) -> Vec<String> {
        self.ran.lock().expect("no panic held the run").clone()
    }
}

#[async_trait(?Send)]
impl ParallelToolRunner for Reached<'_> {
    async fn execute(&self, call: &ToolCall, _index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        self.ran
            .lock()
            .expect("no panic held the run")
            .push(call.id.as_str().to_owned());
        if let Some(cancel) = self.stops {
            cancel.cancel();
            return Err(ToolRunError::Cancelled);
        }
        Ok(ToolExecutionResult {
            selected_dynamic_tool: self.resolves_dynamic.then(|| SelectedDynamicTool {
                name: call.id.as_str().to_owned(),
                schema_json: "{}".to_owned(),
                mcp_binding: None,
            }),
            ..ToolExecutionResult::success("read it")
        })
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

const fn executable(index: usize) -> ExecutableCall {
    ExecutableCall {
        index,
        classification_complete: false,
    }
}

fn a_botched(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("read_file").expect("a static tool name"),
        r#"{"path":"#.to_owned(),
    )
}

/// Runs an admitted run the way a step would, and says what came of it.
///
/// Returns the transcript the run wrote and the dynamic-tool accumulator it
/// touched, alongside what a caller that does not care about either already
/// asked for, so a test of the write side does not need a second harness.
fn run(
    sink: &Rows,
    cancel: &CancelToken,
    runner: &dyn ParallelToolRunner,
    heard: &Heard,
    group: &ParallelGroup,
    prepared: &[PreparedToolCall],
    ready: &[ExecutableCall],
) -> (GroupRun, StepBatch, TurnSuffix<'static>, SelectedDynamicTools) {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut selected_dynamic_tools = SelectedDynamicTools::new();
    let outcome = block_on(run_admitted_group(
        GroupRunSeams {
            cancel,
            runner,
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
            selected_dynamic_tools: &mut selected_dynamic_tools,
        },
        group,
        prepared,
        ready,
    ))
    .expect("a sink that accepts everything");
    (outcome, batch, suffix, selected_dynamic_tools)
}

/// An executor that answers once, with whatever it was built to answer.
struct Runs<'turn> {
    answer: Mutex<Option<Result<ToolExecutionResult, ToolRunError>>>,
    stops: Option<&'turn CancelToken>,
}

impl<'turn> Runs<'turn> {
    fn saying(answer: Result<ToolExecutionResult, ToolRunError>) -> Self {
        Self {
            answer: Mutex::new(Some(answer)),
            stops: None,
        }
    }

    fn stopping(cancel: &'turn CancelToken) -> Self {
        Self {
            answer: Mutex::new(Some(Err(ToolRunError::Cancelled))),
            stops: Some(cancel),
        }
    }
}

#[async_trait(?Send)]
impl ToolExecutor for Runs<'_> {
    async fn execute(&self, _request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        if let Some(cancel) = self.stops {
            cancel.cancel();
        }
        self.answer
            .lock()
            .expect("no panic held the answer")
            .take()
            .expect("the step asks its executor once")
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        format!("{tool_name} could not run: {}", error.label())
    }
}

/// Runs one admitted call the way a step would.
fn ran(
    sink: &Rows,
    heard: &Heard,
    cancel: &CancelToken,
    executor: &dyn ToolExecutor,
    call: &ToolCall,
) -> ToolExecutionResult {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let grants = SessionGrants::new();
    block_on(run_admitted_call(
        executor,
        cancel,
        &recording,
        ToolExecutionRequest::new(call.clone(), ToolExecutionAuthority::Ordinary, &grants, &[], 4096),
    ))
}

#[test]
fn a_call_that_ran_is_reported_exactly_as_its_tool_reported_it() {
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let executor = Runs::saying(Ok(ToolExecutionResult::success("read it")));

    let execution = ran(&sink, &heard, &cancel, &executor, &a_read("a-call"));

    assert_eq!(execution.model_output, "read it");
    assert_eq!(execution.status, ToolExecutionStatus::Success);
    assert_eq!(
        watched(&heard),
        [("a-call".to_owned(), ToolActivityPhase::Started)],
        "the thing watching calls is told before the tool is asked"
    );
}

#[test]
fn a_stop_reaching_the_tool_while_the_turn_is_stopping_is_the_stop() {
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let executor = Runs::stopping(&cancel);

    let execution = ran(&sink, &heard, &cancel, &executor, &a_read("a-call"));

    assert!(execution.cancelled, "the turn stopping is why it ended");
    assert_eq!(execution.model_output, "command cancelled\n");
}

#[test]
fn a_stop_nobody_asked_for_is_an_ordinary_failure_in_the_tools_own_words() {
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let executor = Runs::saying(Err(ToolRunError::Cancelled));

    let execution = ran(&sink, &heard, &cancel, &executor, &a_read("a-call"));

    assert!(!execution.cancelled);
    assert_eq!(execution.status, ToolExecutionStatus::Failure);
    assert_eq!(execution.model_output, "read_file could not run: Cancelled");
}

#[test]
fn a_tool_that_could_not_run_at_all_is_reported_in_its_runners_words() {
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let executor = Runs::saying(Err(ToolRunError::Failed("NoSuchFile".to_owned())));

    let execution = ran(&sink, &heard, &cancel, &executor, &a_read("a-call"));

    assert_eq!(execution.status, ToolExecutionStatus::Failure);
    assert_eq!(execution.model_output, "read_file could not run: NoSuchFile");
}

fn watched(heard: &Heard) -> Vec<(String, ToolActivityPhase)> {
    heard.activity.lock().expect("no panic held the activity").clone()
}

fn noted(heard: &Heard) -> Vec<String> {
    heard.rejected.lock().expect("no panic held the rejections").clone()
}

/// Subagents that answer pending, the first only after its sibling.
struct Children;

#[async_trait(?Send)]
impl ParallelToolRunner for Children {
    async fn execute(&self, call: &ToolCall, _index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        if call.id.as_str() == "slow" {
            for _ in 0..50 {
                let mut yielded = false;
                futures_util::future::poll_fn(|cx| {
                    if yielded {
                        return std::task::Poll::Ready(());
                    }
                    yielded = true;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                })
                .await;
            }
        }
        Ok(ToolExecutionResult::success(r#"{"ok":true,"pending":true}"#))
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

fn a_child(id: &str, task: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("subagent").expect("a static tool name"),
        format!(r#"{{"action":"run","task":"{task}"}}"#),
    )
}

#[test]
fn a_fast_subagent_row_refreshes_while_its_sibling_runs_and_each_row_ends_once_in_order() {
    let prepared = vec![
        PreparedToolCall::Ready(a_child("slow", "audit storage")),
        PreparedToolCall::Ready(a_child("fast", "inspect auth")),
    ];
    let group = ParallelGroup::of(prepared.len());
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();

    let (outcome, _, _, _) = run(
        &sink,
        &cancel,
        &Children,
        &heard,
        &group,
        &prepared,
        &[executable(0), executable(1)],
    );

    assert!(matches!(outcome, GroupRun::Ran));
    let events = sink.events.lock().expect("no panic held the rows").clone();
    let progress: Vec<(usize, String, String)> = events
        .iter()
        .enumerate()
        .filter_map(|(at, event)| match event {
            ToolLifecycleEvent::Progress { id, text } => Some((at, id.call.as_str().to_owned(), text.clone())),
            _ => None,
        })
        .collect();
    let first_terminal = events
        .iter()
        .position(|event| matches!(event, ToolLifecycleEvent::Terminal(_)))
        .expect("the rows end");
    let previews: Vec<(usize, &str, &str)> = progress
        .iter()
        .filter(|(_, _, text)| text.contains("still running"))
        .map(|(at, id, text)| (*at, id.as_str(), text.as_str()))
        .collect();
    assert_eq!(
        previews.iter().map(|(_, id, text)| (*id, *text)).collect::<Vec<_>>(),
        [
            ("fast", "\u{25cf} Subagent still running \u{b7} inspect auth"),
            ("slow", "\u{25cf} Subagent still running \u{b7} audit storage"),
        ]
    );
    assert!(previews.iter().all(|(at, _, _)| *at < first_terminal));
    assert_eq!(closed(&sink), ["slow", "fast"]);
}

#[test]
fn every_member_of_a_run_reaches_its_tool() {
    let prepared = vec![
        PreparedToolCall::Ready(a_read("a-call")),
        PreparedToolCall::Ready(a_read("b-call")),
    ];
    let group = ParallelGroup::of(prepared.len());
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = Reached::working();

    let (outcome, batch, _, _) = run(
        &sink,
        &cancel,
        &runner,
        &heard,
        &group,
        &prepared,
        &[executable(0), executable(1)],
    );

    assert!(matches!(outcome, GroupRun::Ran));
    assert_eq!(runner.ran(), vec!["a-call".to_owned(), "b-call".to_owned()]);
    assert_eq!(batch.total_count(), 2);
    assert_eq!(
        watched(&heard),
        vec![
            ("a-call".to_owned(), ToolActivityPhase::Started),
            ("b-call".to_owned(), ToolActivityPhase::Started),
            ("a-call".to_owned(), ToolActivityPhase::Succeeded),
            ("b-call".to_owned(), ToolActivityPhase::Succeeded),
        ]
    );
}

/// Reads that overlap while they run, and record each call once.
struct OverlappingReads {
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    ran: Mutex<Vec<String>>,
}

impl OverlappingReads {
    fn new() -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            ran: Mutex::new(Vec::new()),
        }
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }

    fn ran(&self) -> Vec<String> {
        self.ran.lock().expect("no panic held the reads").clone()
    }
}

#[async_trait(?Send)]
impl ParallelToolRunner for OverlappingReads {
    async fn execute(&self, call: &ToolCall, _index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        let id = call.id.as_str().to_owned();
        self.ran.lock().expect("no panic held the reads").push(id.clone());
        let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
        Yields(if id == "slow" { 4 } else { 0 }).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(ToolExecutionResult::success(format!("{id} output")))
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

#[test]
fn an_admitted_read_group_overlaps_while_output_and_accounting_stay_in_call_order() {
    let prepared = vec![
        PreparedToolCall::Ready(a_read("slow")),
        PreparedToolCall::Ready(a_read("fast")),
    ];
    let group = ParallelGroup::of(prepared.len());
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = OverlappingReads::new();

    let (outcome, batch, suffix, _) = run(
        &sink,
        &cancel,
        &runner,
        &heard,
        &group,
        &prepared,
        &[executable(0), executable(1)],
    );

    assert!(matches!(outcome, GroupRun::Ran));
    assert_eq!(runner.ran(), vec!["slow".to_owned(), "fast".to_owned()]);
    assert!(runner.max_in_flight() > 1);
    assert_eq!(told(&suffix), vec!["slow output".to_owned(), "fast output".to_owned()]);
    assert_eq!(batch.total_count(), 2);
    assert_eq!(closed(&sink), ["slow", "fast"]);
}

#[test]
fn every_member_of_a_real_run_that_resolves_a_dynamic_tool_reaches_the_accumulator_in_call_order() {
    let prepared = vec![
        PreparedToolCall::Ready(a_read("a-call")),
        PreparedToolCall::Ready(a_read("b-call")),
    ];
    let group = ParallelGroup::of(prepared.len());
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = Reached::resolving_dynamic_tools();

    let (outcome, _batch, suffix, selected_dynamic_tools) = run(
        &sink,
        &cancel,
        &runner,
        &heard,
        &group,
        &prepared,
        &[executable(0), executable(1)],
    );

    assert!(matches!(outcome, GroupRun::Ran));
    let selected: Vec<&str> = selected_dynamic_tools
        .as_slice()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(selected, ["a-call", "b-call"]);
    assert_eq!(told(&suffix), vec!["read it".to_owned(), "read it".to_owned()]);
}

#[test]
fn a_member_the_admission_settled_is_written_down_without_being_run() {
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());
    group.precompute(0, ToolExecutionResult::failure("nothing answers there"));
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = Reached::working();

    let (outcome, batch, _, _) = run(&sink, &cancel, &runner, &heard, &group, &prepared, &[]);

    assert!(matches!(outcome, GroupRun::Ran));
    assert!(runner.ran().is_empty());
    assert!(
        watched(&heard)
            .iter()
            .all(|(_, phase)| *phase != ToolActivityPhase::Started)
    );
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
    assert_eq!(batch.total_count(), 1);
}

#[test]
fn a_call_whose_arguments_were_never_a_document_is_noted_once() {
    let prepared = vec![PreparedToolCall::Ready(a_botched("a-call"))];
    let mut group = ParallelGroup::of(prepared.len());
    group.precompute(0, ToolExecutionResult::failure("that is not a document"));
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = Reached::working();

    let (outcome, _, _, _) = run(&sink, &cancel, &runner, &heard, &group, &prepared, &[]);

    assert!(matches!(outcome, GroupRun::Ran));
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
}

#[test]
fn a_run_stopped_before_its_members_ran_reaches_no_tool() {
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let group = ParallelGroup::of(prepared.len());
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = Reached::working();
    cancel.cancel();

    let (outcome, _, _, _) = run(&sink, &cancel, &runner, &heard, &group, &prepared, &[executable(0)]);

    assert!(matches!(
        outcome,
        GroupRun::Stopped(Some(ref call)) if call.id.as_str() == "a-call"
    ));
    assert!(runner.ran().is_empty());
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Cancelled]);
}

#[test]
fn a_run_stopped_while_it_ran_answers_with_the_call_it_stopped_on() {
    let prepared = vec![PreparedToolCall::Ready(a_read("a-call"))];
    let group = ParallelGroup::of(prepared.len());
    let sink = Rows::default();
    let heard = Heard::default();
    let cancel = CancelToken::new();
    let runner = Reached::stopping(&cancel);

    let (outcome, _, _, _) = run(&sink, &cancel, &runner, &heard, &group, &prepared, &[executable(0)]);

    assert!(matches!(
        outcome,
        GroupRun::Stopped(Some(ref call)) if call.id.as_str() == "a-call"
    ));
    assert_eq!(runner.ran(), vec!["a-call".to_owned()]);
}

/// Writes down a refused call the way the step would, and says what it left.
fn settled(sink: &Rows, heard: &Heard, call: &ToolCall, kind: PreparedToolBlockKind) -> StepBatch {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    block_on(settle_blocked_call(
        BlockedCallSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
            identical_failure_escalation: &mut identical_failure_escalation,
        },
        call,
        kind,
        "the lifecycle would not have it".to_owned(),
    ))
    .expect("a sink that accepts everything");
    batch
}

#[test]
fn a_call_the_lifecycle_refused_is_counted_against_the_step() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let batch = settled(&sink, &heard, &call, PreparedToolBlockKind::LifecycleBlock);

    assert_eq!(batch.total_count(), 1);
    assert_eq!(batch.error_count(), 1);
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Failed]);
}

#[test]
fn a_call_whose_route_went_away_is_written_down_without_an_ending() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let batch = settled(&sink, &heard, &call, PreparedToolBlockKind::RouteUnavailable);

    assert_eq!(batch.error_count(), 1);
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
    assert!(endings(&sink).is_empty());
}

#[test]
fn a_call_whose_arguments_never_parsed_is_still_noted() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_botched("a-call");

    let batch = settled(&sink, &heard, &call, PreparedToolBlockKind::MalformedArguments);

    assert_eq!(batch.error_count(), 1);
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
}

/// Writes down a call the classification ended, and says what it left.
fn ended(sink: &Rows, heard: &Heard, call: &ToolCall, terminal: &Terminal) -> (StepBatch, TurnSuffix<'static>) {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut validation_retry = TerminalValidationRetryState::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    block_on(settle_terminal_call(
        TerminalCallSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
            validation_retry: &mut validation_retry,
            registry: &registry,
            permission_mode: PermissionMode::Ask,
            scope: ScopeKind::Interactive,
            identical_failure_escalation: &mut identical_failure_escalation,
        },
        call,
        terminal,
    ))
    .expect("a sink that accepts everything");
    (batch, suffix)
}

fn ending(kind: TerminalKind, status: ToolStatus) -> Terminal {
    Terminal {
        kind,
        model_output: Some("it was over already".to_owned()),
        status,
    }
}

fn told(suffix: &TurnSuffix<'_>) -> Vec<String> {
    suffix
        .messages()
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_call_already_made_is_closed_as_one_that_ran() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let (batch, _) = ended(
        &sink,
        &heard,
        &call,
        &ending(TerminalKind::IdempotentSkip, ToolStatus::Success),
    );

    assert_eq!(batch.total_count(), 1);
    assert_eq!(batch.error_count(), 0);
    assert!(noted(&heard).is_empty());
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Completed]);
}

#[test]
fn a_call_whose_arguments_its_tool_refuses_is_noted_against_the_tool() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let (batch, _) = ended(
        &sink,
        &heard,
        &call,
        &ending(TerminalKind::ValidationFailure, ToolStatus::Failure),
    );

    assert_eq!(batch.error_count(), 1);
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Failed]);
}

#[test]
fn a_call_the_loop_had_already_stopped_for_is_shown_as_blocked() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let (batch, _) = ended(
        &sink,
        &heard,
        &call,
        &ending(TerminalKind::StopPolicy, ToolStatus::Failure),
    );

    assert_eq!(batch.error_count(), 1);
    assert!(noted(&heard).is_empty());
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Denied]);
}

#[test]
fn a_change_that_never_got_as_far_as_being_tried_is_noted() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let (batch, _) = ended(
        &sink,
        &heard,
        &call,
        &ending(TerminalKind::FileMutationFailure, ToolStatus::Failure),
    );

    assert_eq!(batch.error_count(), 1);
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Failed]);
}

#[test]
fn a_name_nothing_answers_to_is_worded_where_it_is_written_down() {
    let sink = Rows::default();
    let heard = Heard::default();
    let call = a_read("a-call");

    let (batch, suffix) = ended(
        &sink,
        &heard,
        &call,
        &Terminal {
            kind: TerminalKind::Unsupported,
            model_output: None,
            status: ToolStatus::Failure,
        },
    );

    assert_eq!(batch.error_count(), 1);
    assert_eq!(told(&suffix), vec!["Unsupported tool: read_file".to_owned()]);
}

/// Writes down a call a question refused, and says what it left.
fn refused_before_running(
    sink: &Rows,
    heard: &Heard,
    call: &ToolCall,
    rejection: SequentialRejection,
) -> (StepBatch, TurnSuffix<'static>) {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut validation_retry = TerminalValidationRetryState::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    block_on(settle_rejected_call(
        RejectedCallSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
            validation_retry: &mut validation_retry,
            start: AuthoritativeStart::Withheld,
            identical_failure_escalation: &mut identical_failure_escalation,
        },
        call,
        "the question said no",
        rejection,
    ))
    .expect("a sink that accepts everything");
    (batch, suffix)
}

#[test]
fn a_call_a_question_refused_is_written_down_as_one_that_failed() {
    for rejection in [
        SequentialRejection::RepeatedMcpFailure,
        SequentialRejection::ValidationFailure,
        SequentialRejection::AvailabilityFailure,
        SequentialRejection::PermissionPreflightFailure,
    ] {
        let sink = Rows::default();
        let heard = Heard::default();
        let call = a_read("a-call");

        let (batch, suffix) = refused_before_running(&sink, &heard, &call, rejection);

        assert_eq!(batch.error_count(), 1, "{rejection:?}");
        assert_eq!(noted(&heard), vec!["a-call".to_owned()], "{rejection:?}");
        assert_eq!(endings(&sink), vec![ToolOutcomeKind::Failed], "{rejection:?}");
        assert_eq!(told(&suffix), vec!["the question said no".to_owned()], "{rejection:?}");
    }
}

fn judged(
    files: &trogonai_harness_host::memory::MemoryFileSystem,
    asked: &ToolCall,
    about: Option<&Preparation>,
) -> CallFreshness {
    configured(files, &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(call_freshness(asked, about, config))
    })
}

#[test]
fn a_call_nobody_classified_is_about_nothing_that_could_have_moved() {
    let asked = prep_call("read_file", &serde_json::json!({ "path": "note.txt" }));

    let freshness = judged(&workspace(), &asked, None);

    assert!(matches!(freshness, CallFreshness::Fresh(None)));
}

#[test]
fn a_call_still_naming_the_entries_it_was_prepared_with_is_fresh() {
    let asked = prep_call("read_file", &serde_json::json!({ "path": "note.txt" }));
    let about = Preparation::Candidate(candidate(&asked));

    let freshness = judged(&workspace(), &asked, Some(&about));

    assert!(matches!(freshness, CallFreshness::Fresh(None)));
}

#[test]
fn a_change_that_still_lands_on_the_file_it_was_prepared_for_carries_it_forward() {
    let asked = prep_call(
        "write_file",
        &serde_json::json!({ "path": "note.txt", "content": "after" }),
    );
    let about = Preparation::Candidate(candidate(&asked));

    let freshness = judged(&workspace(), &asked, Some(&about));

    let CallFreshness::Fresh(Some(prepared)) = freshness else {
        panic!("a change to a file carries its own proof forward");
    };
    assert_eq!(prepared.target_path(), "/w/note.txt");
}

#[test]
fn a_change_that_no_longer_lands_where_it_was_prepared_for_is_stale() {
    let asked = prep_call(
        "write_file",
        &serde_json::json!({ "path": "note.txt", "content": "after" }),
    );
    let about = Preparation::Candidate(candidate(&prep_call(
        "write_file",
        &serde_json::json!({ "path": "elsewhere.txt", "content": "after" }),
    )));

    let freshness = judged(&workspace(), &asked, Some(&about));

    assert!(matches!(freshness, CallFreshness::Stale));
}

#[test]
fn a_change_declared_under_another_name_is_prepared_like_edit_file() {
    let asked = prep_call(
        "patch_file",
        &serde_json::json!({ "path": "note.txt", "old_string": "before", "new_string": "after" }),
    );

    let freshness = judged(&workspace(), &asked, None);

    let CallFreshness::Fresh(Some(prepared)) = freshness else {
        panic!("a tool that declares an edit carries a prepared proof whatever it is called");
    };
    assert_eq!(prepared.target_path(), "/w/note.txt");
}

/// An authority that answers the same way at a generation of its own.
struct Moved(u64, LiveToolAuthorityDecision);

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for Moved {
    async fn resolve(
        &self,
        _call: &ToolCall,
        _workspace_root: &WorkspaceRoot,
        _target: &str,
        _target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        Ok(ResolvedLiveToolAuthority {
            authority: LiveToolAuthority::new(self.0, "root", PermissionMode::Yolo),
            decision: self.1,
        })
    }
}

/// A permission layer that answers a re-asking once, and counts the askings.
struct Reasked {
    answer: Mutex<Option<PermissionOutcome<'static>>>,
    asked: Mutex<usize>,
}

impl Reasked {
    fn saying(answer: Option<PermissionOutcome<'static>>) -> Self {
        Self {
            answer: Mutex::new(answer),
            asked: Mutex::new(0),
        }
    }

    fn asked(&self) -> usize {
        *self.asked.lock().expect("no panic held the count")
    }
}

#[async_trait(?Send)]
impl RevalidationRequest<'static> for Reasked {
    async fn ask(
        &self,
        _refreshed: &ResolvedLiveToolAuthority,
        _authority: ToolExecutionAuthority<'static>,
        _approval: ExactApproval,
    ) -> Result<Option<PermissionOutcome<'static>>, PermissionRequestFailedError> {
        *self.asked.lock().expect("no panic held the count") += 1;
        Ok(self.answer.lock().expect("no panic held the answer").take())
    }
}

fn answered(approval: HumanApprovalProvenance) -> PermissionOutcome<'static> {
    PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval: approval,
        feedback: None,
        auto_review: None,
    }
}

/// Checks an answer against an authority that reads as `provider` says.
fn revalidated(
    sink: &Rows,
    heard: &Heard,
    provider: &dyn LiveToolAuthorityProvider,
    ask: &Reasked,
    answer: PermissionOutcome<'static>,
    denials: Option<&Heard>,
) -> Revalidated<'static> {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let identity = CallPermissionIdentity::Command;
    let held = a_read("a-call");
    block_on(revalidate_under_live_authority(
        &recording,
        Some(provider),
        LiveAuthorityRequest {
            call: &held,
            identity: &identity,
            workspace_root: &root,
            target: "/w",
        },
        ask,
        answer,
        7,
        denials.map(|heard| heard as &dyn ToolActivityRecorder),
    ))
    .expect("the test's provider always answers")
}

fn stands(revalidated: Revalidated<'static>) -> Revalidation<'static> {
    match revalidated {
        Revalidated::Settled(revalidation) => *revalidation,
        Revalidated::Stopped => panic!("the turn was not stopped"),
    }
}

#[test]
fn an_answer_given_under_the_authority_still_in_force_stands() {
    let sink = Rows::default();
    let heard = Heard::default();
    let ask = Reasked::saying(None);

    let revalidation = stands(revalidated(
        &sink,
        &heard,
        &Moved(7, LiveToolAuthorityDecision::Allow),
        &ask,
        answered(HumanApprovalProvenance::None),
        None,
    ));

    assert!(!revalidation.outcome.is_denied());
    assert_eq!(ask.asked(), 0, "nobody is asked twice for nothing");
}

#[test]
fn an_authority_that_went_away_refuses_the_answer_it_gave() {
    let sink = Rows::default();
    let heard = Heard::default();
    let ask = Reasked::saying(None);

    let revalidation = stands(revalidated(
        &sink,
        &heard,
        &Moved(7, LiveToolAuthorityDecision::Unavailable),
        &ask,
        answered(HumanApprovalProvenance::None),
        Some(&heard),
    ));

    assert_eq!(revalidation.outcome.denial_reason(), Some(DenialReason::PolicyDenied));
    assert_eq!(
        heard.activity.lock().expect("no panic held them").clone(),
        vec![("a-call".to_owned(), ToolActivityPhase::Denied)]
    );
}

#[test]
fn an_authority_that_moved_on_is_asked_the_question_again() {
    let sink = Rows::default();
    let heard = Heard::default();
    let ask = Reasked::saying(Some(answered(HumanApprovalProvenance::None)));

    let revalidation = stands(revalidated(
        &sink,
        &heard,
        &Moved(9, LiveToolAuthorityDecision::Allow),
        &ask,
        answered(HumanApprovalProvenance::None),
        None,
    ));

    assert_eq!(ask.asked(), 1);
    assert!(!revalidation.outcome.is_denied());
    assert_eq!(
        revalidation
            .authority
            .expect("a reading was taken")
            .authority
            .generation,
        9
    );
}

#[test]
fn an_answer_a_person_gave_just_once_survives_being_asked_again() {
    let sink = Rows::default();
    let heard = Heard::default();
    let ask = Reasked::saying(Some(answered(HumanApprovalProvenance::None)));

    let revalidation = stands(revalidated(
        &sink,
        &heard,
        &Moved(9, LiveToolAuthorityDecision::Allow),
        &ask,
        answered(HumanApprovalProvenance::Once),
        None,
    ));

    assert_eq!(revalidation.approval.provenance(), HumanApprovalProvenance::Once);
}

#[test]
fn a_turn_stopped_while_the_question_was_out_settles_nothing() {
    let sink = Rows::default();
    let heard = Heard::default();
    let ask = Reasked::saying(None);

    let revalidated = revalidated(
        &sink,
        &heard,
        &Moved(9, LiveToolAuthorityDecision::Allow),
        &ask,
        answered(HumanApprovalProvenance::None),
        None,
    );

    assert!(matches!(revalidated, Revalidated::Stopped));
    assert_eq!(ask.asked(), 1);
}

/// An authority that answers the same way about everything.
struct Ruling(LiveToolAuthorityDecision);

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for Ruling {
    async fn resolve(
        &self,
        _call: &ToolCall,
        _workspace_root: &WorkspaceRoot,
        _target: &str,
        _target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        Ok(ResolvedLiveToolAuthority {
            authority: LiveToolAuthority::new(7, "root", PermissionMode::Yolo),
            decision: self.0,
        })
    }
}

fn read_authority(
    sink: &Rows,
    heard: &Heard,
    call: &ToolCall,
    decision: LiveToolAuthorityDecision,
) -> (LiveAuthorityGate, StepBatch, TurnSuffix<'static>) {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let identity = CallPermissionIdentity::Command;
    let gate = block_on(read_live_authority(
        LiveAuthoritySeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
        },
        &Ruling(decision),
        LiveAuthorityRequest {
            call,
            identity: &identity,
            workspace_root: &root,
            target: "/w",
        },
    ))
    .expect("a sink that accepts everything");
    (gate, batch, suffix)
}

/// A provider that cannot take the reading at all.
struct Unreadable;

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for Unreadable {
    async fn resolve(
        &self,
        _call: &ToolCall,
        _workspace_root: &WorkspaceRoot,
        _target: &str,
        _target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        Err(AuthorityUnreadableError(ResolveError::StoreUnavailable))
    }
}

#[test]
fn a_reading_nobody_could_take_hands_back_no_authority_at_all() {
    let sink = Rows::default();
    let heard = Heard::default();
    let registry = registry();
    let styles = markers();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let identity = CallPermissionIdentity::Command;
    let call = a_read("a-call");

    let gate = block_on(read_live_authority(
        LiveAuthoritySeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
        },
        &Unreadable,
        LiveAuthorityRequest {
            call: &call,
            identity: &identity,
            workspace_root: &root,
            target: "/w",
        },
    ));

    assert!(matches!(
        gate,
        Err(LiveAuthorityGateFailedError::Unreadable(AuthorityUnreadableError(
            ResolveError::StoreUnavailable
        )))
    ));
    assert_eq!(batch.total_count(), 0);
}

#[test]
fn a_revalidation_whose_reading_could_not_be_taken_settles_nothing() {
    let sink = Rows::default();
    let heard = Heard::default();
    let registry = registry();
    let styles = markers();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let identity = CallPermissionIdentity::Command;
    let held = a_read("a-call");
    let ask = Reasked::saying(None);

    let revalidated = block_on(revalidate_under_live_authority(
        &recording,
        Some(&Unreadable),
        LiveAuthorityRequest {
            call: &held,
            identity: &identity,
            workspace_root: &root,
            target: "/w",
        },
        &ask,
        answered(HumanApprovalProvenance::None),
        7,
        None,
    ));

    assert!(matches!(
        revalidated,
        Err(RevalidationFailedError::Unreadable(AuthorityUnreadableError(
            ResolveError::StoreUnavailable
        )))
    ));
    assert_eq!(ask.asked(), 0);
}

#[test]
fn a_call_its_authority_allows_goes_on_to_be_decided() {
    let sink = Rows::default();
    let heard = Heard::default();

    let (gate, batch, _) = read_authority(&sink, &heard, &a_read("a-call"), LiveToolAuthorityDecision::Allow);

    assert!(matches!(gate, LiveAuthorityGate::Allowed(_)));
    assert_eq!(batch.total_count(), 0);
    assert!(watched(&heard).is_empty());
}

#[test]
fn a_call_no_authority_could_be_read_for_is_written_down_as_one_nobody_ran() {
    for decision in [LiveToolAuthorityDecision::Deny, LiveToolAuthorityDecision::Unavailable] {
        let sink = Rows::default();
        let heard = Heard::default();
        let call = a_read("a-call");

        let (gate, batch, suffix) = read_authority(&sink, &heard, &call, decision);

        assert!(matches!(gate, LiveAuthorityGate::Refused), "{decision:?}");
        assert_eq!(
            batch.total_count(),
            0,
            "a call the step never tried is not one of its tries: {decision:?}"
        );
        assert_eq!(
            watched(&heard),
            vec![("a-call".to_owned(), ToolActivityPhase::Denied)],
            "{decision:?}"
        );
        assert_eq!(endings(&sink), vec![ToolOutcomeKind::Denied], "{decision:?}");
        assert_eq!(told(&suffix).len(), 1, "{decision:?}");
    }
}

/// What a person typed beside their answer, and where it was shown.
#[derive(Default)]
struct Shown(Mutex<Vec<String>>);

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for Shown {
    async fn push_user_feedback(&self, text: &str) {
        self.0
            .lock()
            .expect("no panic held what was shown")
            .push(text.to_owned());
    }
}

fn denied(
    sink: &Rows,
    heard: &Heard,
    shown: &Shown,
    call: &ToolCall,
    said: Option<&str>,
) -> (StepBatch, TurnSuffix<'static>) {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let recording = batch_recording(&rows, heard);
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    suffix.append_assistant_step(None, vec![call.clone()]);
    let mut batch = StepBatch::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    block_on(settle_denied_call(
        DeniedCallSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            feedback: shown,
            start: AuthoritativeStart::Withheld,
            vision: None,
            identical_failure_escalation: &mut identical_failure_escalation,
        },
        call,
        DenialReason::UserDenied,
        None,
        said,
    ))
    .expect("a sink that accepts everything");
    (batch, suffix)
}

#[test]
fn a_call_a_person_refused_is_not_one_of_the_things_the_step_tried() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let call = a_read("a-call");

    let (batch, suffix) = denied(&sink, &heard, &shown, &call, None);

    assert_eq!(batch.total_count(), 0);
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Denied]);
    assert_eq!(noted(&heard), vec!["a-call".to_owned()]);
    assert_eq!(watched(&heard), vec![("a-call".to_owned(), ToolActivityPhase::Denied)]);
    assert_eq!(told(&suffix).len(), 1);
    assert!(is_permission_denied(&told(&suffix)[0]));
    assert!(
        matches!(
            suffix.messages().last(),
            Some(Message::ToolResult {
                status: trogonai_harness_types::ToolStatus::Denied,
                ..
            })
        ),
        "a refused call must retain Denied in the live provider result"
    );
}

#[test]
fn what_a_person_typed_beside_a_refusal_is_both_held_and_shown() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let call = a_read("a-call");

    let (batch, suffix) = denied(&sink, &heard, &shown, &call, Some("not that file"));

    assert_eq!(
        shown.0.lock().expect("no panic held what was shown").clone(),
        vec!["not that file".to_owned()]
    );
    assert_eq!(batch.pending_feedback().len(), 1);
    let mut execution = crate::runtime_execution_memory::build_execution_memory(
        &trogonai_harness_host::memory::FixedClock::new(),
        suffix.messages(),
    )
    .expect("a denied result is valid execution memory");
    suffix.apply_review_feedback(&mut execution);
    assert!(execution.tool_steps[0].tool_results[0].review_feedback);
}

const MUTATION_PATH: &str = "/workspace/parent/note.txt";

/// A describer that says which file the row was opened about.
struct Names;

impl ToolActionDescriber for Names {
    fn describe(
        &self,
        _call: &ToolCall,
        file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        file_display_path.unwrap_or("nothing").to_owned()
    }

    fn describe_completed(
        &self,
        _call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        String::new()
    }

    fn describe_denied(
        &self,
        _call: &ToolCall,
        _file_display_path: Option<&str>,
        _label: &str,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        String::new()
    }
}

fn folder(inode: u64) -> FileIdentity {
    FileIdentity {
        device: 1,
        inode,
        kind: FileKind::Directory,
        birth: trogonai_harness_types::FileBirth::Unreported,
    }
}

/// The proof for `/workspace/parent/note.txt`, every target allowed.
fn change_proof() -> PolicyEvaluatedFileTargets {
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: "/workspace".len(),
        identity: folder(10),
        relative_components: vec![
            PathSpan {
                start: "/workspace/".len(),
                end: "/workspace/parent".len(),
            },
            PathSpan {
                start: "/workspace/parent/".len(),
                end: MUTATION_PATH.len(),
            },
        ],
    };
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: "/workspace/parent".len(),
        state: TraversalState::Existing(folder(11)),
    }];
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: MUTATION_PATH.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: "/workspace/parent".len(),
            expected_identity: Some(folder(11)),
        },
    ];
    authorize_prepared(
        ResolvedFileMutationTargets::new(MUTATION_PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

fn changing(offered: bool) -> ToolExecutionAuthority<'static> {
    let authorization = FileExecutionAuthorization::new(
        MutationInput::Write {
            path: MUTATION_PATH.to_owned(),
            content: "after\n".to_owned(),
        },
        change_proof(),
    );
    let authorization = if offered {
        let offer = structured_file_grant_offer(Some(Path::new("/workspace")), &change_proof())
            .expect("one approval covers the proof");
        authorization.with_grant_offer(offer)
    } else {
        authorization
    };
    ToolExecutionAuthority::FileMutation(Box::new(authorization))
}

fn looking_at(paths: &[&str]) -> ToolExecutionAuthority<'static> {
    ToolExecutionAuthority::VisionPaths(VisionPathExecutionAuthority {
        targets: paths
            .iter()
            .map(|path| VisionPathExecutionTarget {
                canonical_path: (*path).to_owned(),
                identity: FileIdentity {
                    birth: trogonai_harness_types::FileBirth::Unreported,
                    device: 1,
                    inode: 7,
                    kind: FileKind::File,
                },
            })
            .collect(),
    })
}

#[test]
fn an_always_about_a_change_keeps_exactly_what_the_prompt_offered() {
    let authority = changing(true);

    let kept = KeptAnswer::of(&authority).expect("the change was offered an approval");

    let KeptAnswer::Frozen(grants) = kept else {
        panic!("a change keeps the approval it was frozen with, got {kept:?}");
    };
    assert!(!grants.is_empty());
}

#[test]
fn an_always_about_a_change_that_was_never_offered_one_keeps_nothing() {
    let authority = changing(false);

    assert_eq!(KeptAnswer::of(&authority), Err(NoApprovalToKeepError));
}

#[test]
fn an_always_about_a_look_at_images_is_answered_for_every_file_it_named() {
    let authority = looking_at(&["/w/one.png", "/w/two.png"]);

    let kept = KeptAnswer::of(&authority).expect("a look at images needs no offer");

    assert_eq!(
        kept,
        KeptAnswer::Paths(vec!["/w/one.png", "/w/two.png"]),
        "each file is answered for on its own"
    );
}

#[test]
fn an_always_about_anything_else_is_about_the_one_thing_the_call_named() {
    assert_eq!(
        KeptAnswer::of(&ToolExecutionAuthority::Ordinary),
        Ok(KeptAnswer::CallTarget)
    );
}

#[test]
fn a_row_still_shut_when_a_change_is_allowed_opens_naming_the_file() {
    let sink = Rows::default();
    let registry = registry();
    let styles = markers();
    let context = StatusRowContext {
        sink: &sink,
        describer: &Names,
        registry: &registry,
        turn: TurnId::new(1),
        advertised_dynamic_tool_names: &[],
        diff_markers: &styles,
        subagent_status_renderer: None,
    };
    let statuses = ProvisionalToolStatuses::new();
    let call = a_read("a-call");

    let start = open_row_for_allowed_call(
        &context,
        &statuses,
        AuthoritativeStart::Withheld,
        &call,
        &changing(false),
    )
    .expect("a sink that accepts everything");

    assert_eq!(start, AuthoritativeStart::Published);
    assert!(
        said(&sink).contains(&MUTATION_PATH.to_owned()),
        "the row says which file the change is about"
    );
}

#[test]
fn a_row_already_open_is_not_opened_a_second_time() {
    let sink = Rows::default();
    let registry = registry();
    let styles = markers();
    let context = rows(&sink, &registry, &styles);
    let statuses = ProvisionalToolStatuses::new();
    let call = a_read("a-call");

    let start = open_row_for_allowed_call(
        &context,
        &statuses,
        AuthoritativeStart::Published,
        &call,
        &ToolExecutionAuthority::Ordinary,
    )
    .expect("a sink that accepts everything");

    assert_eq!(start, AuthoritativeStart::Published);
    assert!(
        sink.events.lock().expect("no panic held the rows").is_empty(),
        "an open row is left alone"
    );
}

fn said(sink: &Rows) -> Vec<String> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Progress { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn stopped(sink: &Rows, start: AuthoritativeStart) -> Vec<ToolOutcomeKind> {
    let registry = registry();
    let styles = markers();
    let context = rows(sink, &registry, &styles);
    let mut statuses = ProvisionalToolStatuses::new();
    settle_stopped_call(
        &context,
        &mut statuses,
        start,
        &a_read("a-call"),
        &DeniedStatusLabel::Cancelled,
    )
    .expect("a sink that accepts everything");
    endings(sink)
}

#[test]
fn a_call_a_person_stopped_the_turn_during_is_closed_as_one_nobody_ran() {
    let sink = Rows::default();

    let outcomes = stopped(&sink, AuthoritativeStart::Published);

    assert_eq!(outcomes, vec![ToolOutcomeKind::Cancelled]);
    assert!(said(&sink).is_empty(), "an open row is left alone");
}

#[test]
fn a_row_that_never_opened_gets_one_so_the_stop_has_somewhere_to_go() {
    let sink = Rows::default();

    let outcomes = stopped(&sink, AuthoritativeStart::Withheld);

    assert_eq!(outcomes, vec![ToolOutcomeKind::Cancelled]);
    assert_eq!(said(&sink).len(), 1, "the ending has a row to go on");
}

#[test]
fn live_revalidation_keeps_the_approval_note_unless_the_person_replaces_it() {
    for note in [None, Some("updated")] {
        let ask = Reasked::saying(Some(
            answered(HumanApprovalProvenance::Once).with_feedback(note.map(str::to_owned)),
        ));
        let final_answer = stands(revalidated(
            &Rows::default(),
            &Heard::default(),
            &Moved(9, LiveToolAuthorityDecision::Allow),
            &ask,
            answered(HumanApprovalProvenance::Always).with_feedback(Some("original".into())),
            None,
        ));
        assert_eq!(final_answer.outcome.feedback(), Some(note.unwrap_or("original")));
        assert_eq!(final_answer.approval.provenance(), HumanApprovalProvenance::Once);
    }
}
