//! What one child turn is run with, and what it accumulates while it runs.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_config::context_limits::Limits as ContextLimits;
use trogonai_harness_contracts::provider::{StreamProvider, ToolChoice};
use trogonai_harness_contracts::{PermissionTarget, ToolContext};
use trogonai_harness_gateway::CapabilityResolver;
use trogonai_harness_gateway::ChatUrl;
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::auto_review::AutomaticReviewer;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_subagent::admission::AdmissionSnapshot;
use trogonai_harness_subagent::communication::ParentAcknowledgement;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::parent_delivery_projector::{DiscoveryWindow, TurnAcknowledgement};
use trogonai_harness_tooling::resolved_admission::HostSandboxDefault;
use trogonai_harness_tooling::{Dispatcher, HookRuntimeView, Registry};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_workspace::PathResolver;
use trogonai_harness_workspace::{AccessScope, WorkspaceRoot};

use crate::attempt_loop::TurnProviders;
use crate::context_contract::Registry as ContextRegistry;
use crate::context_contract::{ContextProvider, Interactivity, StaticContextInput, TransientContextInput};
use crate::finalization::{FailedTurnCause, TurnClosing, TurnClosingError};
use crate::model_call_hook::ModelCallHook;
use crate::runtime_deps::{
    AuthorityUnreadableError, LiveToolAuthorityProvider, ParentTurnDeliveryAck, PreparedParentTurnContext,
    ReportedUsage, ResolvedLiveToolAuthority, SurfaceContext, UsageTally,
};
use crate::subagent_adapter::{catalog_addition, parent_turn_context};
use crate::subagent_execution::tool_host_runtime::runtime::Runtime;
use crate::tool_preparation::CallClassifier;
use crate::tool_runtime::{FileMutationMachine, ToolCallJournal};
use crate::turn_execution::ParentTurnContext;
use trogonai_harness_mcp::runtime::{DynamicToolAdmission, DynamicToolCaller};
use trogonai_harness_subagent::execution::capture::CommitError;
use trogonai_harness_types::history::FinishedPrompt;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{Disposition, Message, TurnId, WorkId};

use crate::subagent_execution::turn_context::{TurnContext, TurnUsage};

/// Everything a child's calls are judged, decided and run against.
///
/// Nothing here is settled per call or per step, so the child is handed the whole of it once,
/// when it is built.
pub struct ToolWorld<'call> {
    /// The tools this session registered, under the gate that admits them.
    pub dispatcher: &'call Dispatcher,
    /// What one call is run against.
    pub tool_context: &'call ToolContext,
    /// What runs a dynamic MCP tool, when the session has an MCP runtime.
    pub dynamic_tools: Option<&'call Arc<dyn DynamicToolCaller>>,
    /// What validates dynamic MCP calls against their captured authority.
    pub admission: Option<&'call dyn DynamicToolAdmission>,
    /// What projects the captured MCP catalog.
    pub catalog: Option<&'call dyn trogonai_harness_mcp::runtime::DynamicToolCatalog>,
    /// The surface configured skill search used by capability search.
    pub capability_search: Option<&'call trogonai_harness_tools::capability_search::CapabilitySearchTool>,
    /// What a file change is carried out against, when the host has one.
    pub file_mutations: Option<&'call FileMutationMachine<'call>>,
    /// Where a finished call is written down, when anywhere.
    pub journal: Option<&'call dyn ToolCallJournal>,
    /// The project a command's own paths are resolved inside.
    ///
    /// Not [`Config::workspace_root`], which is the root the child's prompt and
    /// its context gathering are written against and which a child may not
    /// have. A command always runs somewhere.
    pub workspace_root: &'call WorkspaceRoot,
    /// How a path argument becomes a target.
    pub targets: &'call WorkspaceTargets,
    /// How a path is resolved against the project.
    pub resolver: &'call PathResolver,
    /// How a change to a file is read and resolved before anyone decides it.
    pub mutations: &'call FileTargetPreparer,
    /// The questions asked about a call before anyone decides it.
    pub classifiers: &'call dyn CallClassifier,
    /// Who is asked what the entries a call names are about.
    pub project: &'call ContextRegistry,
    /// Who a call the rules escalated is put to, when anyone.
    pub reviewer: Option<&'call dyn AutomaticReviewer>,
    /// What the host does about a command nothing else settled.
    pub sandbox_default: HostSandboxDefault,
    /// The kind of machine the commands run on.
    pub target_os: TargetOs,
    /// The shell a command is run under, when the host has one.
    pub login_shell: Option<&'call Path>,
}

