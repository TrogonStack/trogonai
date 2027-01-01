//! Cooperative terminal composition of the shared agent turn driver.

use crate::constants::MCP_META_TOOLS;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use trogonai_harness_agent::attempt_loop::{TurnCredential, TurnProviders};
use trogonai_harness_agent::context_contract::{ContextScope, ContextTurnId};
use trogonai_harness_agent::finalization::{TurnClosing, TurnClosingError};
use trogonai_harness_agent::gateway_step::TurnAccounting;
use trogonai_harness_agent::lifecycle::LifecycleContext;
use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::permission_ladder::TurnCallPermission;
use trogonai_harness_agent::permission_review::{ProviderReviewer, ReviewerModel};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RuntimeConfig};
use trogonai_harness_agent::runtime_deps::*;
use trogonai_harness_agent::step_dispatch::{GroupRunContext, SerialCallSurfaces, ToolDispatchSeams};
use trogonai_harness_agent::step_run::{CallChange, CallPermission};
use trogonai_harness_agent::tool_admission::PermissionRequestFailed;
use trogonai_harness_agent::tool_batch::OutputPreparation;
use trogonai_harness_agent::tool_contracts::{LivePermissionRevalidation, ToolExecutionRequest, ToolExecutionResult};
use trogonai_harness_agent::tool_preparation::{CallClassifier, CallbackTerminal, ClassifierError, PreparationConfig};
use trogonai_harness_agent::tool_presentation::ToolLifecycleSink;
use trogonai_harness_agent::turn_execution::{TurnRun, TurnRunSeams, run_prompt};
use trogonai_harness_contracts::{
    ApprovalPolicy, DenialReason, FileMutationTool, MutationInput, PermissionMode, Scope, Tool, ToolContext, ToolError,
    ToolOutcome, ToolSpec,
};
use trogonai_harness_gateway::{Capabilities, CapabilityResolver, ChatUrl};
use trogonai_harness_host::workspace_directories::WorkspaceDirectories;
use trogonai_harness_host::workspace_root_files::WorkspaceRootFiles;
use trogonai_harness_host::{
    CancelToken, DiagnosticsRequest, DiagnosticsView, Host, NoSecretStore, NoUrlOpener, TraceContext, Tracer,
};
use trogonai_harness_mcp::runtime::{DynamicToolAdmission, DynamicToolCaller, DynamicToolDirectory};
use trogonai_harness_output::status_line::{SUBAGENT_STATUS_WIDTH, StatuslineItems, build_session_status_line};
use trogonai_harness_permissions::auto_review::ReviewTiming;
use trogonai_harness_permissions::{FileTargetPreparer, SessionGrants, WorkspaceTargets};
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CommandHost, HostSandboxDefault, OutputLimit, Registry,
};
use trogonai_harness_tools::lsp::{ReportStyle, render_report};
use trogonai_harness_types::{
    Disposition, FinishedPrompt, HistoryTurn, Message, ModelId, ProviderAuthorization, ProviderUsage, ToolCall,
    ToolCallId, ToolLifecycleEvent, ToolName, TurnId, TurnPresentationOutcome,
};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use crate::conversation::PreparedTurn;
use crate::host_provider::HostStreamProvider;
use crate::rendering::feedback::change_diff;
use crate::{AppRuntimeComposition, Runtime, WasiHttpTransport, WasiTimer, wit_tool};

mod journal;

pub(crate) struct ActiveAgent {
    pub future: LocalBoxFuture<'static, Result<(), String>>,
    pub cancel: CancelToken,
    pub mailbox: Arc<feedback::Mailbox>,
}

