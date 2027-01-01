//! What a child session answers when the agent runtime asks its host something.
//!
//! [`ToolWorld`]: crate::subagent_adapter::context::ToolWorld
//! [`Config`]: crate::subagent_adapter::context::Config

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::Scope;
use trogonai_harness_contracts::failure::ExecutionFailure;
use trogonai_harness_contracts::provider::VerifiedAttachments;
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_gateway::error_message;
use trogonai_harness_gateway::trace::CallOrigin;
use trogonai_harness_gateway::{Cancelled, CancelledError, Capabilities, CapabilityResolver};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_images::ImageCatalog;
use trogonai_harness_mcp::access_policy::View;
use trogonai_harness_mcp::model_catalog::{Availability, ServerSummary, Snapshot, render as render_catalog};
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_subagent::admission::AdmissionSnapshot;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::parent_delivery_projector::{PreparedTurn, TurnAcknowledgement};
use trogonai_harness_subagent::queue::QueuedMessage;
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::compatibility::AmbiguousCompatibility;
use trogonai_harness_tooling::label::ActionInput;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_tooling::{AutomaticReview, CallJudgement, CommandHost};
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_types::{HttpStatus, Message, ModelId, ToolCall, ToolName, TurnId, TurnSource, WorkId};
use trogonai_harness_workspace::AccessScope;

use crate::attempt_loop::TurnCredential;
use crate::context_contract::{ContextScope, ContextTurnId, GatheredContextSnapshot};
use crate::execution_memory::mask_text_for_display;
use crate::gateway_step::TurnAccounting;
use crate::lifecycle::LifecycleContext;
use crate::parallel_execution::ToolRunError;
use crate::permission_ladder::TurnCallPermission;
use crate::prompt_queue::{
    AgentTurnSettings, PermissionSnapshot, PromptDelivery, PromptRoute, QueuedPrompt, QueuedRecovery,
};
use crate::runtime_config::{GatewayTarget, RootAuthority, RuntimeConfig, StepBudget, SystemPreamble};
use crate::runtime_deps::{
    CommittedFilePublisher, DiffMarkerStyles, LiveToolAuthorityProvider, ParentTurnDeliveryAck,
    PreparedParentTurnContext, ReportedUsage, TextEmission, TurnOutcomeRecorder, UsageTally,
};
use crate::step_dispatch::{GroupRunContext, SerialCallSurfaces, ToolDispatchSeams};
use crate::subagent_adapter::context::{Config, Context};
use crate::subagent_adapter::live::{ChildHttpFailures, ChildLiveRecord, ChildRecoveryCheckpoints};
use crate::subagent_adapter::permission::SelectedDynamicTools;
use crate::subagent_adapter::tools::{ChildTools, UnpropagatedGrants};
use crate::subagent_execution::services::{NormalAgentError, run_normal_agent_turn};
use crate::subagent_execution::turn_context::TurnContext;
use crate::tool_batch::OutputPreparation;
use crate::tool_contracts::{SecondaryPublicationReport, SecondarySinkOutcome};
use crate::tool_preparation::PreparationConfig;
use crate::tool_presentation::ToolActionDescriber;
use crate::tool_runtime::{ChildCalls, ToolMachine};
use crate::turn_execution::{TurnRun, TurnRunSeams};

mod constants;
pub mod context;
pub mod live;
pub mod permission;
pub mod steering;
pub mod tools;

pub use crate::constants::COMMITTED_FILE_HANDOFF_UNPUBLISHED;
use crate::constants::VISION_TOOL_NAME;
use crate::subagent_adapter::constants::AGENT_TURN_FAILED;

/// The MCP servers a child may address, as the model is told about them.
///
/// A child is told about the servers its own captured authority names and no others, and every
/// one of them is reported ready: the view exists because the authority walk already decided
/// what this child can reach, so reachability is not a second question.
///
/// A child with no captured view is told about nothing rather than about the
/// parent's servers.
#[must_use]
pub fn model_catalog_for_view(view: Option<&View>) -> Snapshot {
    let Some(view) = view else {
        return Snapshot::default();
    };
    Snapshot {
        servers: view
            .servers
            .iter()
            .map(|server| ServerSummary {
                name: server.name.clone(),
                availability: Availability::Ready,
                tool_count: Some(view.tools.iter().filter(|tool| tool.server_name == server.name).count()),
            })
            .collect(),
    }
}

/// The parent's capability resolver, as one child turn sees it.
///
/// The parent's resolver is the one that knows the catalog it waited for or the configured
/// provider it is bound to, so a child reads it rather than a lookup of its own; a cancelled
/// child stops before asking it anything.
#[derive(Clone, Copy)]
pub struct ChildCapabilities<'a> {
    parent: &'a dyn CapabilityResolver,
    cancel: &'a CancelToken,
}