impl<'call> ToolWorld<'call> {
    /// Bundles what one child's calls are judged, decided and run against.
    ///
    /// A plain constructor over a struct whose fields are already public: the
    /// value is a caller-visible bundle, in the shape `trogonai-harness-acp`'s own
    /// `AcpAdmission` already takes its inputs in (its `CommandHost`,
    /// `CallJudgement` and `ResolvedAdmission`), not a computation over them,
    /// so nothing here resolves, defaults or validates any of the fifteen
    /// pieces its caller hands over.
    #[expect(clippy::too_many_arguments, reason = "Retained for the owning runtime integration.")]
    #[must_use]
    pub fn new(
        dispatcher: &'call Dispatcher,
        tool_context: &'call ToolContext,
        dynamic_tools: Option<&'call Arc<dyn DynamicToolCaller>>,
        file_mutations: Option<&'call FileMutationMachine<'call>>,
        journal: Option<&'call dyn ToolCallJournal>,
        workspace_root: &'call WorkspaceRoot,
        targets: &'call WorkspaceTargets,
        resolver: &'call PathResolver,
        mutations: &'call FileTargetPreparer,
        classifiers: &'call dyn CallClassifier,
        project: &'call ContextRegistry,
        reviewer: Option<&'call dyn AutomaticReviewer>,
        sandbox_default: HostSandboxDefault,
        target_os: TargetOs,
        login_shell: Option<&'call Path>,
    ) -> Self {
        Self {
            dispatcher,
            tool_context,
            dynamic_tools,
            admission: None,
            catalog: None,
            capability_search: None,
            file_mutations,
            journal,
            workspace_root,
            targets,
            resolver,
            mutations,
            classifiers,
            project,
            reviewer,
            sandbox_default,
            target_os,
            login_shell,
        }
    }
}