impl ActiveAgent {
    pub fn start(runtime: Rc<Runtime>, prepared: PreparedTurn) -> Self {
        let cancel = CancelToken::new();
        let running_cancel = cancel.clone();
        let mailbox = Arc::new(feedback::Mailbox::default());
        let reporting = Arc::clone(&mailbox);
        let owner = Rc::clone(&runtime);
        let execute = async move {
            let PreparedTurn {
                request,
                user,
                context: _context,
            } = prepared;
            let id = runtime.next_context_turn.get();
            let session_id = runtime
                .session_state
                .borrow()
                .persistence
                .active_session_id()
                .cloned()
                .ok_or_else(|| "the prompt has no active session".to_owned())?;
            let mut fixed = request.messages;
            if matches!(fixed.last(), Some(Message::User { .. })) {
                fixed.pop();
            }
            let mut job = QueuedPrompt::new(
                user.text.clone(),
                PromptRoute {
                    model: request.model.clone(),
                    authorization: ProviderAuthorization::HostManaged,
                    credential_source: Some(trogonai_harness_types::CredentialSource::HostManaged),
                },
                PermissionSnapshot {
                    mode: runtime.turns.permission(),
                },
            );
            if let Some(preferences) = runtime.session_state.borrow().persistence.session_preferences() {
                job.agent_settings.effort = preferences.effort.clone();
                job.agent_settings.fast_mode = preferences.fast_mode;
                job.agent_settings.service_tier = preferences.service_tier;
            }
            job.history = runtime.session_state.borrow().session.snapshot_context_history();
            job.turn_id = TurnId::new(id);
            job.images = user.images.clone();
            let images = runtime.verified_agent_images(&fixed, &user)?;
            let grants = SessionGrants::new();
            let rules = trogonai_harness_permissions::PermissionRuleSet::default();
            let children = {
                let loading = crate::children::Children::load(
                    crate::children::ParentTurn {
                        session: &session_id,
                        model: &job.route.model,
                        id: job.turn_id,
                        permission: job.permission.mode,
                        settings: &job.agent_settings,
                        rules: &rules,
                        grants: &grants,
                    },
                    running_cancel.clone(),
                );
                let cancelled = running_cancel.cancelled();
                futures_util::pin_mut!(loading, cancelled);
                match futures_util::future::select(cancelled, loading).await {
                    futures_util::future::Either::Left(_) => {
                        runtime.interaction.clear();
                        runtime.commit_interrupted_turn(
                            user,
                            String::new(),
                            trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
                        )?;
                        return Ok(());
                    }
                    futures_util::future::Either::Right((Ok(children), _)) => children,
                    futures_util::future::Either::Right((Err(error), _)) => {
                        runtime.interaction.clear();
                        runtime.commit_interrupted_turn(
                            user,
                            String::new(),
                            trogonai_harness_types::history::InterruptedTerminalReason::Failed,
                        )?;
                        return Err(error);
                    }
                }
            };
            let children_available = children.is_some();
            let mutations = Rc::new(crate::mutations::Mutations::default());
            let mut registry = registry(&runtime.host_definitions, &mutations)?;
            if let Some(children) = &children {
                registry
                    .register(children.tool.clone())
                    .map_err(|error| error.to_string())?;
            }
            if let Some(language) = &runtime.language {
                registry
                    .register(Arc::new(trogonai_harness_tools::lsp::LspTool::by_position(
                        Arc::clone(&language.services),
                        language.deadline,
                    )))
                    .map_err(|error| error.to_string())?;
            }
            if let Some(broker) = &runtime.mcp {
                register_mcp_tools(&mut registry, broker)?;
            }
            if runtime.scripts.is_some() {
                register_code_mode(&mut registry, runtime.mcp.is_some())?;
            }
            let turn = AgentTurn {
                runtime: runtime.as_ref(),
                fixed,
                cancel: running_cancel.clone(),
                finished: Cell::new(false),
                pending_history: RefCell::new(None),
                presentation_error: RefCell::new(None),
                presented_bytes: Cell::new(0),
                usage: RefCell::new(ProviderUsage::default()),
                ledger: Mutex::new(std::collections::BTreeSet::new()),
                mode: job.permission.mode,
                registry,
                mutations: Rc::clone(&mutations),
                children,
                session_id: session_id.clone(),
                turn_id: job.turn_id,
                rules: rules.clone(),
                feedback: feedback::TurnFeedback::new(
                    &runtime.rendering,
                    runtime.clock.as_ref(),
                    running_cancel.clone(),
                    reporting,
                ),
            };
            // The terminal reads no project files itself; the host's tools do. Calls still name
            // paths under the workspace, and the permission ladder has to be able to say so.
            let files: Arc<dyn trogonai_harness_host::fs::FileSystem> = Arc::new(WorkspaceRootFiles::new(
                std::path::PathBuf::from(&runtime.workspace_root),
            ));
            let host = Host::builder(
                trogonai_harness_host::Capabilities::SANDBOXED,
                runtime.clock.clone(),
                Arc::clone(&files),
                Arc::new(WasiHttpTransport),
                Arc::new(NoSecretStore),
                Arc::new(NoUrlOpener),
            )
            .with_optional_script_sandbox(runtime.scripts.clone())
            .build();
            let context = ToolContext {
                host,
                session_id,
                call_id: ToolCallId::new("terminal-turn").expect("static identity"),
                mode: job.permission.mode,
                workspace_roots: vec![runtime.workspace_root.clone().into()],
                home: None,
                tool_result_store: None,
                cancel: running_cancel.clone(),
                trace_parent: None,
            };
            let root = WorkspaceRoot::new(runtime.workspace_root.clone()).map_err(|error| error.to_string())?;
            let resolver = PathResolver::new(Arc::clone(&files));
            let targets = WorkspaceTargets::new(PathResolver::new(files));
            // The terminal holds no directory of the workspace: a change is proved
            // by the host when the call is validated, and preparation reads that.
            let preparer = FileTargetPreparer::new(Arc::new(WorkspaceDirectories::new(std::path::PathBuf::from(
                &runtime.workspace_root,
            ))))
            .with_prepared_targets(mutations.projections.clone());
            let command = CommandHost {
                workspace_root: &root,
                resolver: &resolver,
                target_os: trogonai_harness_permissions::command_effect::TargetOs::Other,
                login_shell: None,
            };
            let mcp_catalog = BrokerCatalog(runtime.mcp.as_deref());
            let judgement = CallJudgement {
                registry: &turn.registry,
                targets: &targets,
                context: &context,
                command: &command,
                dynamic: &mcp_catalog,
            };
            let tracer = Arc::new(Tracer::new(runtime.clock.clone()));
            // The host's provider serves the turn, so it serves the reviews too, with the turn's
            // own model: the terminal is not told which route the host picked.
            let reviewer = ProviderReviewer::new(
                Arc::new(HostStreamProvider),
                ReviewerModel::TurnModel,
                Arc::clone(&tracer),
                ReviewTiming::new(runtime.clock.clone(), Arc::new(WasiTimer)),
            );
            // The reviewer is shown what the host says a workspace command makes git run.
            let reviewer = crate::workspace_review::WorkspaceCommandReviewer::new(
                &reviewer,
                turn.registry
                    .tools()
                    .filter(|tool| crate::workspace_command::runs_a_command(tool.as_ref()))
                    .map(|tool| tool.spec().name.clone())
                    .collect(),
                crate::workspace_review::HostGitProgramsSource,
            );
            let review = AutomaticReview {
                reviewer: Some(&reviewer),
                tracer: &tracer,
            };
            let access = AccessScope::primary_only(root.clone());
            let ladder = TurnCallPermission::new(
                &judgement,
                &rules,
                &access,
                None,
                &review,
                HostSandboxDefault::default(),
                job.permission.mode,
                grants.clone(),
                &UnsharedGrants,
                &tracer,
                TraceContext::default(),
            );
            let permission = TermPermission {
                turn: &turn,
                ladder: &ladder,
                next_request: Cell::new(1),
            };
            let preparation = PreparationConfig {
                judgement: &judgement,
                mutations: &preparer,
                advertised_dynamic: &[],
                cancel: &running_cancel,
                classifiers: &turn,
            };
            let language_surface = runtime.language.as_ref().map(|language| {
                trogonai_harness_agent::language_diagnostics::LanguageSurface {
                    services: language.services.as_ref(),
                    session: context.session_id.clone(),
                    deadline: language.deadline,
                    workspace_root: Some(root.clone()),
                }
            });
            let tools = ToolDispatchSeams {
                preparation: &preparation,
                permission: &permission,
                context: &runtime.context,
                scope: ContextScope {
                    turn: ContextTurnId::scoped(context.session_id.as_str(), id),
                    workspace_root: Path::new(&runtime.workspace_root),
                    access_scope: None,
                    context_limits: &Default::default(),
                },
                executor: &turn,
                validator: Some(&turn),
                availability: Some(&turn),
                run: GroupRunContext {
                    root_user_intent: "",
                    session_grants: &grants,
                    advertised_dynamic_names: &[],
                    max_tool_result_bytes: OutputLimit::DEFAULT.max_bytes,
                },
                surfaces: SerialCallSurfaces {
                    text: &turn,
                    diffs: Some(&turn.feedback),
                    commands: Some(&turn.feedback),
                    interactive: Some(&turn.feedback),
                    feedback: &turn.feedback,
                    committed: &turn,
                    deferred: None,
                    language: language_surface.as_ref(),
                },
                authority: None,
                skill_preparer: None,
            };
            let mut config = RuntimeConfig::new(GatewayTarget::new(ChatUrl::default(), 0), running_cancel.clone());
            config.workspace_root = Some(root.clone());
            config.settings = job.agent_settings.clone();
            config.contract = runtime.policies.contract_slot.clone();
            let mut accounting = TurnAccounting {
                clock: runtime.clock.as_ref(),
                origin: Default::default(),
                cancel: &running_cancel,
                observation: None,
                telemetry: None,
                network: Some(turn.feedback.mailbox()),
            };
            let fetch = crate::host_provider::model_capabilities(&job.route.model);
            let cancelled = running_cancel.cancelled();
            futures_util::pin_mut!(fetch, cancelled);
            let capabilities = match futures_util::future::select(fetch, cancelled).await {
                futures_util::future::Either::Left((Ok(capabilities), _)) => capabilities,
                futures_util::future::Either::Left((Err(error), _)) => {
                    runtime.commit_interrupted_turn(
                        user,
                        String::new(),
                        trogonai_harness_types::history::InterruptedTerminalReason::Failed,
                    )?;
                    return Err(error.to_string());
                }
                futures_util::future::Either::Right(_) => {
                    runtime.commit_interrupted_turn(
                        user,
                        String::new(),
                        trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
                    )?;
                    return Ok(());
                }
            };
            let catalog = Catalog {
                model: job.route.model.clone(),
                capabilities,
            };
            let subagent_status_renderer = TerminalSubagentStatusRenderer { catalog: &catalog };
            let scope = Scope::interactive(&runtime.workspace_root).in_session(turn.session_id.clone());
            let describer = presentation::Describer::new(&turn.registry, &runtime.workspace_root);
            let seams = TurnRunSeams {
                capabilities: &catalog,
                surface: &turn,
                parent: None,
                providers: &turn,
                credential: TurnCredential {
                    active: ProviderAuthorization::HostManaged,
                    source: Some(trogonai_harness_types::CredentialSource::HostManaged),
                    account_id: None,
                    bound_host_provider: None,
                    refresher: None,
                },
                accounting: &mut accounting,
                checkpoints: None,
                failed_prompt_restorer: None,
                session_writer: None,
                advisor: None,
                clock: runtime.clock.as_ref(),
                timer: &WasiTimer,
                text: &turn,
                notices: &turn,
                errors: &turn.feedback,
                statuses: &turn.feedback,
                rows: &turn.feedback,
                describer: &describer,
                registry: &turn.registry,
                diff_markers: &DiffMarkerStyles::default(),
                progress: Some(turn.feedback.mailbox()),
                semantic: None,
                usage: Some(&turn),
                session_spent: None,
                parent_budget: None,
                rejected: None,
                failed: None,
                full_detail: Some(&turn.feedback),
                inner_usage: None,
                activity: None,
                preparation: OutputPreparation {
                    store_available: false,
                    limit: OutputLimit::DEFAULT,
                },
                closing: &turn,
                lifecycle: LifecycleContext::new(&runtime.policies.lifecycle_view, &scope),
                tools: &tools,
                tracer: tracer.as_ref(),
                context: TraceContext::default(),
                steering: None,
                subagent_status_renderer: children_available
                    .then_some(&subagent_status_renderer as &dyn trogonai_harness_types::SubagentStatusRenderer),
                model_call: runtime.policies.model_call_hook.as_deref(),
                adoptions: None,
                history_recovery: None,
            };
            let result = run_prompt(
                seams,
                TurnRun {
                    config: &config,
                    job: &job,
                    context_enabled: true,
                    images: &images,
                    vision_tool_registered: false,
                    offered_tools: turn
                        .registry
                        .tools()
                        .filter(|tool| tool.is_available(&context.host))
                        .map(|tool| tool.spec().clone())
                        .collect(),
                },
            )
            .await;
            runtime.interaction.clear();
            turn.feedback.drain();
            if !turn.finished.get() {
                if let Some(history) = turn.pending_history.borrow_mut().take() {
                    runtime.commit_terminal_turn(history, *turn.usage.borrow())?;
                } else {
                    runtime.commit_interrupted_turn(
                        user,
                        String::new(),
                        if running_cancel.is_cancelled() {
                            trogonai_harness_types::history::InterruptedTerminalReason::Cancelled
                        } else {
                            trogonai_harness_types::history::InterruptedTerminalReason::Failed
                        },
                    )?;
                }
            }
            if let Some(error) = turn.presentation_error.borrow_mut().take() {
                return Err(error);
            }
            result.map_err(|error| error.to_string())
        };
        let future = journal::run(owner, execute).boxed_local();
        Self {
            future,
            cancel,
            mailbox,
        }
    }
}

