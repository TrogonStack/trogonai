use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_config::Limits as ContextLimits;
use trogonai_harness_contracts::PermissionTarget;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_contracts::{Scope, VisionMode};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::Tracer;
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_tooling::HookRuntime;
use trogonai_harness_tooling::command_admission::{PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{ModelId, ToolCallId, ToolLifecycleEvent, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

use super::*;
use crate::context_contract::{
    ContextProvider, InitialContextInput, LaterContextInput, ProviderContext, StaticContextInput, TransientContextInput,
};
use crate::gateway_step::SelectedDynamicTools;
use crate::parallel_execution::ToolRunError;
use crate::runtime_deps::LiveToolAuthorityDecision;
use crate::runtime_deps::ResolvedLiveToolAuthority;
use crate::runtime_deps::TextEmission;
use crate::tool_admission::PermissionRequestFailedError;
use crate::tool_batch::tests::{Heard, Publisher, Rows, batch_recording, call, ended, markers, preparation, rows};
use crate::tool_contracts::LivePermissionRevalidation;
use crate::tool_contracts::LiveToolAuthority;
use crate::tool_contracts::{
    SecondaryPublicationReport, SecondarySinkOutcome, SelectedDynamicTool, ToolExecutionRequest, ToolExecutionResult,
};
use crate::tool_preparation::NoClassification;
use crate::tool_preparation::tests::{configured, workspace};
use crate::turn_execution::advertised_dynamic_tool_names;
use crate::vision::VisionRoute;

/// A project with nothing to say about anything.
#[derive(Debug)]
pub(crate) struct Silent;

#[async_trait]
impl ContextProvider for Silent {
    fn id(&self) -> &str {
        "silent"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    async fn select_applicable_project_context(&self, _input: &LaterContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

/// Everything a person was shown of a step that ran on its own.
#[derive(Default)]
pub(crate) struct Surfaces {
    text: Mutex<Vec<String>>,
    feedback: Mutex<Vec<String>>,
}

impl Surfaces {
    fn feedback(&self) -> Vec<String> {
        self.feedback.lock().expect("no panic held what was said").clone()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Surfaces {
    async fn push_text(&self, emission: TextEmission) {
        self.text
            .lock()
            .expect("no panic held the text")
            .push(emission.text().to_owned());
    }
}

#[async_trait(?Send)]
impl DiffBlockSink for Surfaces {
    async fn push_diff_block(&self, _entry: &DiffEntryPayload) {}
}

#[async_trait(?Send)]
impl CommandOutputSink for Surfaces {
    async fn complete(&self, _lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        Ok(())
    }
}

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for Surfaces {
    async fn push_user_feedback(&self, text: &str) {
        self.feedback
            .lock()
            .expect("no panic held what was said")
            .push(text.to_owned());
    }
}

/// A publisher that draws nothing, the way a child's does.
fn draws_nothing() -> Publisher {
    Publisher(SecondaryPublicationReport {
        diff: SecondarySinkOutcome::Skipped,
        tracker: SecondarySinkOutcome::Skipped,
    })
}

/// A person who says no, and remembers being asked.
#[derive(Default)]
pub(crate) struct Refuses {
    asked: Mutex<Vec<String>>,
}

impl Refuses {
    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no panic held the answers").clone()
    }
}

#[async_trait(?Send)]
impl CallPermission for Refuses {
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
        Ok(PermissionOutcome::Refused {
            denial: DenialReason::UserDenied,
            requirement: None,
            tool_failure: None,
            feedback: Some("not that one".to_owned()),
            auto_review: None,
            rule: None,
        })
    }
}

/// A permission check the tool itself could not complete.
#[derive(Default)]
pub(crate) struct Preflight;

#[async_trait(?Send)]
impl CallPermission for Preflight {
    async fn decide<'grant>(
        &'grant self,
        _call: &ToolCall,
        _change: &'grant CallChange,
        _authority: Option<&ResolvedLiveToolAuthority>,
        _revalidation: Option<&LivePermissionRevalidation<'grant>>,
        _review: Option<ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        Ok(PermissionOutcome::tool_failure("that path is not a file"))
    }
}

/// A tool that ends the turn, and says what the model reads.
#[derive(Default)]
pub(crate) struct Ends {
    calls: Mutex<Vec<String>>,
}

impl Ends {
    fn ran(&self) -> Vec<String> {
        self.calls.lock().expect("no panic held the run").clone()
    }
}

#[async_trait(?Send)]
impl ToolExecutor for Ends {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.calls
            .lock()
            .expect("no panic held the run")
            .push(request.call.id.as_str().to_owned());
        Ok(ToolExecutionResult {
            finish_turn: true,
            ..ToolExecutionResult::success("that is everything")
        })
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

/// A person who says yes to everything, and remembers being asked.
#[derive(Default)]
pub(crate) struct Allows {
    asked: Mutex<Vec<String>>,
    readings: Mutex<Vec<Option<u64>>>,
    reviewed: Mutex<Vec<Option<ReviewedAgainst>>>,
}

/// What a reviewer would have been shown a call against: the call it
/// names, the model, and what the person asked for.
pub(crate) type ReviewedAgainst = (String, String, String);

impl Allows {
    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no panic held the answers").clone()
    }

    /// The turn each asking carried for a reviewer, in order.
    fn reviewed(&self) -> Vec<Option<ReviewedAgainst>> {
        self.reviewed.lock().expect("no panic held the reviews").clone()
    }

    /// Which authority revision each asking carried, in order.
    fn readings(&self) -> Vec<Option<u64>> {
        self.readings.lock().expect("no panic held the readings").clone()
    }
}

#[async_trait(?Send)]
impl CallPermission for Allows {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        _change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        _revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.asked
            .lock()
            .expect("no panic held the answers")
            .push(call.id.as_str().to_owned());
        self.reviewed
            .lock()
            .expect("no panic held the reviews")
            .push(review.map(|turn| {
                (
                    turn.target_call_id.as_str().to_owned(),
                    turn.model.as_str().to_owned(),
                    turn.current_root_request.to_owned(),
                )
            }));
        self.readings
            .lock()
            .expect("no panic held the readings")
            .push(authority.map(|resolved| resolved.authority.generation));
        Ok(PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary))
    }
}

/// The tools, which run and say what they were asked to run.
#[derive(Default)]
pub(crate) struct Ran {
    calls: Mutex<Vec<String>>,
    upfront: crate::tool_contracts::UpfrontMcpTools,
    /// What the catalog serves now, for a name asked about outside search.
    catalog: Vec<SelectedDynamicTool>,
}

impl Ran {
    fn ran(&self) -> Vec<String> {
        self.calls.lock().expect("no panic held the run").clone()
    }
}

#[async_trait(?Send)]
impl ToolExecutor for Ran {
    async fn upfront_mcp_tools(&self) -> crate::tool_contracts::UpfrontMcpTools {
        self.upfront.clone()
    }

    async fn resolve_unselected_mcp_tool(
        &self,
        name: &ToolName,
    ) -> Result<Option<SelectedDynamicTool>, crate::runtime_deps::ToolInquiryFailedError> {
        Ok(self.catalog.iter().find(|tool| tool.name == name.as_str()).cloned())
    }

    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.calls
            .lock()
            .expect("no panic held the run")
            .push(request.call.id.as_str().to_owned());
        Ok(ToolExecutionResult::success("read it"))
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

/// A tool that runs anything asked of it, remembers what the run seam
/// told it the turn had resolved dynamically call by call, and reports
/// back that running it is what resolved it, the way a real dynamic-tool
/// dispatch's `ToolObservations` would
/// (`tool_runtime::execution_result_from_dispatch`).
#[derive(Default)]
struct EchoesAdvertised {
    definition: Option<SelectedDynamicTool>,
    definition_error: bool,
    seen_bindings: Mutex<Vec<Option<McpToolBinding>>>,
    calls: Mutex<Vec<String>>,
    seen_advertised: Mutex<Vec<Vec<String>>>,
}

impl EchoesAdvertised {
    fn ran(&self) -> Vec<String> {
        self.calls.lock().expect("no panic held the run").clone()
    }

    fn seen_advertised(&self) -> Vec<Vec<String>> {
        self.seen_advertised.lock().expect("no panic held the run").clone()
    }
}

#[async_trait(?Send)]
impl ToolExecutor for EchoesAdvertised {
    async fn resolve_unselected_mcp_tool(
        &self,
        _name: &ToolName,
    ) -> Result<Option<SelectedDynamicTool>, crate::runtime_deps::ToolInquiryFailedError> {
        if self.definition_error {
            return Err(crate::runtime_deps::ToolInquiryFailedError::new("catalog unavailable"));
        }
        Ok(self.definition.clone())
    }

    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.calls
            .lock()
            .expect("no panic held the run")
            .push(request.call.id.as_str().to_owned());
        self.seen_advertised
            .lock()
            .expect("no panic held the run")
            .push(request.advertised_dynamic_tool_names.to_vec());
        self.seen_bindings
            .lock()
            .expect("bindings")
            .push(request.advertised_mcp_binding());
        Ok(ToolExecutionResult {
            selected_dynamic_tool: Some(self.definition.clone().unwrap_or_else(|| SelectedDynamicTool {
                name: request.call.name.as_str().to_owned(),
                schema_json: "{}".to_owned(),
                mcp_binding: None,
            })),
            ..ToolExecutionResult::success("resolved it")
        })
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

/// A turn's tool seams that allow everything and run everything.
///
/// Handed to `body` rather than returned, because the seams borrow a
/// judgement, a workspace and a project that only live for the call.
pub(crate) fn with_permissive_tools<T>(cancel: &CancelToken, body: impl FnOnce(&ToolDispatchSeams<'_>) -> T) -> T {
    with_permissive_tools_offering(cancel, crate::tool_contracts::UpfrontMcpTools::default(), body)
}

/// [`with_permissive_tools`], with an executor that offers `upfront` from a turn's first request.
pub(crate) fn with_permissive_tools_offering<T>(
    cancel: &CancelToken,
    upfront: crate::tool_contracts::UpfrontMcpTools,
    body: impl FnOnce(&ToolDispatchSeams<'_>) -> T,
) -> T {
    with_permissive_tools_serving(cancel, upfront, Vec::new(), body)
}

/// [`with_permissive_tools_offering`], over a catalog that resolves the tools in `catalog`.
pub(crate) fn with_permissive_tools_serving<T>(
    cancel: &CancelToken,
    upfront: crate::tool_contracts::UpfrontMcpTools,
    catalog: Vec<SelectedDynamicTool>,
    body: impl FnOnce(&ToolDispatchSeams<'_>) -> T,
) -> T {
    let files = workspace();
    let context = ContextRegistry::new(Arc::new(Silent));
    let limits = ContextLimits::default();
    let granted = SessionGrants::new();
    let permission = Allows::default();
    let executor = Ran {
        upfront,
        catalog,
        ..Ran::default()
    };
    let shown = Surfaces::default();
    let publisher = draws_nothing();
    configured(&files, &[], &NoClassification, cancel, |config| {
        body(&ToolDispatchSeams {
            preparation: config,
            permission: &permission,
            authority: None,
            context: &context,
            scope: ContextScope {
                turn: crate::context_contract::ContextTurnId::scoped("dispatch-test", 1),
                workspace_root: Path::new("/w"),
                access_scope: None,
                context_limits: &limits,
            },
            executor: &executor,
            validator: None,
            availability: None,
            surfaces: SerialCallSurfaces {
                text: &shown,
                diffs: Some(&shown),
                commands: Some(&shown),
                interactive: None,
                feedback: &shown,
                committed: &publisher,
                deferred: None,
                language: None,
            },
            run: GroupRunContext {
                root_user_intent: "",
                session_grants: &granted,
                advertised_dynamic_names: &[],
                max_tool_result_bytes: 64 * 1024,
            },
            skill_preparer: None,
        })
    })
}

fn an_attempt() -> SettledAttempt {
    SettledAttempt {
        request_messages: vec![Message::user("read both of these")],
        recovery_source_messages: Vec::new(),
        model: ModelId::new("a-model").expect("a usable model id"),
        vision_route: VisionRoute::NativeImages,
        vision_mode: VisionMode::Unavailable,
        recovery_strategy: None,
    }
}

/// How every row a step opened was closed, in the order they closed.
pub(crate) fn endings(sink: &Rows) -> Vec<ToolOutcomeKind> {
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

/// Everything a dispatched step is watched through.
struct Watched<'a> {
    rows: &'a Rows,
    heard: &'a Heard,
    shown: &'a Surfaces,
    cancel: &'a CancelToken,
}

/// Runs one step's calls the way a turn would, and says what came of it.
fn dispatch(
    sink: &Rows,
    heard: &Heard,
    shown: &Surfaces,
    permission: &dyn CallPermission,
    executor: &dyn ToolExecutor,
    mode: PermissionMode,
    calls: &[ToolCall],
) -> Result<StepDispatch, StepDispatchError> {
    let watched = Watched {
        rows: sink,
        heard,
        shown,
        cancel: &CancelToken::new(),
    };
    dispatch_under(
        None,
        &watched,
        permission,
        executor,
        mode,
        calls,
        StepAdvertisedDynamic::none(),
    )
    .map(|(outcome, _)| outcome)
}

/// What a step tells the tool seams the turn has resolved dynamically so
/// far, standing in for what
/// [`turn_execution`](crate::turn_execution) recomputes from
/// `TurnLoopState.selected_dynamic_tools` before every step.
#[derive(Clone, Copy)]
struct StepAdvertisedDynamic<'a> {
    names: &'a [String],
    tool_names: &'a [ToolName],
    /// Whether this step's calls are classified against `judgement`,
    /// `mutations` and `advertised_dynamic` at all.
    ///
    /// Bundled here rather than a ninth parameter on `dispatch_under`:
    /// [`deliver_step_context`] skips that classification entirely when a
    /// turn gathers no project context, which is also the one place
    /// `advertised_dynamic` is read for admission, so a test of it needs
    /// this on.
    context_enabled: bool,
}

impl StepAdvertisedDynamic<'_> {
    /// What the first step of a turn is told: nothing resolved yet.
    const fn none() -> Self {
        Self {
            names: &[],
            tool_names: &[],
            context_enabled: false,
        }
    }
}

/// The same, for a turn something outside the runtime is deciding for, and this
/// step told which dynamic tools the turn has resolved so far.
///
/// The turn-seed baked into `run`/`preparation` below is left at `&[]`
/// regardless of `advertised`, the way it is once a turn has taken its
/// first step: only [`StepDispatchSeams`]'s own fields carry what a later
/// step actually advertises.
fn dispatch_under(
    authority: Option<&dyn LiveToolAuthorityProvider>,
    watched: &Watched<'_>,
    permission: &dyn CallPermission,
    executor: &dyn ToolExecutor,
    mode: PermissionMode,
    calls: &[ToolCall],
    advertised: StepAdvertisedDynamic<'_>,
) -> Result<(StepDispatch, SelectedDynamicTools), StepDispatchError> {
    dispatch_publishing(
        &draws_nothing(),
        authority,
        watched,
        permission,
        executor,
        mode,
        calls,
        advertised,
    )
    .map(|(outcome, selected, _)| (outcome, selected))
}

/// The same, handing each committed change to `publisher`, and answering also
/// with what the step left for the model to read.
#[allow(clippy::too_many_arguments, reason = "a test harness taking each seam it varies")]
fn dispatch_publishing(
    publisher: &dyn CommittedFilePublisher,
    authority: Option<&dyn LiveToolAuthorityProvider>,
    watched: &Watched<'_>,
    permission: &dyn CallPermission,
    executor: &dyn ToolExecutor,
    mode: PermissionMode,
    calls: &[ToolCall],
    advertised: StepAdvertisedDynamic<'_>,
) -> Result<(StepDispatch, SelectedDynamicTools, Vec<Message>), StepDispatchError> {
    let Watched {
        rows: sink,
        heard,
        shown,
        cancel,
    } = *watched;
    let files = workspace();
    let scope = Scope::interactive("/w");
    let view = HookRuntime::new(Arc::new(Tracer::disabled())).freeze();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let describing = crate::tool_batch::tests::registry();
    let styles = markers();
    let row_context = rows(sink, &describing, &styles);
    let recording = batch_recording(&row_context, heard);
    let context = ContextRegistry::new(Arc::new(Silent));
    let limits = ContextLimits::default();
    let tracer = Tracer::disabled();
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    // The step loop writes down the message that asked for the calls
    // before it runs them.
    suffix.messages_mut().push(Message::Assistant {
        content: None,
        tool_calls: calls.to_vec(),
        provider_replay: None,
        standalone_response: false,
    });
    let mut batch = StepBatch::new();
    let mut validation_retry = TerminalValidationRetryState::default();
    let mut denials = TurnFileMutationDenials::default();
    let mut delivery_state = DeliveryState::default();
    let mut stable_prefix = Vec::new();
    let mut selected_dynamic_tools = SelectedDynamicTools::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    let granted = SessionGrants::new();

    configured(&files, &[], &NoClassification, cancel, |config| {
        let tools = ToolDispatchSeams {
            preparation: config,
            permission,
            authority,
            context: &context,
            scope: ContextScope {
                turn: crate::context_contract::ContextTurnId::scoped("dispatch-test", 2),
                workspace_root: Path::new("/w"),
                access_scope: None,
                context_limits: &limits,
            },
            executor,
            validator: None,
            availability: None,
            surfaces: SerialCallSurfaces {
                text: shown,
                diffs: Some(shown),
                commands: Some(shown),
                interactive: None,
                feedback: shown,
                committed: publisher,
                deferred: None,
                language: None,
            },
            run: GroupRunContext {
                root_user_intent: "",
                session_grants: &granted,
                advertised_dynamic_names: &[],
                max_tool_result_bytes: 64 * 1024,
            },
            skill_preparer: None,
        };
        block_on(dispatch_step_calls(
            StepDispatchSeams {
                tools: &tools,
                advertised_dynamic_names: advertised.names,
                advertised_mcp_bindings: &[],
                advertised_dynamic: advertised.tool_names,
                lifecycle: &lifecycle,
                rows: &row_context,
                recording: &recording,
                notices: heard,
                registry: &describing,
                tracer: &tracer,
                trace_context: TraceContext::default(),
                output: preparation(),
                turn: TurnId::new(7),
                step: StepId::new(2),
                permission_mode: mode,
                context_enabled: advertised.context_enabled,
                review_root: crate::review_turn::tests::ROOT,
            },
            StepDispatchState {
                statuses: &mut statuses,
                suffix: &mut suffix,
                batch: &mut batch,
                validation_retry: &mut validation_retry,
                denials: &mut denials,
                images: None,
                delivery_state: &mut delivery_state,
                stable_prefix: &mut stable_prefix,
                selected_dynamic_tools: &mut selected_dynamic_tools,
                identical_failure_escalation: &mut identical_failure_escalation,
            },
            &an_attempt(),
            calls,
        ))
    })
    .map(|outcome| (outcome, selected_dynamic_tools, suffix.into_messages()))
}

#[test]
fn each_call_is_decided_against_the_assistant_message_that_asked_for_it() {
    let sink = Rows::default();
    let heard = Heard::default();
    let permission = Allows::default();
    let calls = [call("a-call", "peek_file"), call("b-call", "peek_file")];

    dispatch(
        &sink,
        &heard,
        &Surfaces::default(),
        &permission,
        &Ran::default(),
        PermissionMode::Auto,
        &calls,
    )
    .expect("a step nothing refused");

    let against = |target: &str| (target.to_owned(), "a-model".to_owned(), "clean up the build".to_owned());
    assert_eq!(
        permission.reviewed(),
        vec![Some(against("a-call")), Some(against("b-call"))]
    );
}

#[test]
fn a_step_of_reads_a_person_never_has_to_see_runs_them_all_and_closes_every_row() {
    let sink = Rows::default();
    let heard = Heard::default();
    let permission = Allows::default();
    let runner = Ran::default();
    let calls = [call("a-call", "peek_file"), call("b-call", "peek_file")];

    let shown = Surfaces::default();

    let dispatched = dispatch(
        &sink,
        &heard,
        &shown,
        &permission,
        &runner,
        PermissionMode::Yolo,
        &calls,
    )
    .expect("a step nothing refused");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(permission.asked(), vec!["a-call".to_owned(), "b-call".to_owned()]);
    assert_eq!(runner.ran(), vec!["a-call".to_owned(), "b-call".to_owned()]);
    assert_eq!(
        endings(&sink),
        vec![ToolOutcomeKind::Completed, ToolOutcomeKind::Completed]
    );
}

#[test]
fn a_step_asking_about_a_call_one_at_a_time_asks_about_each_and_runs_it() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let runner = Ran::default();
    let calls = [call("a-call", "peek_file"), call("b-call", "peek_file")];

    let dispatched = dispatch(&sink, &heard, &shown, &permission, &runner, PermissionMode::Ask, &calls)
        .expect("a step a person allowed one call at a time");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(permission.asked(), vec!["a-call".to_owned(), "b-call".to_owned()]);
    assert_eq!(runner.ran(), vec!["a-call".to_owned(), "b-call".to_owned()]);
    assert_eq!(
        endings(&sink),
        vec![ToolOutcomeKind::Completed, ToolOutcomeKind::Completed]
    );
}

/// A tool that is stopped while it runs: the turn is cancelled out from under it.
struct StoppedWhileRunning<'a> {
    stop: &'a CancelToken,
}

#[async_trait(?Send)]
impl ToolExecutor for StoppedWhileRunning<'_> {
    async fn execute(&self, _request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.stop.cancel();
        Err(ToolRunError::Cancelled)
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

#[test]
fn a_call_stopped_while_it_ran_is_shown_as_one_that_may_have_run() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let cancel = CancelToken::new();
    let runner = StoppedWhileRunning { stop: &cancel };
    let calls = [call("a-call", "peek_file")];
    let watched = Watched {
        rows: &sink,
        heard: &heard,
        shown: &shown,
        cancel: &cancel,
    };

    let (dispatched, _) = dispatch_under(
        None,
        &watched,
        &permission,
        &runner,
        PermissionMode::Ask,
        &calls,
        StepAdvertisedDynamic::none(),
    )
    .expect("a stopped step is not an error");

    assert!(matches!(dispatched, StepDispatch::Stopped(_)), "{dispatched:?}");
    assert_eq!(ended(&sink), vec![("a-call".to_owned(), ToolOutcomeKind::Unknown)]);
}

/// Subagents where the slow one waits to see its sibling's finished row
/// before it answers, and may be stopped once it has.
struct GatedChildren<'a> {
    rows: &'a Rows,
    stop: Option<&'a CancelToken>,
    seen_at: Mutex<Option<usize>>,
}

impl<'a> GatedChildren<'a> {
    fn new(rows: &'a Rows, stop: Option<&'a CancelToken>) -> Self {
        Self {
            rows,
            stop,
            seen_at: Mutex::new(None),
        }
    }

    /// How many rows events there were when the slow child saw the fast
    /// child's preview, if it ever did.
    fn saw_fast_preview_at(&self) -> Option<usize> {
        *self.seen_at.lock().expect("no panic held the gate")
    }

    fn fast_preview_seen(&self) -> Option<usize> {
        let events = self.rows.events.lock().expect("no panic held the rows");
        events
            .iter()
            .any(|event| {
                matches!(
                    event,
                    ToolLifecycleEvent::Progress { id, text }
                        if id.call.as_str() == "fast" && text.contains("still running")
                )
            })
            .then_some(events.len())
    }
}

#[async_trait(?Send)]
impl ToolExecutor for GatedChildren<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        if request.call.id.as_str() == "slow" {
            for _ in 0..200 {
                if let Some(at) = self.fast_preview_seen() {
                    *self.seen_at.lock().expect("no panic held the gate") = Some(at);
                    break;
                }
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
            if let Some(stop) = self.stop {
                stop.cancel();
                return Err(ToolRunError::Cancelled);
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

/// Where the first row that ended sits among all the rows.
fn first_ending(sink: &Rows) -> usize {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .position(|event| matches!(event, ToolLifecycleEvent::Terminal(_)))
        .expect("the rows end")
}

#[test]
fn a_fast_subagent_shows_finished_while_its_gated_sibling_still_runs() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let children = GatedChildren::new(&sink, None);
    let calls = [a_child("slow", "audit storage"), a_child("fast", "inspect auth")];

    let dispatched = dispatch(
        &sink,
        &heard,
        &shown,
        &permission,
        &children,
        PermissionMode::Ask,
        &calls,
    )
    .expect("a step of subagents");

    assert!(matches!(dispatched, StepDispatch::Ran));
    let seen_at = children
        .saw_fast_preview_at()
        .expect("the slow child saw its sibling finish before it answered");
    assert!(seen_at <= first_ending(&sink));
    assert_eq!(
        ended(&sink),
        vec![
            ("slow".to_owned(), ToolOutcomeKind::Completed),
            ("fast".to_owned(), ToolOutcomeKind::Completed),
        ]
    );
}

#[test]
fn a_stop_during_a_subagent_group_ends_each_row_once_and_none_early() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let cancel = CancelToken::new();
    let children = GatedChildren::new(&sink, Some(&cancel));
    let calls = [a_child("slow", "audit storage"), a_child("fast", "inspect auth")];
    let watched = Watched {
        rows: &sink,
        heard: &heard,
        shown: &shown,
        cancel: &cancel,
    };

    let (dispatched, _) = dispatch_under(
        None,
        &watched,
        &permission,
        &children,
        PermissionMode::Ask,
        &calls,
        StepAdvertisedDynamic::none(),
    )
    .expect("a stopped step is not an error");

    match dispatched {
        StepDispatch::Stopped(Some(call)) => assert_eq!(call.id.as_str(), "slow"),
        other => panic!("the stop names the child it caught: {other:?}"),
    }
    let seen_at = children
        .saw_fast_preview_at()
        .expect("the slow child saw its sibling finish before the stop");
    assert!(seen_at <= first_ending(&sink));
    let rows = ended(&sink);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "slow");
    assert_eq!(rows[1].0, "fast");
    assert_ne!(rows[0].1, ToolOutcomeKind::Completed);
}

#[test]
fn a_call_a_person_refuses_is_written_down_and_the_step_goes_on() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Refuses::default();
    let runner = Ran::default();
    let calls = [call("a-call", "peek_file"), call("b-call", "peek_file")];

    let dispatched = dispatch(&sink, &heard, &shown, &permission, &runner, PermissionMode::Ask, &calls)
        .expect("a refusal the model reads rather than an error the turn ends on");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(
        permission.asked(),
        vec!["a-call".to_owned(), "b-call".to_owned()],
        "a refusal stops its own call and not the ones queued behind it"
    );
    assert!(runner.ran().is_empty());
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Denied, ToolOutcomeKind::Denied]);
    assert_eq!(
        shown.feedback(),
        vec!["not that one".to_owned(), "not that one".to_owned()],
        "what a person said while refusing reaches the surface as well as the model"
    );
}