/// Everything about a child session that is settled before its turn begins.
///
/// `tool_context` is a `tool_runtime.Context`, the 90 field record
/// [`crate::tool_runtime`] says outright there is no such value here.
///
/// Of its 26 assignments, seven are DENIALS rather than values: `interactive = false`, five
/// interactive-progress hooks cleared to null, and `mcp_access = .disabled` wherever there is
/// no captured view. An eighth points `on_background_url_ready` at a sink that discards.
///
/// The clearest evidence that the wide record is an interactive session's shape
/// is its own default: `lifecycle_scope` defaults to `.kind = .interactive`, and
/// the subagent path must overwrite it to say it is not. The function exists to
/// say what a subagent turn does not get.
///
/// The exact partition, since the number in this doc was wrong once already. The
/// record has 90 fields, 23 required and 67 defaulted. `toolContext` writes 26 of
/// them, 9 onto required fields and 17 onto defaulted ones. That leaves 14 fields
/// required and untouched, which are the only ones the template genuinely
/// supplies and so the only real obligations, and 50 defaulted fields it never
/// touches at all.
///
/// So the field is dropped because a subagent's tool context is a narrower type than a
/// session's, not because its payload was small.
///
/// That is a seven field per-call value about one invocation, sharing only the name.
///
/// The providers themselves are still configuration, so they stay, as a slice of what to ask
/// rather than as a thing that holds them.
///
/// It and `runtimeDeps` between them read fourteen further values off `config.tool_context`:
/// `api_key`, `gateway_team`, `credential_source`, `max_tool_result_bytes`,
/// `first_call_tool_choice`, `fast_mode`, `workspace_root`, `gateway_retry_count`,
/// `gateway_chat_url`, `agent_step_limit`, `access_scope`, `context_limits`,
/// `agent_stream_provider` and `tool_registry`. Every one of them is a value a child turn
/// genuinely consumes, not a copy of the session's 90 field record, so they land here as fields
/// rather than growing `run`'s own parameter list: a fourteen-parameter signature is the bundle
/// this struct already exists to be, wearing a disguise. The 90 field session `ToolContext`
/// stays dissolved; this is the dozen-odd values of it a subagent actually reads.
///
/// The capability resolver is the parent's own, wrapped by
/// [`crate::subagent_adapter::ChildCapabilities`] so a cancelled child does no resolver work.
///
/// No fifteenth field carries a subagent ordinal. `Scope::for_subagent`, the retired
/// constructor that forced `Some(n)` for every subagent-kind scope, could not have built this
/// state at all; see the test naming it in `trogonai_harness_contracts/src/hook.rs`.
///
/// [`TurnRunSeams`]: crate::turn_execution::TurnRunSeams
pub struct Config<'call> {
    /// The runtime this child's tool calls reach its parent through.
    pub host: &'call Runtime<'call>,
    /// Everything this child's calls are judged, decided and run against.
    pub tools: ToolWorld<'call>,
    /// What the model is told it is.
    pub system_prompt: String,
    /// The skills the model is told about.
    pub skills_prompt_section: String,
    /// Whether `skills_prompt_section` left skills out for size.
    pub skills_omitted: bool,
    /// The skills the model was told to use by name.
    pub explicit_skills_prompt_section: String,
    /// What each of the model's turns carries beside the request.
    pub turn_guidance: String,
    /// The digest of the definition the prompt and guidance came from.
    pub definition: Option<trogonai_harness_types::ContentHash>,
    /// What the model is told about tools the runtime did not write.
    pub custom_tool_guidance: String,
    /// Who is asked what this project's context is.
    pub context_providers: &'call [&'call dyn ContextProvider],
    /// Whether they are asked at all.
    pub context_enabled: bool,
    /// What the project says about itself.
    pub project_context: String,
    /// What the hooks configured for this run can see.
    pub lifecycle_view: HookRuntimeView,
    /// What authorizes this child's provider calls.
    pub authorization: trogonai_harness_types::ProviderAuthorization,
    /// Where `api_key` came from, when that is known.
    pub credential_source: Option<CredentialSource>,
    /// The account admitted with the parent credential source.
    pub account_id: Option<trogonai_harness_types::CredentialAccountId>,
    /// How much of a tool's output this child's model may be shown.
    pub max_tool_result_bytes: Option<usize>,
    /// Whether this child's first call is forced, offered, or forbidden.
    pub first_call_tool_choice: ToolChoice,
    /// Whether this child asks for the quicker of the model's two speeds.
    pub fast_mode: bool,
    /// Premium latency choice inherited from the parent.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// Which gateway providers may serve this child's turns.
    pub routing: trogonai_harness_types::ProviderRouting,
    /// The workspace this child's tools resolve paths against, when it has one.
    pub workspace_root: Option<WorkspaceRoot>,
    /// How many times a failed route to the gateway is retried.
    pub gateway_retry_count: usize,
    /// Where this child's requests go out.
    pub gateway_chat_url: ChatUrl,
    /// How many steps this child's turn may take before it hands back.
    pub agent_step_limit: MaxAgentSteps,
    /// How many tokens this child's own replies may use: the parent's cap as
    /// it is, counted against this child's replies only.
    pub turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// A ceiling of this child's own, counted over the replies of this turn.
    /// It can only tighten what `parent_budget` leaves; unbounded when the
    /// child was given none.
    pub session_tokens: trogonai_harness_config::MaxSessionTokens,
    /// The budget of the session that started this child: every reply the
    /// child accepts is charged to it and to the sessions above it, and the
    /// child stops before its next model call once any of them reaches its
    /// ceiling. `None` when nothing keeps count of the parent's spend.
    pub parent_budget: Option<crate::session_spend::SessionBudget<'call>>,
    /// What this child's tools may reach outside the workspace, when anything.
    pub access_scope: Option<AccessScope>,
    /// The ceilings this child's own context gathering is held to.
    pub context_limits: ContextLimits,
    /// Where this child's requests are actually sent, inherited from whoever
    /// started it rather than built fresh: a child has one provider and never
    /// renews it.
    pub agent_stream_provider: Arc<dyn StreamProvider>,
    /// Which provider that is, so the child's requests carry only the options
    /// it accepts.
    pub provider: trogonai_harness_types::ProviderId,
    /// What models can do, as the parent that started this child resolves it.
    pub capabilities: &'call dyn CapabilityResolver,
    /// What this child's calls may name.
    pub tool_registry: &'call Registry,
    /// Where each answer this child receives is also counted, when its
    /// sign-in's provider reports no usage and the runtime keeps the record itself.
    pub local_usage: Option<&'call dyn UsageTally>,
    /// The parent's observation, from which this child derives its own.
    pub observation: Option<crate::observation::Observation>,
    /// Where this child's calls are written down in the parent session, when
    /// anything reads them back.
    pub parent_calls: Option<ParentCalls<'call>>,
    /// Where this child's turns report as spans, under the parent's tool
    /// call that started it, when the parent reports telemetry.
    pub telemetry: Option<crate::turn_telemetry::ChildTelemetry>,
    /// The time limit of the run this child works inside, when it has one.
    /// The child is told it, less the share its parent keeps to use what it
    /// reports.
    pub run_clock: Option<crate::run_clock::RunClock>,
    /// The hook this child's model calls run through, when the parent handed
    /// one over. A child is given a hook of its own rather than the parent's,
    /// so parent transcript state stays off the child.
    pub model_call: Option<Arc<dyn ModelCallHook>>,
}