struct AgentTurn<'a> {
    runtime: &'a Runtime,
    fixed: Vec<Message>,
    cancel: CancelToken,
    finished: Cell<bool>,
    pending_history: RefCell<Option<HistoryTurn>>,
    presentation_error: RefCell<Option<String>>,
    presented_bytes: Cell<usize>,
    usage: RefCell<ProviderUsage>,
    ledger: Mutex<std::collections::BTreeSet<ToolCallId>>,
    mode: PermissionMode,
    registry: Registry,
    /// The changes this turn staged with the host, shared with its tools.
    mutations: Rc<crate::mutations::Mutations>,
    children: Option<crate::children::Children>,
    session_id: trogonai_harness_types::SessionId,
    turn_id: TurnId,
    /// The rules this turn's calls are decided under, which an MCP call the
    /// shared dispatch runs is admitted against too.
    rules: trogonai_harness_permissions::PermissionRuleSet,
    feedback: feedback::TurnFeedback<'a>,
}

struct Catalog {
    model: ModelId,
    capabilities: Capabilities,
}

struct TerminalSubagentStatusRenderer<'a> {
    catalog: &'a Catalog,
}

impl trogonai_harness_types::SubagentStatusRenderer for TerminalSubagentStatusRenderer<'_> {
    fn render<'buf>(&self, buf: &'buf mut [u8], status: &trogonai_harness_types::SubagentStatus) -> &'buf str {
        let model_supports_effort = ModelId::new(&status.model)
            .map(|model| self.catalog.available(&model).reasoning().is_supported())
            .unwrap_or(false);
        let line = build_session_status_line(
            &status.model,
            &status.effort,
            model_supports_effort,
            StatuslineItems {
                workspace_label: "",
                git_branch: None,
                sandbox_label: None,
                context_used: status.input_tokens,
                context_total: status.context_window,
                session_title: status.session_title.as_deref(),
                plan_limit: None,
            },
            SUBAGENT_STATUS_WIDTH,
            buf.len(),
        );
        let end = line.len().min(buf.len());
        buf[..end].copy_from_slice(&line.as_bytes()[..end]);
        std::str::from_utf8(&buf[..end]).unwrap_or("")
    }
}
impl CapabilityResolver for Catalog {
    fn available(&self, model: &ModelId) -> Capabilities {
        if *model == self.model {
            self.capabilities.clone()
        } else {
            Capabilities::for_model(model.as_str())
        }
    }
    fn resolve(&self, model: &ModelId) -> Result<Capabilities, trogonai_harness_gateway::Cancelled> {
        Ok(self.available(model))
    }
}
impl TurnProviders for AgentTurn<'_> {
    fn serving(&self) -> Arc<dyn trogonai_harness_contracts::StreamProvider> {
        Arc::new(HostStreamProvider)
    }
}
#[async_trait(?Send)]
impl SurfaceContext for AgentTurn<'_> {
    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        messages.extend(self.fixed.clone());
    }
    async fn append_current(&self, _messages: &mut Vec<Message>) {}
}
#[async_trait(?Send)]
impl TextEmitter for AgentTurn<'_> {
    async fn push_text(&self, emission: TextEmission) {
        match emission {
            TextEmission::AssistantRendered(text) => {
                let bytes = self.presented_bytes.get().saturating_add(text.len());
                if bytes > crate::constants::MAX_SESSION_BYTES {
                    *self.presentation_error.borrow_mut() =
                        Some("the response exceeds the session byte limit".to_owned());
                    self.cancel.cancel();
                    return;
                }
                self.presented_bytes.set(bytes);
                self.feedback.assistant(&text);
            }
            TextEmission::Operational(text) => self.feedback.operational(&text),
            TextEmission::AssistantStarted | TextEmission::AssistantSource(_) => {}
        }
    }
}
#[async_trait(?Send)]
impl NoticeSink for AgentTurn<'_> {
    async fn push_system(&self, text: &str) {
        self.feedback.push_system(text).await;
    }
    async fn push_context(&self, text: &str) {
        if self.cancel.is_cancelled() {
            return;
        }
        let claimed = self
            .runtime
            .session_state
            .borrow_mut()
            .session
            .claim_context_notice(text);
        if claimed {
            self.feedback.push_context(text).await;
        }
    }
}
#[async_trait(?Send)]
impl CommittedFilePublisher for AgentTurn<'_> {
    async fn publish(
        &self,
        _handoff: &trogonai_harness_tooling::mutation_apply::CommittedFileHandoff,
    ) -> trogonai_harness_agent::tool_contracts::SecondaryPublicationReport {
        trogonai_harness_agent::subagent_adapter::COMMITTED_FILE_HANDOFF_UNPUBLISHED
    }
}
#[async_trait(?Send)]
impl UsageTally for AgentTurn<'_> {
    async fn report_provider_usage(&self, usage: ProviderUsage) {
        self.usage.borrow_mut().observe(usage);
    }
    async fn report_usage(&self, _usage: ReportedUsage) {}
}
#[async_trait(?Send)]
impl TurnClosing for AgentTurn<'_> {
    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.feedback
            .push(ToolLifecycleEvent::TurnFinished(trogonai_harness_types::TurnFinished {
                turn,
                outcome,
            }))
            .map_err(|error| TurnClosingError::new(error.to_string()))
    }
    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        *self.pending_history.borrow_mut() = Some(turn);
        Ok(())
    }
    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        // A failed append may have published. Do not append a second terminal
        // record when the shared driver reports an indeterminate write.
        self.finished.set(true);
        self.pending_history.borrow_mut().take();
        self.runtime
            .commit_agent_finished(&finished, *self.usage.borrow())
            .map_err(TurnClosingError::new)
    }
}
/// The dispatch an MCP call the terminal hands on runs through.
///
/// A started call that is cancelled is still given the cancel deadline to
/// answer, the same as every other embedder's calls; past it the call is
/// dropped and settled as unknown.
fn mcp_dispatcher(
    registry: Registry,
    gate: Arc<dyn trogonai_harness_contracts::PermissionGate>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
) -> trogonai_harness_tooling::dispatch::Dispatcher {
    trogonai_harness_tooling::dispatch::Dispatcher::new(registry, gate)
        .with_cancel_deadline(timer, trogonai_harness_tooling::dispatch::DEFAULT_TOOL_CANCEL_DEADLINE)
}