#[test]
fn a_refusal_the_tool_itself_raised_reaches_the_model_rather_than_a_person() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Preflight;
    let runner = Ran::default();
    let calls = [call("a-call", "peek_file")];

    let dispatched = dispatch(&sink, &heard, &shown, &permission, &runner, PermissionMode::Ask, &calls)
        .expect("a preflight failure the model reads");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert!(runner.ran().is_empty());
    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Failed]);
    assert!(
        shown.feedback().is_empty(),
        "a refusal the tool raised is the model's to read, not a person's"
    );
}

#[test]
fn a_call_that_asks_for_the_turn_to_end_leaves_the_calls_behind_it_unrun() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let runner = Ends::default();
    let calls = [call("a-call", "peek_file"), call("b-call", "peek_file")];

    let dispatched = dispatch(&sink, &heard, &shown, &permission, &runner, PermissionMode::Ask, &calls)
        .expect("a call that owns its own ending");

    assert!(
        matches!(&dispatched, StepDispatch::Finished(told) if told == "that is everything"),
        "the ending carries what the model reads"
    );
    assert_eq!(
        runner.ran(),
        vec!["a-call".to_owned()],
        "a stopped step must exit the tool loop"
    );
    assert_eq!(
        permission.asked(),
        vec!["a-call".to_owned()],
        "nothing queued behind an ending is even asked about"
    );
}