impl<'a> ChildCapabilities<'a> {
    /// Reads `parent`'s answers until `cancel` stops this child.
    #[must_use]
    pub fn inherit(parent: &'a dyn CapabilityResolver, cancel: &'a CancelToken) -> Self {
        Self { parent, cancel }
    }
}

impl CapabilityResolver for ChildCapabilities<'_> {
    fn available(&self, model: &ModelId) -> Capabilities {
        self.parent.available(model)
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        if self.cancel.is_cancelled() {
            return Err(CancelledError);
        }
        self.parent.resolve(model)
    }

    fn resolve_for_request(
        &self,
        model: &ModelId,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<Capabilities, Cancelled> {
        if self.cancel.is_cancelled() {
            return Err(CancelledError);
        }
        self.parent.resolve_for_request(model, cancel)
    }

    fn note_image_admission(&self, model: &ModelId, support: trogonai_harness_gateway::ImageInputSupport) {
        self.parent.note_image_admission(model, support);
    }

    fn catalog_unavailable(&self) -> bool {
        self.parent.catalog_unavailable()
    }
}

/// Tool names advertised to a child, without the nested subagent tool.
#[must_use]
pub fn child_visible_tool_names(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| name.as_str() != "subagent")
        .cloned()
        .collect()
}

/// The tools a child turn is offered: exactly the names its admission carries,
/// as `registry` declares them.
///
/// Nothing is added here. A child narrowed to reading was narrowed when its
/// authority was resolved, so what it is shown and what each of its calls is
/// checked against come from the same list.
#[must_use]
pub fn offered_tool_specs(admission: &AdmissionSnapshot, registry: &Registry) -> Vec<ToolSpec> {
    admission
        .tool_names
        .iter()
        .filter_map(|name| registry.get(name))
        .map(|tool| tool.spec().clone())
        .collect()
}

/// Tool schemas advertised to a child, without the nested subagent tool.
#[must_use]
pub fn without_subagent_tools(tools: &[ToolSpec]) -> Vec<ToolSpec> {
    tools
        .iter()
        .filter(|tool| tool.name.as_str() != "subagent")
        .cloned()
        .collect()
}