impl AgentTurn<'_> {
    /// Whether `name` is an MCP tool the host's broker serves this terminal.
    async fn mcp_serves(&self, name: &ToolName) -> bool {
        match &self.runtime.mcp {
            Some(broker) => {
                trogonai_harness_mcp::runtime::DynamicToolAdmission::has(
                    broker.as_ref(),
                    name.as_str(),
                    trogonai_harness_mcp::runtime::Access::Unrestricted,
                )
                .await
            }
            None => false,
        }
    }

    async fn uses_shared_dispatch(&self, call: &ToolCall) -> bool {
        if call.name.as_str() == "lsp" && self.runtime.language.is_some() {
            return true;
        }
        if call.name.as_str() == trogonai_harness_tools::run_script::SCRIPT_TOOL_NAME && self.runtime.scripts.is_some()
        {
            return true;
        }
        if self.runtime.mcp.is_none() {
            return false;
        }
        if self.registry.get(&call.name).is_some() {
            return MCP_META_TOOLS.contains(&call.name.as_str());
        }
        self.mcp_serves(&call.name).await
    }

    async fn execute_shared(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        let broker = self.runtime.mcp.as_deref();
        let rules = trogonai_harness_permissions::gate::RuleGate::new(self.rules.clone())
            .with_resolved_read_projection()
            .with_grants(request.session_grants.clone());
        let dispatcher = mcp_dispatcher(self.registry.clone(), Arc::new(rules), Arc::new(WasiTimer))
            .admitting(&self.session_id, &request.call);
        let context = self.call_context(request.call.id.clone());
        let caller = self
            .runtime
            .mcp
            .clone()
            .map(|broker| broker as Arc<dyn DynamicToolCaller>);
        let machine = trogonai_harness_agent::tool_runtime::ToolMachine {
            dispatcher: &dispatcher,
            context: &context,
            clock: self.runtime.clock.as_ref(),
            dynamic_tools: caller.as_ref(),
            admission: broker.map(|broker| broker as &dyn DynamicToolAdmission),
            directory: broker.map(|broker| broker as &dyn DynamicToolDirectory),
            approver: request.approver,
            mutations: None,
            journal: None,
            script_replay: None,
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        };
        trogonai_harness_agent::tool_runtime::execute_authorized(&machine, request).await
    }

    /// What a call the terminal hands on runs against: this turn's session and
    /// mode, a host with no files of its own, and the turn's cancellation.
    fn call_context(&self, call_id: ToolCallId) -> ToolContext {
        let host = Host::builder(
            trogonai_harness_host::Capabilities::SANDBOXED,
            self.runtime.clock.clone(),
            Arc::new(WorkspaceRootFiles::new(self.runtime.workspace_root.clone().into())),
            Arc::new(WasiHttpTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_optional_script_sandbox(self.runtime.scripts.clone())
        .build();
        ToolContext {
            host,
            session_id: self.session_id.clone(),
            call_id,
            mode: self.mode,
            workspace_roots: vec![self.runtime.workspace_root.clone().into()],
            home: None,
            tool_result_store: None,
            cancel: self.cancel.clone(),
            trace_parent: None,
        }
    }

    /// What the terminal itself settles about a call, before any rule or reviewer is read.
    ///
    /// A question to the person is the person's to answer, and a child turn carries its own
    /// permissions. `None` leaves the call to the shared ladder.
    async fn settled_locally<'grant>(&self, call: &ToolCall) -> Option<PermissionOutcome<'grant>> {
        let Some(tool) = self.registry.get(&call.name) else {
            // An MCP tool the host's broker serves is decided like any other
            // call; a name nothing here or there answers to is refused.
            if self.mcp_serves(&call.name).await {
                return None;
            }
            return Some(PermissionOutcome::refused(DenialReason::PolicyDenied));
        };
        // A file change is the ladder's to settle, against the host's own staged
        // preview; nothing about it is decided here except a tool that never asks.
        if tool.file_mutation().is_some() && tool.approval_policy() == ApprovalPolicy::AutoDenyOnAsk {
            return Some(PermissionOutcome::refused(DenialReason::PolicyDenied));
        }
        if call.name.as_str() == "ask_user_question" || (call.name.as_str() == "subagent" && self.children.is_some()) {
            return Some(PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary));
        }
        None
    }

    /// What the person at the terminal makes of a call the ladder left for them.
    ///
    /// The reviewer's verdict, when there was one, rides through to the admission: it is why the
    /// person was asked, not part of what they answered.
    async fn asked<'grant>(&self, call: &ToolCall, settled: PermissionOutcome<'grant>) -> PermissionOutcome<'grant> {
        if !trogonai_harness_tooling::permission_prompt::asks_a_person(&settled) {
            return settled;
        }
        if self
            .registry
            .get(&call.name)
            .is_some_and(|tool| tool.approval_policy() == ApprovalPolicy::AutoDenyOnAsk)
        {
            return PermissionOutcome::refused(DenialReason::PolicyDenied);
        }
        let auto_review = settled.auto_review().cloned();
        let question = match self
            .registry
            .get(&call.name)
            .and_then(|tool| crate::workspace_command::command_line(tool.as_ref(), call))
        {
            Some(command) => {
                let shown = crate::workspace_command::host_git_programs(&command).await;
                crate::workspace_command::question(call, command, shown)
            }
            None => crate::interaction::described(call),
        };
        let answer = match question {
            Some(question) => self.runtime.interaction.approve_once(question, &self.cancel).await,
            None => None,
        };
        if approved_once(answer, &self.cancel) {
            PermissionOutcome::Admitted {
                authority: ToolExecutionAuthority::Ordinary,
                human_approval: HumanApprovalProvenance::Once,
                feedback: None,
                auto_review,
            }
        } else {
            PermissionOutcome::refused(DenialReason::UserDenied)
        }
    }
}