/// The parent session's call journal, and the parent turn a child's calls
/// count against in it: a child's own turn numbering means nothing there.
#[derive(Clone, Copy)]
pub struct ParentCalls<'call> {
    /// The parent session's call journal.
    pub journal: &'call dyn crate::gateway_step::NetworkJournal,
    /// The parent turn that started the child, when the parent has one.
    pub turn: Option<std::num::NonZeroU64>,
}

/// The two token counts a turn accumulates, and the rule for writing them.
///
/// Its own type rather than two loose cells on [`Context`] so the rule can be
/// stated and tested in one place: each half is written only when a report
/// carries it, and what is written replaces what was there.
#[derive(Default)]
struct UsageCounters {
    input: Cell<u64>,
    output: Cell<u64>,
}

impl UsageCounters {
    /// Writes down each half the report carries, leaving the rest alone.
    fn record(&self, usage: ReportedUsage) {
        if let Some(input) = usage.input {
            self.input.set(input);
        }
        if let Some(output) = usage.output {
            self.output.set(output);
        }
    }

    /// Both counts as they stand, in the shape a commit takes.
    fn snapshot(&self) -> TurnUsage {
        TurnUsage {
            total_input_tokens: self.input.get(),
            total_output_tokens: self.output.get(),
        }
    }
}

/// One child turn in progress, and everything its callbacks reach through.
///
/// The turn is a [`RefCell`] rather than a [`Cell`] for the same reason and one
/// more: committing a turn takes `&mut TurnContext`, while every seam that
/// commits one is handed `&self`.
///
/// A turn holds `&mut dyn LivePresentationSink`, so no primitive makes a container of one
/// `Sync`, and a lock in a single-threaded runtime would be worse than useless: a vtable member
/// that takes the guard and calls another that takes it again deadlocks in silence, where a
/// [`RefCell`] panics and names the line.
///
/// THE RULE FOR ANYTHING REACHING [`Context::turn`]. Keep the borrow short, and never hold one
/// across an await that lands in `trogonai-harness-agent`, meaning a vtable member, a hook, or
/// a presentation sink. Bind what is needed out of a scoped borrow, drop it, then await.
///
/// They are safe because `trogonai-harness-session` cannot name [`Context`], cargo rejecting
/// the dependency cycle being what enforces it. Ask the question at the call site, which crate
/// does this await land in, rather than by reading the callee, which rots.
///
/// That argument has one door in it. [`SessionHost`](trogonai_harness_session::writable::SessionHost)
/// carries `Clock`, `Timer`,
/// `Entropy`, `CancelToken` and `Tracer` across the boundary, and they are the
/// only way `trogonai-harness-agent` code can run inside `trogonai-harness-session`. Every `trogonai-harness-agent`
/// implementation of one is currently a `#[cfg(test)]` double holding no
/// [`Context`]. A non-test implementor on that path would weaken this and wants
/// the reasoning re-checked.
///
/// THAT AUDIT HAS A FALSE POSITIVE IN IT, so run it the right way or it will
/// report the door open when it is shut. Two of those doubles sit at file scope
/// rather than inside a `mod tests`, gated only by the module declaration in
/// another file: the one at `tool_host_runtime/harness.rs` under
/// `#[cfg(test)] pub mod harness;` in `tool_host_runtime.rs`, and the one at
/// `subagent_execution/owner/fixture.rs` under `#[cfg(test)] mod fixture;` in
/// `owner.rs`. A scan looking for `#[cfg(test)]` near the `impl` calls both of
/// them production. Find the enclosing module, then look at where it is
/// declared. A rule is only as good as the audit people run against it.
///
/// Note also that most of the vtable only needs [`RefCell::borrow`]: shared
/// borrows coexist, and it takes a `borrow_mut` overlapping something to panic.
///
/// THE SHAPE THAT IS SAFE IS STILL LINTED, and the suppression is part of the
/// rule rather than an escape from it. `clippy::await_holding_refcell_ref` is
/// fatal under `-D warnings` and cannot see the crate-graph argument above, so
/// wherever the below-`trogonai-harness-agent` shape is used it carries
/// `#[expect(clippy::await_holding_refcell_ref, reason = "..")]` whose reason
/// names the crate the await lands in and why that crate cannot re-enter.
/// `expect` and never `allow`: it goes red the day the shape stops being
/// needed, so it cannot rot into a permanent silencer. Anything without such a
/// reason is a borrow nobody has justified, which is what the lint is for.
///
/// THE REASON MUST NAME WHAT ENFORCES THE CLAIM, not merely assert the claim.
/// "`trogonai-harness-subagent` cannot name [`Context`], cargo rejecting the dependency cycle
/// being what enforces it" is checkable by anyone and survives someone
/// rewriting the callee's body. "The callee does not re-enter" is the same
/// sentence with the evidence removed, and it silently stops being true the
/// first time that body changes, with nothing to make it go red.
///
/// A note for whoever audits these, because the greps that look right are the
/// ones that lie. Three have already been run wrong on this code. The attribute
/// wraps across lines, so a single-line pattern like
/// `expect(clippy::await_holding_refcell_ref` matches NEITHER of the two that
/// exist; search for the bare lint name. The `#[cfg(test)]` trap above calls a
/// file-scope test double production, because its gate is the `mod` declaration
/// in another file. And a pattern like `result\.[a-z_]+` over an initializer
/// counts READS as writes, which is how a field that is only ever read came to
/// be reported as one the caller sets.
///
/// The common factor is that none of the three fails loudly: each returns a
/// confident answer that is wrong. Before trusting one, say what it would
/// falsely match, and check that it does not.
pub struct Context<'call, 'session> {
    /// What this child was started with.
    config: Config<'call>,
    /// The turn being run, which the committing seams borrow mutably.
    turn: RefCell<&'call mut TurnContext<'session>>,
    /// The authority this turn was admitted under.
    admission: AdmissionSnapshot,
    /// How a caller stops it.
    cancel: &'call CancelToken,
    /// What the turn has cost, as counted so far.
    usage: UsageCounters,
    reply_usage_receipts: RefCell<
        std::collections::HashMap<
            crate::runtime_deps::ReplyUsagePosition,
            trogonai_harness_session::reply_usage::ReplyUsage,
        >,
    >,
    /// How the turn ended, once anything has decided.
    turn_outcome: Cell<Option<TurnPresentationOutcome>>,
    /// Why the turn failed, when the turn said.
    failed_turn_cause: Cell<Option<FailedTurnCause>>,
}