/// Whether two optional credential fields are both absent or equal.
#[must_use]
pub fn optional_credential_field_equal(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// The line naming what a call is doing, for a person watching the child.
///
/// `runtimeDeps` installs this same function under both
/// `describe_tool_action` and `describe_tool_action_completed`: a child names a
/// finished call exactly the way it named the running one, where an interactive
/// surface would switch to the past tense.
///
/// # Errors
///
/// Returns [`AmbiguousCompatibility`] when more than one registered tool claims
/// the command line the call carries.
pub fn tool_action_label(
    registry: &Registry,
    call: &ToolCall,
    workspace_root: &str,
    file_display_path: Option<&str>,
) -> Result<String, AmbiguousCompatibility> {
    let input = ActionInput::new(registry, call).in_workspace(workspace_root);
    match file_display_path {
        Some(path) => input.showing_file(path),
        None => input,
    }
    .plain_label()
}

/// The same line, said as the refusal it turned out to be.
///
/// # Errors
///
/// See [`tool_action_label`].
pub fn denied_tool_action_label(
    registry: &Registry,
    call: &ToolCall,
    workspace_root: &str,
    file_display_path: Option<&str>,
    label: &str,
) -> Result<String, AmbiguousCompatibility> {
    let action = tool_action_label(registry, call, workspace_root, file_display_path)?;
    Ok(format!("{label}: {action}"))
}

/// What the model is told about a call of `tool_name` that could not run.
///
/// [`ToolRunError::label`] is what `@errorName` was: a token the model can compare, not a
/// sentence.
#[must_use]
pub fn tool_execution_failure_body(tool_name: &ToolName, error: &ToolRunError) -> String {
    ExecutionFailure::from_error_name(tool_name.clone(), error.label()).to_json()
}

/// One acknowledgement, on the shape the agent runtime asks for.
///
/// The projector's shape is the better typed of the two: identifiers are
/// [`trogonai_harness_types::SessionId`], the delivery is a value object, and the discovery
/// window is one optional pair that cannot be half filled in. The runtime's contract sits above
/// `trogonai-harness-subagent` and cannot name any of that, so it carries strings, flat offsets
/// and two independent optionals.
fn delivery_ack(acknowledgement: &TurnAcknowledgement) -> ParentTurnDeliveryAck {
    let discovery = acknowledgement.discovery;
    ParentTurnDeliveryAck {
        child_id: acknowledgement.child_id.as_str().to_owned(),
        target_session_id: acknowledgement.target_session_id.as_str().to_owned(),
        through_sequence: acknowledgement.delivery.sequence,
        delivery_id: acknowledgement.delivery.delivery_id.as_str().to_owned(),
        start_offset: acknowledgement.delivery.start_offset,
        end_offset: acknowledgement.delivery.end_offset,
        total_bytes: acknowledgement.delivery.total_bytes,
        discovery_start_offset: discovery.map(|window| window.start_offset),
        discovery_next_offset: discovery.map(|window| window.next_offset),
    }
}

/// What a parent turn should take in from its children, for the runtime.
#[must_use]
pub fn parent_turn_context(prepared: &PreparedTurn) -> PreparedParentTurnContext {
    PreparedParentTurnContext {
        content: prepared.content.clone(),
        acknowledgements: prepared.acknowledgements.iter().map(delivery_ack).collect(),
    }
}

/// How the turn answers, with the model's effort taken from the admission.
///
/// The admission is what decides effort, so it wins here rather than at each call site.
#[must_use]
pub fn turn_settings(configured: AgentTurnSettings, admission: &AdmissionSnapshot) -> AgentTurnSettings {
    AgentTurnSettings {
        effort: admission.effort.clone(),
        ..configured
    }
}

/// What a child's own session gives the turn it runs next.
#[derive(Debug)]
pub struct ChildTurnStart {
    /// The turn's [`TurnContext::turn_id`].
    pub turn_id: TurnId,
    /// What the child has said and done so far.
    pub history: Vec<HistoryTurn>,
    /// The interrupted turn this one resumes, if any.
    pub recovery_checkpoint: Option<RecoveryCheckpoint>,
}

/// What a child's turn is queued as.
///
/// It sets that flag from whether the checkpoint is present, and [`QueuedRecovery`] already
/// carries the flag inside the checkpoint it is about, so the pair cannot disagree.
#[must_use]
pub fn queued_prompt(
    start: ChildTurnStart,
    message: &QueuedMessage,
    admission: &AdmissionSnapshot,
    route: PromptRoute,
    provider: trogonai_harness_types::ProviderId,
    configured: AgentTurnSettings,
) -> QueuedPrompt {
    let ChildTurnStart {
        turn_id,
        history,
        recovery_checkpoint,
    } = start;
    let mut grants = SessionGrants::new();
    for grant in &admission.grants {
        grants.allow(grant.clone());
    }
    QueuedPrompt {
        turn_id,
        steering_receipt: None,
        prompt: message.content.clone(),
        provider,
        route,
        permission: PermissionSnapshot {
            mode: admission.permission_mode,
        },
        history,
        root_user_intent_context: message.root_user_intent_context.clone(),
        grants,
        agent_settings: turn_settings(configured, admission),
        recovery: recovery_checkpoint.map(|checkpoint| QueuedRecovery {
            checkpoint,
            source_already_presented: true,
        }),
        recovery_continuation: crate::prompt_queue::RecoveryContinuation::Faulted,
        images: Vec::new(),
        authorized_image_catalog: ImageCatalog::default(),
        skill_bindings: Vec::new(),
        skill_display_spans: Vec::new(),
        review_draft: None,
        context_snapshot: GatheredContextSnapshot::default(),
        snapshot_file_holds: Vec::new(),
        delivery: PromptDelivery::default(),
    }
}

/// What the caller is told a finished child turn came to.
///
/// A committed partial history preserves evidence without proving that the
/// child's work completed.
///
/// # Errors
///
/// Returns [`ServiceError::Cancelled`] for an interrupted turn and
/// [`ServiceError::ProviderFailed`] for a failed or unfinished turn.
pub fn run_outcome(outcome: Option<TurnPresentationOutcome>) -> Result<RunOutcome, ServiceError> {
    match outcome {
        Some(TurnPresentationOutcome::Completed) => Ok(RunOutcome::Completed),
        Some(TurnPresentationOutcome::Paused) => Ok(RunOutcome::Paused),
        Some(TurnPresentationOutcome::Interrupted) => Err(ServiceError::Cancelled),
        Some(TurnPresentationOutcome::Failed) | None => Err(ServiceError::ProviderFailed),
    }
}

/// What a child shows of one piece of the runtime's text.
///
/// A child drops [`TextEmission::AssistantSource`] and shows the other two, because a parent
/// reads the rendered form and the raw source would be the same turn twice.
#[must_use]
pub fn live_text(emission: &TextEmission) -> Option<&str> {
    match emission {
        TextEmission::AssistantStarted | TextEmission::AssistantSource(_) => None,
        TextEmission::AssistantRendered(text) | TextEmission::Operational(text) => Some(text),
    }
}

/// What a turn records when the gateway refused its request.
///
/// The code and the detail are one value rather than two loose strings, because
/// `TurnContext::set_failure_diagnostic` takes them as a pair and this is the only thing that
/// produces that pair.
///
/// The sink trait still carries it, so an implementation takes it and ignores it; nothing a
/// person is shown here depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpFailureDiagnostic {
    detail: String,
}

impl HttpFailureDiagnostic {
    /// The code every gateway refusal is filed under.
    pub const CODE: &'static str = "provider_http_error";