/// How a terminal turn decides its calls.
///
/// What only the terminal can settle it settles itself; everything else goes through the same
/// ladder the native and ACP hosts use, rules, grants and the automatic reviewer included, and
/// whatever that leaves for a person is asked at the terminal.
struct TermPermission<'a> {
    turn: &'a AgentTurn<'a>,
    ladder: &'a TurnCallPermission<'a>,
    next_request: Cell<u64>,
}

#[async_trait(?Send)]
impl CallPermission for TermPermission<'_> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailed> {
        if let Some(settled) = self.turn.settled_locally(call).await {
            return Ok(settled);
        }
        // A staged file change is settled, and asked about, by the ladder itself: it
        // reviews the host's preview, and a person who approves it approves that change.
        if change.prepared().is_some() {
            let id = self.next_request.get();
            self.next_request.set(id.wrapping_add(1));
            return self
                .ladder
                .decide_asking(call, change, authority, revalidation, review, Some((self, id)))
                .await;
        }
        let settled = self
            .ladder
            .decide(call, change, authority, revalidation, review)
            .await?;
        Ok(self.turn.asked(call, settled).await)
    }
}

/// Whether the person gave the terminal's one answer, and the turn was not
/// cancelled while they did: anything else is a refusal.
fn approved_once(answer: Option<trogonai_harness_permissions::PromptAnswer>, cancel: &CancelToken) -> bool {
    matches!(answer, Some(trogonai_harness_permissions::PromptAnswer::Once)) && !cancel.is_cancelled()
}

/// Asks the person at the terminal what the ladder leaves for them about a file change.
#[async_trait(?Send)]
impl trogonai_harness_permissions::Prompter for TermPermission<'_> {
    async fn request(
        &self,
        request: trogonai_harness_permissions::PermissionRequest,
        call: &ToolCall,
        _review: Option<&trogonai_harness_text::FileReview<'_>>,
        _grant_offer: &[trogonai_harness_permissions::SessionGrant],
    ) -> Result<trogonai_harness_permissions::PromptResponse, trogonai_harness_permissions::PromptFailed> {
        let answer = self
            .turn
            .runtime
            .interaction
            .approve(call, request.into_file(), &self.turn.cancel)
            .await;
        let answer = if approved_once(answer, &self.turn.cancel) {
            trogonai_harness_permissions::PromptAnswer::Once
        } else {
            trogonai_harness_permissions::PromptAnswer::Deny
        };
        Ok(trogonai_harness_permissions::PromptResponse::new(answer, None))
    }
}

/// The terminal keeps no session-wide record of grants for another decider to read.
struct UnsharedGrants;