#[test]
fn a_step_that_asked_for_nothing_runs_nothing() {
    let sink = Rows::default();
    let heard = Heard::default();
    let permission = Allows::default();
    let runner = Ran::default();

    let shown = Surfaces::default();

    let dispatched = dispatch(&sink, &heard, &shown, &permission, &runner, PermissionMode::Yolo, &[])
        .expect("a step with nothing in it");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert!(runner.ran().is_empty());
    assert!(endings(&sink).is_empty());
}

#[test]
fn a_dynamic_tool_selected_in_step_one_is_advertised_in_step_twos_preparation_and_run_seams() {
    let permission = Allows::default();
    let runner = EchoesAdvertised::default();
    let spy_search = ToolName::new("spy_search").expect("a well-formed tool name");

    // Step one: the turn already advertises `spy_search` as a candidate, as if an earlier
    // step had discovered it, and this is the call that resolves it. `EchoesAdvertised`
    // reports back a `selected_dynamic_tool` the way a real dynamic-tool dispatch's
    // `ToolObservations` would (`tool_runtime::execution_result_from_dispatch`).
    let first_sink = Rows::default();
    let first_heard = Heard::default();
    let first_shown = Surfaces::default();
    let first_watched = Watched {
        rows: &first_sink,
        heard: &first_heard,
        shown: &first_shown,
        cancel: &CancelToken::new(),
    };
    let first_step = [call("a-call", "spy_search")];

    let (dispatched, selected) = dispatch_under(
        None,
        &first_watched,
        &permission,
        &runner,
        PermissionMode::Yolo,
        &first_step,
        StepAdvertisedDynamic {
            names: &["spy_search".to_owned()],
            tool_names: std::slice::from_ref(&spy_search),
            context_enabled: true,
        },
    )
    .expect("a step nothing refused");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(runner.ran(), vec!["a-call".to_owned()]);
    assert_eq!(endings(&first_sink), vec![ToolOutcomeKind::Completed]);
    assert_eq!(
        selected.as_slice(),
        [SelectedDynamicTool {
            name: "spy_search".to_owned(),
            schema_json: "{}".to_owned(),
            mcp_binding: None,
        }],
        "dispatch records the resolved call in the turn accumulator"
    );

    let (names, tool_names) = advertised_dynamic_tool_names(&selected);

    // Step two: the same name, now advertised from what step one really
    // resolved rather than a hand-built accumulator, is a candidate the
    // preparation seam waves through and the run seam is told about.
    let second_sink = Rows::default();
    let second_heard = Heard::default();
    let second_shown = Surfaces::default();
    let second_watched = Watched {
        rows: &second_sink,
        heard: &second_heard,
        shown: &second_shown,
        cancel: &CancelToken::new(),
    };
    let second_step = [call("b-call", "spy_search")];

    let (dispatched, _second_selected) = dispatch_under(
        None,
        &second_watched,
        &permission,
        &runner,
        PermissionMode::Yolo,
        &second_step,
        StepAdvertisedDynamic {
            names: &names,
            tool_names: &tool_names,
            context_enabled: true,
        },
    )
    .expect("a step nothing refused");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(runner.ran(), vec!["a-call".to_owned(), "b-call".to_owned()]);
    assert_eq!(endings(&second_sink), vec![ToolOutcomeKind::Completed]);
    assert_eq!(
        runner.seen_advertised(),
        vec![vec!["spy_search".to_owned()], vec!["spy_search".to_owned()],],
        "the run seam carries the same fresh list the preparation seam waved the call through on"
    );
}