impl<'call, 'session> Context<'call, 'session> {
    /// A context for `turn`, run under `config` and admitted as `admission`.
    pub fn new(
        config: Config<'call>,
        turn: &'call mut TurnContext<'session>,
        admission: AdmissionSnapshot,
        cancel: &'call CancelToken,
    ) -> Self {
        Self {
            config,
            turn: RefCell::new(turn),
            admission,
            cancel,
            usage: UsageCounters::default(),
            reply_usage_receipts: RefCell::new(Default::default()),
            turn_outcome: Cell::new(None),
            failed_turn_cause: Cell::new(None),
        }
    }

    /// What this child was started with.
    #[must_use]
    pub const fn config(&self) -> &Config<'call> {
        &self.config
    }

    /// The authority this turn was admitted under.
    #[must_use]
    pub const fn admission(&self) -> &AdmissionSnapshot {
        &self.admission
    }

    /// How a caller stops this turn.
    #[must_use]
    pub const fn cancel(&self) -> &'call CancelToken {
        self.cancel
    }

    /// The turn itself, for a seam that has to reach it.
    #[must_use]
    pub const fn turn(&self) -> &RefCell<&'call mut TurnContext<'session>> {
        &self.turn
    }

    /// Writes down what the turn has cost, as most recently reported.
    ///
    /// Each half is written only when the report carries it.
    ///
    /// What is written replaces rather than accumulates. The runtime reports a
    /// running total for the session, so adding each report to the last would
    /// count every earlier request again.
    pub fn record_usage(&self, usage: ReportedUsage) {
        self.usage.record(usage);
    }

    /// What the turn has cost, as last reported.
    #[must_use]
    pub fn usage(&self) -> TurnUsage {
        self.usage.snapshot()
    }

    /// Writes down how the turn ended.
    pub fn record_outcome(&self, outcome: TurnPresentationOutcome) {
        self.turn_outcome.set(Some(outcome));
    }

    /// How the turn ended, or nothing while it is still running.
    #[must_use]
    pub fn outcome(&self) -> Option<TurnPresentationOutcome> {
        self.turn_outcome.get()
    }

    /// Why the turn failed, when it said.
    #[must_use]
    pub fn failed_turn_cause(&self) -> Option<FailedTurnCause> {
        self.failed_turn_cause.get()
    }

    /// Writes this turn's finished frame into the history the session keeps.
    ///
    /// # Errors
    ///
    /// [`PropagateError::StaleWork`] when the turn is no longer running any
    /// queued work, and [`PropagateError::Commit`] when the write itself was
    /// refused.
    ///
    /// THE STALENESS CHECK IS THE ONLY BEHAVIOR THIS FUNCTION HAS. Everything else is
    /// delegation. An `unwrap_or_default` or a substituted id here would delete the check
    /// without deleting the code that appears to perform it.
    ///
    /// No timestamp is passed. [`TurnContext::commit`] reads the turn's own clock, as
    /// [`TurnContext::set_recovery_checkpoint`] does, so both write paths on a turn agree about
    /// what stamped them. The only clock reachable from here is the [`Runtime`]'s host, and
    /// nothing in the types says that is the turn's host; a frame and a checkpoint stamped by
    /// two different clocks read back as reordered history long after the cause is out of view.
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "`TurnContext::commit` is an `async fn(&mut self)`, so the guard necessarily spans it; the await lands in `trogonai-harness-session`, which cannot name `Context`, cargo rejecting the dependency cycle being what enforces it, so nothing re-entrant can reach the cell while it is held"
    )]
    pub async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), PropagateError> {
        let work_id = work_to_commit(self.turn.borrow().active_work_id())?;
        let usage = self.usage();
        self.turn
            .borrow_mut()
            .commit(&work_id, turn, usage)
            .await
            .map_err(PropagateError::Commit)
    }

    /// What this turn's children have produced for it to take in, if it has any.
    ///
    /// THE ID HANDED TO THE PROJECTOR IS THE CHILD'S, AND THAT IS NOT A TYPO.
    /// [`Projector::prepare`](trogonai_harness_subagent::parent_delivery_projector::Projector::prepare)
    /// names its parameter `parent_id` because it walks the children OF the session it is
    /// given, so the session that is a child of someone else is the parent of the walk. Both
    /// readings compile and both type-check; the wrong one silently walks a sibling subtree and
    /// surfaces three layers away as a turn that took in someone else's work.
    ///
    /// Answers nothing for a turn with no child, which is what a turn built for the root
    /// session is.
    pub async fn prepare_parent_turn_context(&self) -> Option<PreparedParentTurnContext> {
        let child_id = self.turn.borrow().child_id()?.clone();
        let prepared = self
            .config
            .host
            .parent_projector()
            .prepare(self.config.host.session_host(), &child_id)
            .await?;
        Some(parent_turn_context(&prepared))
    }
}