#[async_trait(?Send)]
impl GrantPropagation for UnsharedGrants {
    async fn retain(&self, _grant: &trogonai_harness_permissions::SessionGrant) {}
    async fn announce(&self, _grant: &trogonai_harness_permissions::SessionGrant) {}
}
#[async_trait(?Send)]
impl ToolExecutor for AgentTurn<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        if self.cancel.is_cancelled() {
            return Err(ToolRunError::CancelledBeforeExecution);
        }
        if !self
            .ledger
            .lock()
            .expect("local call ledger")
            .insert(request.call.id.clone())
        {
            return Ok(ToolExecutionResult::failure(
                "this call already started; inspect its effects before requesting a new call",
            ));
        }
        if self
            .registry
            .get(&request.call.name)
            .is_some_and(|tool| tool.file_mutation().is_some())
        {
            if request.lifecycle_id.as_ref().is_none_or(|id| id.turn != self.turn_id) {
                return Ok(ToolExecutionResult::failure("file mutation belongs to another turn"));
            }
            // Only the change the host staged and the ladder admitted is committed,
            // and the host is told who approved it.
            let retained = match &request.authority {
                ToolExecutionAuthority::FileMutation(authorization) => authorization
                    .retained_for(&request.call)
                    .filter(|retained| retained.0.session_id() == &self.session_id),
                _ => None,
            };
            let (Some(retained), Some(approver)) = (retained, request.mutation_approver.as_ref()) else {
                return Ok(ToolExecutionResult::failure(
                    "file mutation requires the staged change and its recorded approval",
                ));
            };
            return match retained.0.commit(approver, &self.cancel).await {
                Ok(mut outcome) => {
                    if !outcome.is_error
                        && matches!(request.call.name.as_str(), "write_file" | "edit_file")
                        && let Some(language) = &self.runtime.language
                        && let Some(report) = mutation_diagnostics(
                            language,
                            &self.session_id,
                            &self.runtime.workspace_root,
                            retained.0.proof().canonical_target_path(),
                            &self.cancel,
                        )
                        .await
                    {
                        outcome.content.push('\n');
                        outcome.content.push_str(&report);
                    }
                    let mut execution = crate::finish_tool_outcome(&request, outcome);
                    if execution.status == trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success {
                        execution.diff_entry = change_diff(retained.0.preview());
                    }
                    Ok(execution)
                }
                Err(ToolError::Cancelled) => Err(ToolRunError::Cancelled),
                // The host refused the approval or the commit.
                Err(error @ ToolError::Denied(_)) => Ok(ToolExecutionResult::denied(error.to_string())),
                Err(error) => Ok(ToolExecutionResult::failure(error.to_string())),
            };
        }
        if request.call.name.as_str() == "subagent"
            && let Some(children) = &self.children
        {
            let context = self.call_context(request.call.id.clone());
            return children
                .execute(
                    &request,
                    &context,
                    self.runtime.interaction.as_ref(),
                    &self.registry,
                    &self.feedback,
                )
                .await;
        }
        if request.call.name.as_str() == "ask_user_question" {
            let question = trogonai_harness_agent::question_tool::ask_question_batch(
                &request.call.arguments_json,
                self.runtime.interaction.as_ref(),
            );
            let cancelled = self.cancel.cancelled();
            futures_util::pin_mut!(question, cancelled);
            let result = match futures_util::future::select(question, cancelled).await {
                futures_util::future::Either::Left((result, _)) => result,
                futures_util::future::Either::Right(_) => {
                    self.runtime.interaction.clear();
                    return Err(ToolRunError::Cancelled);
                }
            };
            return match result {
                Ok(text) => Ok(ToolExecutionResult::success(text)),
                Err(trogonai_harness_agent::question_tool::AskQuestionError::Asking(
                    trogonai_harness_agent::question_tool::AskFailure::Interrupted,
                )) => Err(ToolRunError::Cancelled),
                Err(error) => Ok(ToolExecutionResult::failure(error.to_string())),
            };
        }
        if self.uses_shared_dispatch(&request.call).await {
            return self.execute_shared(request).await;
        }
        let command = request.lifecycle_id.clone().filter(|_| {
            self.registry
                .get(&request.call.name)
                .is_some_and(|tool| crate::workspace_command::runs_a_command(tool.as_ref()))
        });
        if let Some(id) = &request.lifecycle_id
            && let Some(definition) = self
                .runtime
                .host_definitions
                .iter()
                .find(|definition| definition.name == request.call.name.as_str() && !definition.provider_executed)
            && let Some(started) = presentation::started_line(&self.registry, definition, &request.call)
        {
            self.feedback.started(id, started);
        }
        let call = self.runtime.execute_tool_call(request);
        let cancelled = self.cancel.cancelled();
        futures_util::pin_mut!(call, cancelled);
        match futures_util::future::select(cancelled, call).await {
            futures_util::future::Either::Right((result, _)) => {
                if let (Some(id), Ok(execution)) = (command, &result)
                    && presentation::produced_command_output(execution)
                {
                    self.feedback.ran_command(id);
                }
                result
            }
            futures_util::future::Either::Left(_) => Err(ToolRunError::Cancelled),
        }
    }
    fn format_error(&self, name: &ToolName, error: &ToolRunError) -> String {
        format!("{name}: {error}")
    }
}

// A guest mutation carries a preview and digests, not the full preimage needed
// for a native change-tracker handoff. The server reads the committed file.
async fn mutation_diagnostics(
    language: &trogonai_harness_acp::server::OpenedLanguage,
    session: &trogonai_harness_types::SessionId,
    workspace: &str,
    path: &str,
    cancel: &CancelToken,
) -> Option<String> {
    let root = WorkspaceRoot::new(workspace).ok()?;
    let paths = [std::path::PathBuf::from(path)];
    if !root.contains(&paths[0]) || cancel.is_cancelled() {
        return None;
    }
    let report = language.services.diagnostics(DiagnosticsRequest {
        session,
        paths: &paths,
        view: DiagnosticsView::Changes,
        deadline: language.deadline,
        cancel,
    });
    let cancelled = cancel.cancelled();
    futures_util::pin_mut!(report, cancelled);
    match futures_util::future::select(cancelled, report).await {
        futures_util::future::Either::Left(_) => None,
        futures_util::future::Either::Right((report, _)) => render_report(&report, Some(&root), ReportStyle::AfterStep),
    }
}

struct HostToolDescriptor {
    spec: ToolSpec,
    policy: ApprovalPolicy,
    available: bool,
    mutation: Option<trogonai_harness_tooling::host_tool_runtime::HostFileMutation>,
}
#[async_trait(?Send)]
impl Tool for HostToolDescriptor {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn approval_policy(&self) -> ApprovalPolicy {
        self.policy
    }
    fn presentation(&self) -> trogonai_harness_contracts::CallPresentation {
        presentation::HostPresentation::of(self.spec.permission_target, self.mutation).presentation()
    }
    fn presentation_for(&self, arguments: &serde_json::Value) -> trogonai_harness_contracts::CallPresentation {
        presentation::HostPresentation::of(self.spec.permission_target, self.mutation).presentation_for(arguments)
    }
    fn is_available(&self, _host: &Host) -> bool {
        self.available
    }
    fn requires_approval(&self) -> bool {
        true
    }
    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.mutation
            .filter(|mutation| mutation.stages_content())
            .map(|_| self as &dyn FileMutationTool)
    }
    fn created_directory(&self, arguments: &serde_json::Value) -> Option<String> {
        // Only a declared directory creation may skip the reviewer.
        if self.mutation != Some(trogonai_harness_tooling::host_tool_runtime::HostFileMutation::CreateDirectory) {
            return None;
        }
        arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }
    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        match trogonai_harness_mcp::schema::validate_value(&self.spec.input_schema, arguments, &Default::default())
            .map_err(|error| error.to_string())?
        {
            trogonai_harness_mcp::schema::Outcome::Valid => Ok(()),
            _ => Err("the arguments do not match the host tool schema".to_owned()),
        }
    }
    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Denied(
            "host tools require the terminal turn executor".into(),
        ))
    }
}