#[test]
fn an_unadvertised_mcp_definition_is_bound_before_the_permission_ladder() {
    let definition = SelectedDynamicTool {
        name: "mcp_docs_read".to_owned(),
        schema_json: r#"{"name":"mcp_docs_read","description":"Read docs","inputSchema":{"type":"object"}}"#.to_owned(),
        mcp_binding: Some(trogonai_harness_types::McpToolBinding {
            runtime_generation: 1,
            connection_generation: 2,
            catalog_generation: 3,
            auth_generation: 4,
            authority_id: 5,
            definition_digest: trogonai_harness_types::ContentHash::of(b"remembered definition"),
        }),
    };
    let binding = definition.mcp_binding;
    let runner = EchoesAdvertised {
        definition: Some(definition),
        ..EchoesAdvertised::default()
    };
    let permission = Allows::default();
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let cancel = CancelToken::new();
    let watched = Watched {
        rows: &sink,
        heard: &heard,
        shown: &shown,
        cancel: &cancel,
    };
    dispatch_under(
        None,
        &watched,
        &permission,
        &runner,
        PermissionMode::Yolo,
        &[call("remembered", "mcp_docs_read")],
        StepAdvertisedDynamic::none(),
    )
    .expect("the step settles");
    assert_eq!(runner.seen_advertised(), vec![vec!["mcp_docs_read".to_owned()]]);
    assert_eq!(permission.asked(), vec!["remembered".to_owned()]);
    assert_eq!(*runner.seen_bindings.lock().expect("bindings"), vec![binding]);
}