/// Reads this child's authority on behalf of the turn's dispatcher.
///
/// It exists here rather than being that provider directly because the turn is
/// held mutably by the committing seams, so what the dispatcher can be handed
/// is the cell rather than the turn.
///
/// [`TurnContext::resolve_live_tool_action`]:
///     crate::subagent_execution::turn_context::TurnContext::resolve_live_tool_action
/// [`TurnContext::live_tool_authority_provider`]:
///     crate::subagent_execution::turn_context::TurnContext::live_tool_authority_provider
#[async_trait(?Send)]
impl LiveToolAuthorityProvider for Context<'_, '_> {
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "the reading is an `async fn(&self)` on the turn, so the shared guard necessarily spans it; the await lands in `trogonai-harness-subagent`'s resolver, which cannot name `Context`, cargo rejecting the dependency cycle being what enforces it, so nothing re-entrant can reach the cell while it is held"
    )]
    async fn resolve(
        &self,
        call: &ToolCall,
        workspace_root: &WorkspaceRoot,
        target: &str,
        target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        let turn = self.turn.borrow();
        turn.live_tool_authority_provider()
            .resolve(call, workspace_root, target, target_kind)
            .await
    }
}

/// Records what a child turn's own generations cost.
///
/// Delegates to [`Context::record_usage`], which is also where
/// [`Context::propagate_history_turn`] reads the total back from: this is the
/// write half of that pair, reached through the seam [`TurnRunSeams::usage`]
/// expects rather than called directly.
///
/// [`TurnRunSeams::usage`]: crate::turn_execution::TurnRunSeams::usage
#[async_trait(?Send)]
impl UsageTally for Context<'_, '_> {
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "child session persistence cannot call the agent context across its acyclic dependency boundary"
    )]
    async fn report_reply_usage(
        &self,
        position: crate::runtime_deps::ReplyUsagePosition,
        usage: trogonai_harness_types::ProviderUsage,
    ) -> Result<(), crate::runtime_deps::UsagePersistenceError> {
        // The receipt keeps token counts only; the charge goes to the
        // local record through `report_provider_usage` below.
        let counted = usage.without_charge();
        let (receipt, fresh) = {
            let mut receipts = self.reply_usage_receipts.borrow_mut();
            if let Some(receipt) = receipts.get(&position) {
                if receipt.usage != counted {
                    return Err(crate::runtime_deps::UsagePersistenceError::Conflict);
                }
                (receipt.clone(), false)
            } else {
                let receipt = trogonai_harness_session::reply_usage::ReplyUsage {
                    id: self.turn.borrow().new_reply_usage_id(),
                    usage: counted,
                };
                receipts.insert(position, receipt.clone());
                (receipt, true)
            }
        };
        if fresh {
            self.report_provider_usage(usage).await;
        }
        self.turn.borrow_mut().record_reply_usage(receipt).await
    }

    async fn report_provider_usage(&self, usage: trogonai_harness_types::ProviderUsage) {
        self.record_usage(ReportedUsage {
            input: usage.input_tokens,
            output: usage.output_tokens,
        });
        if let Some(local) = self.config.local_usage {
            local.report_provider_usage(usage).await;
        }
    }

    async fn report_usage(&self, usage: ReportedUsage) {
        self.report_reasoning_usage(usage, None).await;
    }

    async fn report_reasoning_usage(&self, usage: ReportedUsage, reasoning: Option<u64>) {
        self.record_usage(usage);
        if let Some(local) = self.config.local_usage {
            local.report_reasoning_usage(usage, reasoning).await;
        }
    }
}