    /// Reads the refusal into what a person is shown, with secrets masked.
    #[must_use]
    pub fn of(status: HttpStatus, detail: &str) -> Self {
        Self {
            detail: mask_text_for_display(&error_message(status, detail)),
        }
    }

    /// The code the diagnostic is filed under.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        Self::CODE
    }

    /// What the refusal said, once it is safe to show.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// The catalog half of what a child says before its first request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogAddition {
    /// The system message, absent when the catalog rendered to nothing.
    pub message: Option<Message>,
    /// Said only when servers were dropped to stay inside the budget.
    pub notice: Option<String>,
}

/// Renders the servers a child was admitted to into what goes in its prompt.
///
/// A child admitted to no server is told nothing about MCP: it can reach none,
/// and a `<none />` catalog would only name tools it cannot use.
#[must_use]
pub fn catalog_addition(view: Option<&View>) -> CatalogAddition {
    let snapshot = model_catalog_for_view(view);
    if snapshot.servers.is_empty() {
        return CatalogAddition {
            message: None,
            notice: None,
        };
    }
    let section = render_catalog(&snapshot);
    CatalogAddition {
        message: (!section.text.is_empty()).then(|| Message::system(section.text)),
        notice: section.notice,
    }
}

/// The three values the adapter keeps for itself over one child turn.
///
/// So nothing here needs the turn, which is why these two seams land ahead of the rest of the
/// adapter: they were never waiting on `runNormalAgentTurn`.
#[derive(Debug, Default)]
pub struct TurnTally {
    input_tokens: Cell<u64>,
    output_tokens: Cell<u64>,
    outcome: Cell<Option<TurnPresentationOutcome>>,
}

impl TurnTally {
    /// A turn that has spent nothing and ended no way yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What the prompts have cost so far.
    #[must_use]
    pub fn input_tokens(&self) -> u64 {
        self.input_tokens.get()
    }

    /// What the completions have cost so far.
    #[must_use]
    pub fn output_tokens(&self) -> u64 {
        self.output_tokens.get()
    }

    /// How the turn ended, or `None` if it has not said.
    #[must_use]
    pub fn outcome(&self) -> Option<TurnPresentationOutcome> {
        self.outcome.get()
    }
}

#[async_trait(?Send)]
impl UsageTally for TurnTally {
    async fn report_usage(&self, usage: ReportedUsage) {
        if let Some(input) = usage.input {
            self.input_tokens.set(input);
        }
        if let Some(output) = usage.output {
            self.output_tokens.set(output);
        }
    }
}

#[async_trait(?Send)]
impl TurnOutcomeRecorder for TurnTally {
    async fn finalize_turn(&self, outcome: TurnPresentationOutcome) {
        self.outcome.set(Some(outcome));
    }
}

/// What a tool call's row says, backed by [`tool_action_label`] and
/// [`denied_tool_action_label`].
///
/// Reached through [`ToolActionDescriber`] rather than called directly,
/// because that is the seam [`TurnRunSeams::describer`] expects. The
/// reference assigns the same function, `describeToolAction`, to both
/// `describe_tool_action` and `describe_tool_action_completed`;
/// [`Self::describe_completed`] keeps that by delegating to [`Self::describe`]
/// rather than repeating its body.
///
/// [`ToolActionDescriber`]'s three methods return a bare `String`, with
/// nowhere to report [`AmbiguousCompatibility`]. A call these functions
/// cannot describe uniquely is described by that error's own message instead
/// of being dropped from the row it would have labeled.
///
/// [`TurnRunSeams::describer`]: crate::turn_execution::TurnRunSeams::describer
pub struct Describer<'a> {
    registry: &'a Registry,
    workspace_root: &'a str,
}

impl<'a> Describer<'a> {
    /// A describer over `registry`, showing paths relative to `workspace_root`.
    #[must_use]
    pub const fn new(registry: &'a Registry, workspace_root: &'a str) -> Self {
        Self {
            registry,
            workspace_root,
        }
    }
}

impl ToolActionDescriber for Describer<'_> {
    fn describe(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        tool_action_label(self.registry, call, self.workspace_root, file_display_path)
            .unwrap_or_else(|error| error.to_string())
    }

    fn describe_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        self.describe(call, file_display_path, advertised_dynamic_tool_names)
    }

    fn describe_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        denied_tool_action_label(self.registry, call, self.workspace_root, file_display_path, label)
            .unwrap_or_else(|error| error.to_string())
    }
}

/// A child's committed changes, which nothing outside its transcript draws.
///
/// A child has no diff panel and no change tracker of its own: what it changed reaches a person
/// through the parent that asked for it.
struct ChangesNobodyElseDraws;