#[test]
fn failed_or_invalid_remembered_definitions_do_not_gain_advertised_authority() {
    for (name, schema, bound, failed) in [
        (
            "mcp_other",
            r#"{"name":"mcp_other","description":"Other","inputSchema":{}}"#,
            true,
            false,
        ),
        (
            "mcp_docs_read",
            r#"{"name":"mcp_docs_read","description":"Docs","inputSchema":{}}"#,
            false,
            false,
        ),
        ("mcp_docs_read", "{}", true, false),
        (
            "mcp_docs_read",
            r#"{"name":"mcp_docs_read","description":"Docs","inputSchema":{}}"#,
            true,
            true,
        ),
    ] {
        let definition = SelectedDynamicTool {
            name: name.to_owned(),
            schema_json: schema.to_owned(),
            mcp_binding: bound.then(|| McpToolBinding {
                runtime_generation: 1,
                connection_generation: 2,
                catalog_generation: 3,
                auth_generation: 4,
                authority_id: 5,
                definition_digest: trogonai_harness_types::ContentHash::of(b"definition"),
            }),
        };
        let runner = EchoesAdvertised {
            definition: Some(definition),
            definition_error: failed,
            ..EchoesAdvertised::default()
        };
        let permission = Allows::default();
        let sink = Rows::default();
        let heard = Heard::default();
        let shown = Surfaces::default();
        let cancel = CancelToken::new();
        let watched = Watched {
            rows: &sink,
            heard: &heard,
            shown: &shown,
            cancel: &cancel,
        };
        let result = dispatch_under(
            None,
            &watched,
            &permission,
            &runner,
            PermissionMode::Yolo,
            &[call("remembered", "mcp_docs_read"), call("ordinary", "peek_file")],
            StepAdvertisedDynamic::none(),
        );
        assert!(result.is_ok(), "a catalog problem must not abort unrelated work");
        assert!(runner.seen_advertised().iter().all(Vec::is_empty));
        assert!(
            runner
                .seen_bindings
                .lock()
                .expect("bindings")
                .iter()
                .all(Option::is_none)
        );
    }
}