/// Ends a child turn, the one seam [`crate::turn_execution::run_prompt`] uses
/// to do so.
///
/// `propagate_history_turn` bridges [`Context`]'s own
/// [`PropagateError`](Context::propagate_history_turn) into
/// [`TurnClosingError`], which carries only a rendered reason: [`PropagateError`]
/// already implements [`std::error::Error`], so its `Display` is that reason.
///
/// `publish_finished_prompt` answers `Ok(())` unconditionally.
#[async_trait(?Send)]
impl TurnClosing for Context<'_, '_> {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.record_outcome(outcome);
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        Context::propagate_history_turn(self, turn)
            .await
            .map_err(|error| TurnClosingError::new(error.to_string()))
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }

    fn record_failed_turn_cause(&self, cause: FailedTurnCause) {
        self.failed_turn_cause.set(Some(cause));
    }
}

/// What a child turn's parent has for it to take in, the seam
/// [`crate::turn_execution::run_prompt`] calls once per step.
///
/// Delegates preparing to [`Context::prepare_parent_turn_context`], which is
/// already exactly this signature.
#[async_trait(?Send)]
impl ParentTurnContext for Context<'_, '_> {
    async fn prepare(&self) -> Option<PreparedParentTurnContext> {
        self.prepare_parent_turn_context().await
    }

    /// Tells the projector what the parent turn took in.
    ///
    /// The projector and the host both come off this one [`Runtime`], which is
    /// what makes it unrepresentable to prepare a child's deliveries from one
    /// store and acknowledge them against another.
    ///
    /// An acknowledgement whose names do not parse is dropped rather than acknowledged.
    /// [`turn_acknowledgement`] answers nothing for one, and acknowledging under a name no
    /// record holds would mark a delivery read in a session nobody can find again.
    async fn acknowledge(&self, acknowledgements: &[ParentTurnDeliveryAck]) {
        let acknowledgements: Vec<TurnAcknowledgement> =
            acknowledgements.iter().filter_map(turn_acknowledgement).collect();
        self.config
            .host
            .parent_projector()
            .acknowledge(self.config.host.session_host(), &acknowledgements)
            .await;
    }
}

/// Where a child turn's requests are sent.
///
/// A child never renews or replaces its provider: it is handed the one its
/// parent resolved, and every credential `run` presents is served by that same
/// provider regardless of which credential is asked about. See
/// [`Config::agent_stream_provider`]'s own doc comment.
impl TurnProviders for Context<'_, '_> {
    fn serving(&self) -> Arc<dyn StreamProvider> {
        Arc::clone(&self.config.agent_stream_provider)
    }
}