#[async_trait(?Send)]
impl CommittedFilePublisher for ChangesNobodyElseDraws {
    async fn publish(&self, _handoff: &CommittedFileHandoff) -> SecondaryPublicationReport {
        SecondaryPublicationReport {
            diff: SecondarySinkOutcome::Skipped,
            tracker: SecondarySinkOutcome::Skipped,
        }
    }
}

/// The grants a child starts its turn holding.
///
/// Nothing widens it: a child has no person watching it to widen it with.
fn admitted_grants(admission: &AdmissionSnapshot) -> SessionGrants {
    let mut grants = SessionGrants::new();
    for grant in &admission.grants {
        grants.allow(grant.clone());
    }
    grants
}

struct ChildCallExecutor<'a> {
    tools: &'a ChildTools<'a>,
    dispatch: Option<&'a dyn crate::subagent_execution::tool_host_runtime::permission::ChildDispatchFactory>,
    admission: &'a AdmissionSnapshot,
    live: &'a dyn trogonai_harness_mcp::runtime::LiveViewProvider,
    world: &'a context::ToolWorld<'a>,
    advertised: &'a [String],
}

#[async_trait(?Send)]
impl crate::runtime_deps::ToolExecutor for ChildCallExecutor<'_> {
    async fn execute(
        &self,
        request: crate::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Result<crate::tool_contracts::ToolExecutionResult, ToolRunError> {
        // A host with no per-call dispatch runs the call on the child's own
        // machine, under the call's own id: the world's context was built
        // before any call arrived, and the dispatcher's authority, a host
        // tool's replay ledger and a retained change all name the call by
        // the id its context carries.
        let original = self.tools.machine();
        let rekeyed;
        let parts;
        let machine = match self.dispatch {
            None => {
                rekeyed = original
                    .context
                    .for_call(request.call.id.clone())
                    .with_trace_parent(request.trace_parent);
                ToolMachine {
                    context: &rekeyed,
                    ..*original
                }
            }
            Some(dispatch) => {
                parts = dispatch.for_call(&request);
                ToolMachine {
                    dispatcher: parts.dispatcher(),
                    context: parts.context(),
                    clock: original.clock,
                    dynamic_tools: original.dynamic_tools,
                    admission: original.admission,
                    directory: original.directory,
                    approver: request.approver,
                    mutations: original.mutations,
                    journal: original.journal,
                    script_replay: None,
                    turn_source: original.turn_source,
                    subagent: original.subagent,
                }
            }
        };
        ChildTools::new(&machine, self.advertised)
            .with_captured_access(self.admission, self.live)
            .with_catalog(self.world.catalog, self.world.capability_search)
            .execute(request)
            .await
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        self.tools.format_error(tool_name, error)
    }
}

/// Runs one child's queued turn to an ending.
///
/// Everything `runtimeDeps` assembles as twenty-eight function pointers off one context pointer
/// is, here, [`TurnRunSeams`]'s fields: most of them `&context` itself, through the trait
/// implementations in [`crate::subagent_adapter::context`], and the rest the wrapper seams in
/// [`crate::subagent_adapter::live`].
///
/// `session_child_capability`, one of those fifteen, has no counterpart in
/// [`RuntimeConfig`] at all: the capability it names is reached lower in the
/// pipeline, at the tool-execution seams in
/// [`crate::executed_call`], from the same
/// [`TurnContext`] this function already holds. Threading a second handle to
/// it through here would be a second way to reach the same lock.
///
/// # Errors
///
/// [`ServiceError::Cancelled`] for a turn cancelled before it opened,
/// [`ServiceError::ToolProgressStalled`] for a turn whose tool steps stopped
/// producing new evidence, [`ServiceError::StepLimitReached`],
/// [`ServiceError::TokenLimitReached`] and [`ServiceError::ReportDue`] for a
/// turn that ran out of steps, tokens or time before reporting, [`ServiceError::ProviderFailed`] for every other way
/// the turn can fail to
/// finish. [`ServiceError::AdmissionFailed`] is not reachable from this
/// function: nothing here re-runs admission.
pub async fn run(
    config: Config<'_>,
    turn: &mut TurnContext<'_>,
    message: QueuedMessage,
    admission: AdmissionSnapshot,
    cancel: &CancelToken,
) -> Result<RunOutcome, ServiceError> {
    run_with_permission_prompter(config, turn, message, admission, cancel, None).await
}

/// Runs a child with its host's durable route to the parent approval surface.
pub async fn run_with_permission_prompter(
    config: Config<'_>,
    turn: &mut TurnContext<'_>,
    message: QueuedMessage,
    admission: AdmissionSnapshot,
    cancel: &CancelToken,
    prompter: Option<&dyn trogonai_harness_permissions::Prompter>,
) -> Result<RunOutcome, ServiceError> {
    run_with_permission_dispatch(config, turn, message, admission, cancel, prompter, None).await
}