/// Something outside the runtime deciding, which answers the same way every time.
struct Decides {
    decision: LiveToolAuthorityDecision,
    generation: u64,
    read: Mutex<Vec<(String, PermissionTarget)>>,
}

impl Decides {
    fn saying(decision: LiveToolAuthorityDecision) -> Self {
        Self {
            decision,
            generation: 7,
            read: Mutex::new(Vec::new()),
        }
    }

    /// What each reading was taken about, in order.
    fn read(&self) -> Vec<(String, PermissionTarget)> {
        self.read.lock().expect("no panic held the readings").clone()
    }
}

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for Decides {
    async fn resolve(
        &self,
        _call: &ToolCall,
        _workspace_root: &WorkspaceRoot,
        target: &str,
        target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        self.read
            .lock()
            .expect("no panic held the readings")
            .push((target.to_owned(), target_kind));
        Ok(ResolvedLiveToolAuthority {
            authority: LiveToolAuthority::new(self.generation, "root", PermissionMode::Ask),
            decision: self.decision,
        })
    }
}

/// A call the workspace can resolve a target for.
fn a_read(id: &str) -> ToolCall {
    a_read_of(id, r#"{"path":"/w/note.txt"}"#)
}

/// A read whose arguments are `arguments`, verbatim.
fn a_read_of(id: &str, arguments: &str) -> ToolCall {
    let mut call = call(id, "read_file");
    call.arguments_json = arguments.to_owned();
    call
}

fn a_command_in(id: &str, cwd: &str) -> ToolCall {
    let mut call = call(id, "run_command");
    call.arguments_json = serde_json::json!({"command": "pwd", "cwd": cwd}).to_string();
    call
}

#[test]
fn a_call_on_a_turn_a_host_decides_for_is_asked_about_under_the_reading_taken_for_it() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let runner = Ran::default();
    let host = Decides::saying(LiveToolAuthorityDecision::Allow);

    let watched = Watched {
        rows: &sink,
        heard: &heard,
        shown: &shown,
        cancel: &CancelToken::new(),
    };
    let (dispatched, _) = dispatch_under(
        Some(&host),
        &watched,
        &permission,
        &runner,
        PermissionMode::Ask,
        &[a_read("a-call")],
        StepAdvertisedDynamic::none(),
    )
    .expect("a call the host allows");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(
        host.read(),
        vec![
            ("/w/note.txt".to_owned(), PermissionTarget::PathExisting),
            ("/w/note.txt".to_owned(), PermissionTarget::PathExisting),
        ],
        "each reading covers the call target, including a fresh authority check after the answer"
    );
    assert_eq!(
        permission.readings(),
        vec![Some(7)],
        "the ladder is handed the reading rather than deciding without it"
    );
    assert_eq!(runner.ran(), vec!["a-call".to_owned()]);
}