/// What a child turn's own request is built out of, the seam
/// [`crate::turn_execution::run_prompt`] calls once before the loop and once
/// at every step.
///
/// `ChildSurface` in [`crate::subagent_adapter::live`] answers this same
/// question by borrowing a [`trogonai_harness_session::runtime::SessionRuntime`] out of
/// [`Context::turn`] for as long as it is held, which is exactly what
/// [`Context`]'s own doc comment says a seam must not do: `run` hands
/// [`TurnRunSeams::surface`](crate::turn_execution::TurnRunSeams::surface) a
/// `&dyn SurfaceContext` that lives for the whole call, and a borrow taken
/// once and kept that long would still be held when
/// [`TurnRunSeams::errors`](crate::turn_execution::TurnRunSeams::errors) or
/// any other seam next reaches into the same `RefCell` mid-turn, which panics.
/// So `Context` answers for itself instead, taking a fresh, short borrow
/// inside each method body, the same way [`crate::subagent_adapter::live::ChildLiveRecord`]
/// already does.
#[async_trait(?Send)]
impl SurfaceContext for Context<'_, '_> {
    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        let input = StaticContextInput {
            project_context: &self.config.project_context,
            delivery: None,
        };
        for provider in self.config.context_providers {
            provider.append_static(&input, messages);
        }
        let addition = catalog_addition(self.admission.mcp_view.as_ref());
        if let Some(message) = addition.message {
            messages.push(message);
        }
        if let Some(notice) = addition.notice {
            self.turn.borrow().append_live_text(&notice);
        }
    }

    // The `RefMut` this borrows outlives every `.await` in the loop below, so
    // that a second provider walking the same turn's history sees what the
    // first one already wrote. Nothing reenters this `RefCell` while it is
    // held: a `ContextProvider` is handed a plain `TransientContextInput`
    // value with no way back to `Context`, so it cannot ask this turn for
    // another borrow of its own.
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "no ContextProvider can reach this Context to reenter self.turn while the borrow is held"
    )]
    async fn append_current(&self, messages: &mut Vec<Message>) {
        let workspace_root = self
            .config
            .workspace_root
            .as_ref()
            .map_or_else(|| Path::new(""), WorkspaceRoot::as_path);
        let mut turn_ref = self.turn.borrow_mut();
        let session = turn_ref.session_runtime();
        let input = TransientContextInput {
            workspace_root,
            host_workspace: None,
            access_scope: self.config.access_scope.as_ref(),
            interactivity: Interactivity::Noninteractive,
            permission_mode: self.admission.permission_mode,
            tracker: None,
            history: session.history(),
            stale_shell_handles: false,
        };
        for provider in self.config.context_providers {
            provider.append_transient(&input, messages).await;
        }
    }
}

/// Why a finished frame was not written into the session's history.
///
/// The staleness is declared here rather than added to [`CommitError`] because it is not a way
/// committing can fail: it is a refusal to call `commit` at all, decided in this crate before
/// the write is attempted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PropagateError {
    /// The turn is no longer running any queued work.
    #[error("the turn is no longer running the work it was started for")]
    StaleWork,
    /// The write itself was refused.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

/// Which work a finished frame is filed against, or a refusal to file it.
///
/// Split out so the refusal can be asserted without standing up a whole
/// [`Context`]. It is the entire decision
/// [`Context::propagate_history_turn`] makes; the rest of that function is a
/// borrow and a delegated write.
fn work_to_commit(active: Option<&WorkId>) -> Result<WorkId, PropagateError> {
    active.cloned().ok_or(PropagateError::StaleWork)
}

/// What the projector should be told a parent turn took in.
///
/// So the runtime's strings and flat offsets have to be read back into a `SessionId`, an
/// `OperationId` and one optional window.
///
/// Answers nothing when any of the three names is not one, which is the only way this can fail.
///
/// A discovery pair with only one half filled in is read as no walk rather than as a failure.
#[must_use]
pub fn turn_acknowledgement(ack: &ParentTurnDeliveryAck) -> Option<TurnAcknowledgement> {
    Some(TurnAcknowledgement {
        child_id: SessionId::new(&ack.child_id).ok()?,
        target_session_id: SessionId::new(&ack.target_session_id).ok()?,
        delivery: ParentAcknowledgement {
            sequence: ack.through_sequence,
            delivery_id: OperationId::new(&ack.delivery_id).ok()?,
            start_offset: ack.start_offset,
            end_offset: ack.end_offset,
            total_bytes: ack.total_bytes,
        },
        discovery: ack
            .discovery_start_offset
            .zip(ack.discovery_next_offset)
            .map(|(start_offset, next_offset)| DiscoveryWindow {
                start_offset,
                next_offset,
            }),
    })
}

#[cfg(test)]
mod tests;