/// Runs a child with durable approval forwarding and per-call surface dispatch.
pub async fn run_with_permission_dispatch(
    config: Config<'_>,
    turn: &mut TurnContext<'_>,
    message: QueuedMessage,
    admission: AdmissionSnapshot,
    cancel: &CancelToken,
    prompter: Option<&dyn trogonai_harness_permissions::Prompter>,
    dispatch: Option<&dyn crate::subagent_execution::tool_host_runtime::permission::ChildDispatchFactory>,
) -> Result<RunOutcome, ServiceError> {
    let child_id = turn.child_id().cloned();
    let start = ChildTurnStart {
        turn_id: turn.turn_id(),
        history: turn.session_runtime().snapshot_history(),
        recovery_checkpoint: turn.snapshot_recovery_checkpoint(),
    };
    let tracer = Arc::clone(turn.tracer());
    let clock = Arc::clone(turn.clock());
    let timer = turn.timer();

    let child_live_view = live::ChildLiveView::new(turn);
    let mut steering_boundary =
        steering::ChildSteeringBoundary::new(Rc::clone(turn.worker_runtime()), Arc::clone(&tracer));
    let context = Context::new(config, turn, admission, cancel);

    let route = PromptRoute {
        model: context.admission().model.clone(),
        authorization: context.config().authorization.clone(),
        credential_source: context.config().credential_source,
    };
    let configured = AgentTurnSettings {
        result_limit: OutputLimit::resolved(context.config().max_tool_result_bytes),
        first_call_tool_choice: context.config().first_call_tool_choice.clone(),
        fast_mode: context.config().fast_mode,
        service_tier: context.config().service_tier,
        routing: context.config().routing.clone(),
        ..AgentTurnSettings::default()
    };
    let settled_settings = turn_settings(configured.clone(), context.admission());

    let (root_user_messages, root_user_evidence_complete) = message
        .root_user_evidence
        .as_ref()
        .map_or_else(|| (Vec::new(), false), |evidence| (evidence.messages().to_vec(), true));
    let authority = RootAuthority {
        origin: ReviewOrigin::Subagent,
        context: message.root_user_intent_context.clone(),
        messages: root_user_messages,
        evidence_complete: root_user_evidence_complete,
        current_prompt_is_root_authority: false,
    };

    let workspace_root_path = context
        .config()
        .workspace_root
        .as_ref()
        .map_or_else(PathBuf::new, |root| root.as_path().to_path_buf());
    let subagent_ordinal = tracer.next_subagent();
    let mut scope = Scope::subagent(workspace_root_path);
    if let Some(id) = &child_id {
        scope = scope.in_session(id.clone());
    }
    let scope = scope.numbered(subagent_ordinal.get());

    let runtime_config = RuntimeConfig {
        request_policy: Default::default(),
        preamble: SystemPreamble {
            system_prompt: context.config().system_prompt.clone(),
            custom_tool_guidance: context.config().custom_tool_guidance.clone(),
            skills_section: context.config().skills_prompt_section.clone(),
            skills_omitted: context.config().skills_omitted,
            explicit_skills_section: context.config().explicit_skills_prompt_section.clone(),
            turn_guidance: context.config().turn_guidance.clone(),
            definition: context.config().definition,
        },
        gateway: GatewayTarget::new(
            context.config().gateway_chat_url.clone(),
            context.config().gateway_retry_count,
        ),
        // Nobody watches a child while it runs, and the model that delegated
        // to it learns nothing from a failure, so a child spends its last step
        // telling that model what it got done instead of failing with nothing
        // to show.
        steps: StepBudget::of(context.config().agent_step_limit).wrapping_up(),
        turn_tokens: context.config().turn_tokens,
        // The child's own ceiling, when it was given one; its parent's is
        // enforced through `parent_budget` below.
        session_tokens: context.config().session_tokens,
        history: crate::runtime_config::HistoryStrategy::default(),
        tool_progress: crate::runtime_config::ToolProgressPolicy::default(),
        replies: Default::default(),
        responses: Default::default(),
        prompt_cache_key: None,
        tool_errors: Default::default(),
        tool_descriptions: Default::default(),
        settings: settled_settings,
        cancel: context.cancel().clone(),
        recovery_pause: None,
        review_enabled: false,
        finish_review: None,
        project_notes: None,
        session_history_note: None,
        notes_review: None,
        workspace_root: context.config().workspace_root.clone(),
        access_scope: context.config().access_scope.clone(),
        authority,
        tool_result_dir: None,
        subagent: Some(subagent_ordinal),
        context_limits: context.config().context_limits,
        run_clock: context.config().run_clock.map(crate::run_clock::RunClock::for_subagent),
        // A child is held to a contract only when one is handed to it, which
        // the subagent request cannot do yet.
        contract: crate::contract_gate::ContractSlot::default(),
    };

    // What this turn of the child spends, under its own ceiling.
    let child_spent = crate::session_spend::SessionTokens::default();

    let offered_tools = offered_tool_specs(context.admission(), context.config().tool_registry);
    let vision_tool_registered = offered_tools.iter().any(|spec| spec.name.as_str() == VISION_TOOL_NAME);

    let prompt = queued_prompt(
        start,
        &message,
        context.admission(),
        route,
        context.config().provider,
        configured,
    );

    let workspace_root_str = runtime_config.workspace_root().to_str().unwrap_or("");
    let describer = Describer::new(context.config().tool_registry, workspace_root_str);
    let http_failures = ChildHttpFailures::new(context.turn());
    let recovery_checkpoints = ChildRecoveryCheckpoints::new(context.turn());
    let live_record = ChildLiveRecord::new(context.turn());
    let diff_markers = DiffMarkerStyles::default();
    let images = VerifiedAttachments::none();

    let observation = context
        .config()
        .observation
        .as_ref()
        .zip(context.turn().borrow().active_work_id())
        .map(|(parent, work)| parent.child(work.clone()));
    let telemetry = context
        .config()
        .telemetry
        .as_ref()
        .map(|child| child.turn(subagent_ordinal));
    let mut accounting = TurnAccounting {
        clock: &*clock,
        origin: CallOrigin {
            turn: context.config().parent_calls.and_then(|parent| parent.turn),
            step: None,
            subagent: Some(subagent_ordinal),
        },
        cancel: context.cancel(),
        observation: observation.as_ref(),
        telemetry: telemetry.as_ref(),
        network: context.config().parent_calls.map(|parent| parent.journal),
    };

    let world = &context.config().tools;
    let advertised_dynamic_names: Vec<String> = context
        .admission()
        .integration_names
        .iter()
        .map(|integration| integration.as_str().to_owned())
        .collect();
    let advertised_dynamic = context.admission().integration_names.clone();
    let machine = ToolMachine {
        dispatcher: world.dispatcher,
        context: world.tool_context,
        clock: &*clock,
        dynamic_tools: world.dynamic_tools,
        admission: world.admission,
        directory: None,
        approver: None,
        mutations: world.file_mutations,
        journal: world.journal,
        script_replay: None,
        // Every checkpoint of this turn keeps its number: see `TurnContext::turn_id`.
        turn_source: TurnSource::Durable,
        subagent: Some(ChildCalls {
            ordinal: subagent_ordinal,
            session: child_id.as_ref(),
        }),
    };
    let child_tools = ChildTools::new(&machine, &advertised_dynamic_names)
        .with_captured_access(context.admission(), &child_live_view)
        .with_catalog(world.catalog, world.capability_search);
    let child_executor = ChildCallExecutor {
        tools: &child_tools,
        dispatch,
        admission: context.admission(),
        live: &child_live_view,
        world,
        advertised: &advertised_dynamic_names,
    };
    let command = CommandHost {
        workspace_root: world.workspace_root,
        resolver: world.resolver,
        target_os: world.target_os,
        login_shell: world.login_shell,
    };
    let dynamic_catalog = SelectedDynamicTools::new(&machine, &advertised_dynamic_names);
    let judgement = CallJudgement {
        registry: context.config().tool_registry,
        targets: world.targets,
        context: world.tool_context,
        command: &command,
        dynamic: &dynamic_catalog,
    };
    let review = AutomaticReview {
        reviewer: world.reviewer,
        tracer: &tracer,
    };
    let session_grants = admitted_grants(context.admission());
    let access_scope = context
        .config()
        .access_scope
        .clone()
        .unwrap_or_else(|| AccessScope::primary_only(world.workspace_root.clone()));
    let permission = TurnCallPermission::new(
        &judgement,
        &context.admission().rules,
        &access_scope,
        Some(&context.admission().permission_state),
        &review,
        world.sandbox_default,
        context.admission().permission_mode,
        session_grants.clone(),
        &UnpropagatedGrants,
        &tracer,
        TraceContext::default(),
    );
    let permission = match dispatch.and_then(|host| host.approval_policy()) {
        Some(policy) => permission.with_approval_policy(policy),
        None => permission,
    };
    let permission = crate::subagent_execution::tool_host_runtime::permission::ChildCallPermission {
        inner: &permission,
        judgement: &judgement,
        prompter,
        next_request: std::cell::Cell::new(1),
    };
    let preparation_config = PreparationConfig {
        judgement: &judgement,
        mutations: world.mutations,
        advertised_dynamic: &advertised_dynamic,
        cancel: context.cancel(),
        classifiers: world.classifiers,
    };
    let host_decides = context.turn().borrow().has_live_authority();
    let context_turn_id = {
        let turn = context.turn().borrow();
        let discriminator = turn.active_work_id().map_or("active", WorkId::as_str);
        ContextTurnId::from_parts(context.admission().source_id.as_str(), discriminator)
    };
    let tool_seams = ToolDispatchSeams {
        preparation: &preparation_config,
        permission: &permission,
        authority: host_decides.then_some(&context as &dyn LiveToolAuthorityProvider),
        context: world.project,
        scope: ContextScope {
            turn: context_turn_id,
            workspace_root: runtime_config.workspace_root(),
            access_scope: Some(&access_scope),
            context_limits: &context.config().context_limits,
        },
        executor: &child_executor,
        validator: Some(&child_tools),
        availability: Some(&child_tools),
        surfaces: SerialCallSurfaces {
            text: &live_record,
            diffs: Some(&live_record),
            commands: Some(&live_record),
            interactive: None,
            feedback: &live_record,
            committed: &ChangesNobodyElseDraws,
            deferred: None,
            language: None,
        },
        run: GroupRunContext {
            root_user_intent: message
                .root_user_intent_context
                .as_ref()
                .map_or("", RootUserContext::as_str),
            session_grants: &session_grants,
            advertised_dynamic_names: &advertised_dynamic_names,
            max_tool_result_bytes: OutputLimit::resolved(context.config().max_tool_result_bytes).max_bytes,
        },
        skill_preparer: None,
    };

    let capabilities = ChildCapabilities::inherit(context.config().capabilities, context.cancel());
    let seams = TurnRunSeams {
        capabilities: &capabilities,
        surface: &context,
        parent: Some(&context),
        providers: &context,
        credential: TurnCredential {
            active: context.config().authorization.clone(),
            source: context.config().credential_source,
            account_id: context.config().account_id.as_ref(),
            bound_host_provider: None,
            refresher: None,
        },
        accounting: &mut accounting,
        checkpoints: Some(&recovery_checkpoints),
        failed_prompt_restorer: None,
        session_writer: None,
        advisor: None,
        clock: &*clock,
        timer,
        text: &live_record,
        notices: &live_record,
        errors: &http_failures,
        statuses: &live_record,
        rows: &live_record,
        describer: &describer,
        registry: context.config().tool_registry,
        diff_markers: &diff_markers,
        progress: None,
        semantic: None,
        usage: Some(&context),
        // A child's replies count against its own tally and are charged to
        // every session above it, so delegating cannot escape a ceiling.
        session_spent: Some(&child_spent),
        parent_budget: context.config().parent_budget.as_ref(),
        rejected: None,
        failed: None,
        full_detail: None,
        inner_usage: None,
        activity: None,
        preparation: OutputPreparation {
            store_available: false,
            limit: OutputLimit::resolved(context.config().max_tool_result_bytes),
        },
        closing: &context,
        lifecycle: LifecycleContext::new(&context.config().lifecycle_view, &scope),
        tools: &tool_seams,
        tracer: &tracer,
        context: TraceContext::default(),
        steering: Some(&mut steering_boundary),
        subagent_status_renderer: None,
        model_call: context.config().model_call.as_deref(),
        adoptions: None,
        history_recovery: None,
    };

    let turn_run = TurnRun {
        config: &runtime_config,
        job: &prompt,
        context_enabled: context.config().context_enabled,
        images: &images,
        vision_tool_registered,
        offered_tools,
    };

    if let Err(error) = run_normal_agent_turn(seams, turn_run).await {
        return Err(match error {
            NormalAgentError::Cancelled => ServiceError::Cancelled,
            NormalAgentError::AgentExecutionFailed(cause) => {
                context
                    .turn()
                    .borrow()
                    .set_failure_diagnostic(AGENT_TURN_FAILED, &mask_text_for_display(&cause.to_string()));
                ServiceError::ProviderFailed
            }
        });
    }

    child_run_outcome(context.outcome(), context.failed_turn_cause())
}

fn child_run_outcome(
    outcome: Option<TurnPresentationOutcome>,
    cause: Option<crate::finalization::FailedTurnCause>,
) -> Result<RunOutcome, ServiceError> {
    match (outcome, cause) {
        (
            Some(TurnPresentationOutcome::Failed),
            Some(
                crate::finalization::FailedTurnCause::ToolProgressStalled
                | crate::finalization::FailedTurnCause::LiveOperationWaitExceeded,
            ),
        ) => Err(ServiceError::ToolProgressStalled),
        (Some(TurnPresentationOutcome::Failed), Some(crate::finalization::FailedTurnCause::StepLimitReached)) => {
            Err(ServiceError::StepLimitReached)
        }
        (Some(TurnPresentationOutcome::Failed), Some(crate::finalization::FailedTurnCause::TokenLimitReached)) => {
            Err(ServiceError::TokenLimitReached)
        }
        (Some(TurnPresentationOutcome::Failed), Some(crate::finalization::FailedTurnCause::ReportDue)) => {
            Err(ServiceError::ReportDue)
        }
        (outcome, _) => run_outcome(outcome),
    }
}

#[cfg(test)]
mod tests;