#[test]
fn a_call_the_host_refuses_is_written_down_without_anybody_being_asked() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let runner = Ran::default();
    let host = Decides::saying(LiveToolAuthorityDecision::Deny);

    let watched = Watched {
        rows: &sink,
        heard: &heard,
        shown: &shown,
        cancel: &CancelToken::new(),
    };
    let (dispatched, _) = dispatch_under(
        Some(&host),
        &watched,
        &permission,
        &runner,
        PermissionMode::Ask,
        &[a_read("a-call"), a_read("b-call")],
        StepAdvertisedDynamic::none(),
    )
    .expect("a refusal the step carries on past");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert!(
        permission.asked().is_empty(),
        "a refusal nobody was asked about is not a denial a person answered"
    );
    assert!(runner.ran().is_empty());
    assert_eq!(
        host.read().len(),
        2,
        "a later call must read fresh authority instead of abandoning the step"
    );
}

#[test]
fn a_turn_nobody_outside_decides_for_takes_no_reading_at_all() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let runner = Ran::default();

    let dispatched = dispatch(
        &sink,
        &heard,
        &shown,
        &permission,
        &runner,
        PermissionMode::Ask,
        &[a_read("a-call")],
    )
    .expect("a call nothing outside is deciding for");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(
        permission.readings(),
        vec![None],
        "an absent live-tool authority reaches the hook as no authority"
    );
    assert_eq!(runner.ran(), vec!["a-call".to_owned()]);
}