/// A host tool as one turn registers it: the host's descriptor, and the
/// changes this turn staged for it, which it hands on to the dispatcher.
///
/// The descriptor stays shareable across threads, as a file mutation tool must
/// be; the staged changes belong to this turn alone.
struct TurnHostTool {
    inner: HostToolDescriptor,
    staged: Rc<crate::mutations::Mutations>,
}
#[async_trait(?Send)]
impl Tool for TurnHostTool {
    fn spec(&self) -> &ToolSpec {
        self.inner.spec()
    }
    fn approval_policy(&self) -> ApprovalPolicy {
        self.inner.approval_policy()
    }
    fn presentation(&self) -> trogonai_harness_contracts::CallPresentation {
        self.inner.presentation()
    }
    fn presentation_for(&self, arguments: &serde_json::Value) -> trogonai_harness_contracts::CallPresentation {
        self.inner.presentation_for(arguments)
    }
    fn is_available(&self, host: &Host) -> bool {
        self.inner.is_available(host)
    }
    fn requires_approval(&self) -> bool {
        self.inner.requires_approval()
    }
    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.inner.file_mutation()
    }
    fn created_directory(&self, arguments: &serde_json::Value) -> Option<String> {
        self.inner.created_directory(arguments)
    }
    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        self.inner.validate(arguments)
    }
    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.inner.call(arguments, context).await
    }
    /// The change the host staged for this call when it was validated.
    ///
    /// Staging happens before preparation, so preparation proves the change
    /// with the host's own proof; the dispatcher takes the result here.
    async fn stage_file_mutation(
        &self,
        call: &ToolCall,
        _context: &ToolContext,
        _invocation: trogonai_harness_contracts::AdmittedToolInvocation,
    ) -> Result<Option<trogonai_harness_contracts::RetainedMutation>, ToolError> {
        if self.inner.mutation.is_none() {
            return Ok(None);
        }
        self.staged
            .take(&call.id)
            .map(Some)
            .ok_or_else(|| ToolError::Denied("the host staged no change for this call".into()))
    }
}

fn registry(
    definitions: &[wit_tool::Definition],
    mutations: &Rc<crate::mutations::Mutations>,
) -> Result<Registry, String> {
    let mut registry = Registry::new();
    for definition in definitions {
        if definition.provider_executed {
            continue;
        }
        if definition.runs_in_parallel
            || definition.description.len() > trogonai_harness_tooling::host_tool_runtime::MAX_DESCRIPTION_BYTES
        {
            return Err("unsupported host tool descriptor".to_owned());
        }
        let name = ToolName::new(definition.name.clone()).map_err(|error| error.to_string())?;
        if name.as_str() == "ask_user_question" {
            return Err("the host tool shadows the terminal question tool".into());
        }
        let schema: serde_json::Value =
            serde_json::from_str(&definition.input_schema_json).map_err(|error| error.to_string())?;
        if !schema.is_object()
            || definition.input_schema_json.len() > trogonai_harness_tooling::host_tool_runtime::MAX_SCHEMA_BYTES
        {
            return Err("invalid host tool schema".into());
        }
        if trogonai_harness_mcp::schema::validate_schema_value(&schema, &Default::default())
            .map_err(|error| error.to_string())?
            != trogonai_harness_mcp::schema::Assessment::LocallyEvaluable
        {
            return Err("the terminal cannot validate this host tool schema".to_owned());
        }
        let spec = ToolSpec {
            name,
            description: definition.description.clone(),
            input_schema: schema,
            risk: match definition.risk {
                wit_tool::Risk::ReadOnly => trogonai_harness_contracts::ToolRisk::ReadOnly,
                wit_tool::Risk::Reversible => trogonai_harness_contracts::ToolRisk::Reversible,
                wit_tool::Risk::Irreversible => trogonai_harness_contracts::ToolRisk::Irreversible,
            },
            permission_target: match definition.permission_target {
                wit_tool::PermissionTarget::ToolName => trogonai_harness_contracts::PermissionTarget::ToolName,
                wit_tool::PermissionTarget::PathExisting => trogonai_harness_contracts::PermissionTarget::PathExisting,
                wit_tool::PermissionTarget::PathOptionalExisting => {
                    trogonai_harness_contracts::PermissionTarget::PathOptionalExisting
                }
                wit_tool::PermissionTarget::PathCreateParent => {
                    trogonai_harness_contracts::PermissionTarget::PathCreateParent
                }
                wit_tool::PermissionTarget::PathExistingParent => {
                    trogonai_harness_contracts::PermissionTarget::PathExistingParent
                }
                wit_tool::PermissionTarget::CommandCwd => trogonai_harness_contracts::PermissionTarget::CommandCwd,
                wit_tool::PermissionTarget::Url => trogonai_harness_contracts::PermissionTarget::Url,
            },
            permission_category: None,
        };
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the registry holds every tool behind an Arc, and the terminal's turn and its \
                      tools run on one guest executor"
        )]
        let tool = Arc::new(TurnHostTool {
            staged: Rc::clone(mutations),
            inner: HostToolDescriptor {
                spec,
                policy: match definition.approval_policy {
                    wit_tool::ApprovalPolicy::Standard => ApprovalPolicy::Standard,
                    wit_tool::ApprovalPolicy::AskOnly => ApprovalPolicy::AskOnly,
                    wit_tool::ApprovalPolicy::AutoDenyOnAsk => ApprovalPolicy::AutoDenyOnAsk,
                },
                available: definition.available,
                mutation: definition.file_mutation.map(host_mutation),
            },
        });
        registry.register(tool).map_err(|error| error.to_string())?;
    }
    registry
        .register(Arc::new(
            trogonai_harness_agent::question_tool::AskUserQuestionTool::new(),
        ))
        .map_err(|error| error.to_string())?;
    Ok(registry)
}

fn host_mutation(mutation: wit_tool::FileMutation) -> trogonai_harness_tooling::host_tool_runtime::HostFileMutation {
    match mutation {
        wit_tool::FileMutation::Write => trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Write,
        wit_tool::FileMutation::Edit => trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Edit,
        wit_tool::FileMutation::CreateDirectory => {
            trogonai_harness_tooling::host_tool_runtime::HostFileMutation::CreateDirectory
        }
        wit_tool::FileMutation::Remove => trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Remove,
        wit_tool::FileMutation::Rename => trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Rename,
        wit_tool::FileMutation::Copy => trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Copy,
    }
}