#[test]
fn a_call_the_host_cannot_be_asked_about_reaches_the_model_and_the_step_goes_on() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Surfaces::default();
    let permission = Allows::default();
    let runner = Ran::default();
    let host = Decides::saying(LiveToolAuthorityDecision::Allow);

    let watched = Watched {
        rows: &sink,
        heard: &heard,
        shown: &shown,
        cancel: &CancelToken::new(),
    };
    let (dispatched, _) = dispatch_under(
        Some(&host),
        &watched,
        &permission,
        &runner,
        PermissionMode::Ask,
        &[
            a_read_of("no-path", r#"{"file":"/w/note.txt"}"#),
            a_read_of("no-home", r#"{"path":"~/notes.md"}"#),
            a_command_in("nowhere", "/tmp/calqtest"),
            a_read("a-call"),
        ],
        StepAdvertisedDynamic::none(),
    )
    .expect("a call the model can correct must not end the turn");

    assert!(matches!(dispatched, StepDispatch::Ran));
    assert_eq!(runner.ran(), vec!["a-call".to_owned()]);
    let ended = ended(&sink);
    for refused in ["no-path", "no-home", "nowhere"] {
        assert!(
            ended
                .iter()
                .any(|(id, kind)| id == refused && *kind == ToolOutcomeKind::Failed),
            "{refused} ends as a failure the model reads: {ended:?}"
        );
    }
}

/// Every change it was handed, by path.
#[derive(Default)]
struct Published(Mutex<Vec<String>>);

#[async_trait(?Send)]
impl CommittedFilePublisher for Published {
    async fn publish(
        &self,
        handoff: &trogonai_harness_tooling::mutation_apply::CommittedFileHandoff,
    ) -> SecondaryPublicationReport {
        self.0
            .lock()
            .expect("no panic held the changes")
            .push(handoff.tracker.raw_path.clone());
        SecondaryPublicationReport {
            diff: SecondarySinkOutcome::Published,
            tracker: SecondarySinkOutcome::Published,
        }
    }
}

/// A program that changed two files, and is stopped after when told to be.
struct ChangesTwoFiles<'a> {
    stop: Option<&'a CancelToken>,
    /// Whether the change hook of a call it makes in turn has all it needs.
    may_change_files: Mutex<Option<bool>>,
}

#[async_trait(?Send)]
impl ToolExecutor for ChangesTwoFiles<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        *self.may_change_files.lock().expect("no panic held the run") =
            request.approver.map(|approver| approver.changes.is_some());
        let mut result = ToolExecutionResult::success("[files this script changed]\n- edited a.rs\n- edited b.rs");
        result.script_changes = crate::script_run::ScriptChanges {
            committed: ["/w/a.rs", "/w/b.rs"]
                .map(crate::tool_batch::tests::committed_at)
                .into(),
            may_have_changed: true,
            ran_commands: false,
        };
        if let Some(stop) = self.stop {
            stop.cancel();
            result.status = crate::tool_contracts::ToolExecutionStatus::Failure;
        }
        Ok(result)
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

#[test]
fn what_a_program_changed_is_published_and_kept_whether_or_not_the_turn_is_stopped() {
    for stopped in [false, true] {
        let (sink, heard, shown) = (Rows::default(), Heard::default(), Surfaces::default());
        let cancel = CancelToken::new();
        let runner = ChangesTwoFiles {
            stop: stopped.then_some(&cancel),
            may_change_files: Mutex::default(),
        };
        let published = Published::default();
        let (dispatched, _, messages) = dispatch_publishing(
            &published,
            None,
            &Watched {
                rows: &sink,
                heard: &heard,
                shown: &shown,
                cancel: &cancel,
            },
            &Allows::default(),
            &runner,
            PermissionMode::Ask,
            &[call("script", "run_script")],
            StepAdvertisedDynamic::none(),
        )
        .expect("a step");

        assert_eq!(
            *runner.may_change_files.lock().expect("no panic held the run"),
            Some(true)
        );
        assert_eq!(
            *published.0.lock().expect("no panic held the changes"),
            ["/w/a.rs", "/w/b.rs"],
            "stopped: {stopped}"
        );
        // A stopped turn has no call left without an answer: this one says what it did.
        match (stopped, dispatched) {
            (false, StepDispatch::Ran) | (true, StepDispatch::Stopped(None)) => {}
            (_, other) => panic!("stopped: {stopped}: {other:?}"),
        }
        let kept = messages.iter().any(|message| {
            matches!(message, Message::ToolResult { tool_call_id, content, .. }
                if tool_call_id.as_str() == "script" && content.contains("- edited b.rs"))
        });
        assert!(kept, "stopped: {stopped}: {messages:?}");
        // It ran and says what it did, so its row does not say it may have run.
        let ending = if stopped {
            ToolOutcomeKind::Failed
        } else {
            ToolOutcomeKind::Completed
        };
        assert_eq!(ended(&sink), vec![("script".to_owned(), ending)]);
    }
}

/// A program that ran a command and changed no file, stopped after it.
struct RanACommand<'a>(&'a CancelToken);

#[async_trait(?Send)]
impl ToolExecutor for RanACommand<'_> {
    async fn execute(&self, _request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.0.cancel();
        let mut result = ToolExecutionResult::failure("[commands this script ran]\n- `make`: exit code 0");
        result.script_changes.ran_commands = true;
        Ok(result)
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

#[test]
fn a_program_stopped_after_a_command_keeps_the_account_of_it() {
    let (sink, heard, shown) = (Rows::default(), Heard::default(), Surfaces::default());
    let cancel = CancelToken::new();
    let published = Published::default();
    let (dispatched, _, messages) = dispatch_publishing(
        &published,
        None,
        &Watched {
            rows: &sink,
            heard: &heard,
            shown: &shown,
            cancel: &cancel,
        },
        &Allows::default(),
        &RanACommand(&cancel),
        PermissionMode::Ask,
        &[call("script", "run_script")],
        StepAdvertisedDynamic::none(),
    )
    .expect("a step");
    assert!(matches!(dispatched, StepDispatch::Stopped(None)), "{dispatched:?}");
    let kept = messages.iter().any(|message| {
        matches!(message, Message::ToolResult { tool_call_id, content, .. }
            if tool_call_id.as_str() == "script" && content.contains("- `make`: exit code 0"))
    });
    assert!(kept, "{messages:?}");
    assert_eq!(ended(&sink), vec![("script".to_owned(), ToolOutcomeKind::Failed)]);
}