/// What the permission ladder reads about a name the registry does not hold:
/// whether the host's MCP broker serves it, as ACP's judgement asks its broker.
struct BrokerCatalog<'a>(Option<&'a trogonai_harness_guest_backend::terminal_backend::WitMcpBroker>);

#[async_trait(?Send)]
impl trogonai_harness_tooling::DynamicToolCatalog for BrokerCatalog<'_> {
    async fn is_available(&self, name: &ToolName) -> bool {
        match self.0 {
            Some(broker) => {
                trogonai_harness_mcp::runtime::DynamicToolAdmission::has(
                    broker,
                    name.as_str(),
                    trogonai_harness_mcp::runtime::Access::Unrestricted,
                )
                .await
            }
            None => false,
        }
    }
}

fn register_mcp_tools(
    registry: &mut Registry,
    broker: &Arc<trogonai_harness_guest_backend::terminal_backend::WitMcpBroker>,
) -> Result<(), String> {
    let catalog: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCatalog> = broker.clone();
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the registry holds every tool behind an Arc, and the terminal's turn, its \
                  tools and the broker run on one guest executor"
    )]
    let search = Arc::new(trogonai_harness_tools::mcp_meta::McpSearchToolsTool::new().searching(catalog.clone()));
    registry.register(search).map_err(|error| error.to_string())?;
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the registry holds every tool behind an Arc, and the terminal's turn, its \
                  tools and the broker run on one guest executor"
    )]
    let select = Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(catalog));
    registry.register(select).map_err(|error| error.to_string())?;
    Ok(())
}

fn register_code_mode(registry: &mut Registry, mcp: bool) -> Result<(), String> {
    let reach = trogonai_harness_tools::run_script::ScriptReach::of(registry, |_| true, mcp);
    if let Some(script) = trogonai_harness_tools::run_script::RunScriptTool::reaching(&reach) {
        registry.register(Arc::new(script)).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[async_trait(?Send)]
impl CallClassifier for AgentTurn<'_> {
    async fn validation(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        let Some(tool) = self.registry.get(&call.name) else {
            return Ok(None);
        };
        let arguments = match serde_json::from_str(&call.arguments_json) {
            Ok(arguments) => arguments,
            Err(_) => {
                return Ok(Some(CallbackTerminal::failed("tool arguments were not valid JSON")));
            }
        };
        if let Err(error) = tool.validate(&arguments) {
            return Ok(Some(CallbackTerminal::failed(error)));
        }
        // A file change is staged with the host here, before preparation, so
        // the host's proof of it is what preparation and the ladder read.
        if let Some(mutation) = tool.file_mutation() {
            let input = match mutation.mutation_input(&arguments) {
                Ok(input) => input,
                Err(error) => return Ok(Some(CallbackTerminal::failed(error.to_string()))),
            };
            let root = match WorkspaceRoot::new(self.runtime.workspace_root.clone()) {
                Ok(root) => root,
                Err(error) => return Ok(Some(CallbackTerminal::failed(error.to_string()))),
            };
            let (Some(input_bytes), Some(max_result_bytes)) = (
                std::num::NonZeroU64::new(call.arguments_json.len() as u64),
                std::num::NonZeroU64::new(OutputLimit::DEFAULT.max_bytes as u64),
            ) else {
                return Ok(Some(CallbackTerminal::failed(
                    "a file mutation needs arguments and a result budget",
                )));
            };
            let request = crate::bindings::trogonstack::trogonai::host_tools::ToolCall {
                session_id: self.session_id.as_str().to_owned(),
                turn_id: self.turn_id.get(),
                id: call.id.as_str().to_owned(),
                name: call.name.as_str().to_owned(),
                input_json: call.arguments_json.clone(),
                workspace_ids: vec!["workspace-0".to_owned()],
                input_byte_length: input_bytes.get(),
                max_result_bytes: max_result_bytes.get(),
                deadline_after_nanos: None,
                cancelled: self.cancel.is_cancelled(),
                replay_policy: wit_tool::HostReplayPolicy::Never,
                metadata: Vec::new(),
            };
            let invocation = trogonai_harness_contracts::AdmittedToolInvocation {
                turn_id: self.turn_id,
                input_bytes,
                max_result_bytes,
                deadline: None,
            };
            let stage = self
                .mutations
                .stage(request, root, input, self.session_id.clone(), invocation);
            let cancelled = self.cancel.cancelled();
            futures_util::pin_mut!(stage, cancelled);
            return Ok(match futures_util::future::select(stage, cancelled).await {
                futures_util::future::Either::Left((Ok(()), _)) => None,
                futures_util::future::Either::Left((Err(error), _)) => {
                    Some(CallbackTerminal::failed(error.to_string()))
                }
                futures_util::future::Either::Right(_) => {
                    Some(CallbackTerminal::failed("file mutation staging cancelled"))
                }
            });
        }
        Ok(None)
    }
    async fn availability(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(self
            .registry
            .get(&call.name)
            .filter(|tool| {
                call.name.as_str() != "ask_user_question"
                    && (call.name.as_str() != "lsp" || self.runtime.language.is_none())
                    && !MCP_META_TOOLS.contains(&call.name.as_str())
                    && (call.name.as_str() != "subagent" || self.children.is_none())
                    && !self.runtime.host_definitions.iter().any(|definition| {
                        definition.name == tool.spec().name.as_str()
                            && definition.available
                            && !definition.provider_executed
                    })
            })
            .map(|_| CallbackTerminal::failed("the host tool is unavailable")))
    }
}

impl FileMutationTool for HostToolDescriptor {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let string = |key: &str| {
            arguments
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("missing {key}")))
        };
        match self.mutation {
            Some(trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Write) => Ok(MutationInput::Write {
                path: string("path")?,
                content: string("content")?,
            }),
            Some(trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Edit) => {
                trogonai_harness_tooling::mutation_arguments::edit_input(arguments)
            }
            Some(
                trogonai_harness_tooling::host_tool_runtime::HostFileMutation::CreateDirectory
                | trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Remove
                | trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Rename
                | trogonai_harness_tooling::host_tool_runtime::HostFileMutation::Copy,
            )
            | None => Err(ToolError::InvalidArguments(
                "this host tool is not a file mutation".to_owned(),
            )),
        }
    }
}

mod admission;
pub(crate) mod feedback;
mod presentation;

#[cfg(test)]
mod tests;
