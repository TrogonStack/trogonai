//! Running a subagent child's turn on the ACP session that started it.
//!
//! `context_providers` has no counterpart in `runSubagentChild` at all: the
//! reference has nothing resembling a provider list at this call site, only
//! the two fields above. It is left empty here, which runs no provider
//! rather than a wrong one, until the per-turn provider list the parent
//! turn in [`crate::prompt::handle_prompt`] assembles is threaded through
//! this seam as well.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_agent::runtime_preparation::RuntimeClassifier;
use trogonai_harness_agent::subagent_adapter::context::{Config, ToolWorld};
use trogonai_harness_agent::subagent_adapter::run_with_permission_dispatch as run_child_turn;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::ChildRunner;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::permission::{
    AdmittedChildDispatch, ChildDispatchFactory,
};
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::Runtime;
use trogonai_harness_agent::subagent_execution::turn_context::TurnContext;
use trogonai_harness_host::directory::{Directory, DirectoryTree};
use trogonai_harness_host::fs::FsError;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::{CancelToken, Host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_skills::{
    Catalog, LoadEnv, SkillExecution, SkillHost, SkillOutput, SkillRequest, explicit_binding_plan,
    explicit_prompt_section, load_skill,
};
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::{AdmissionSnapshot, QueuedMessage};
use trogonai_harness_tooling::resolved_admission::HostSandboxDefault;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use crate::prompt::context::AcpContext;
use crate::prompt::gateway_tools::build_gateway_tool_projection;

mod constants;
use constants::CHILD_TOOL_WORLD_CALL_ID;

impl AdmittedChildDispatch for crate::prompt::tool_machine::ToolMachineParts {
    fn dispatcher(&self) -> &trogonai_harness_tooling::dispatch::Dispatcher {
        self.dispatcher()
    }

    fn context(&self) -> &trogonai_harness_contracts::tool::ToolContext {
        self.context()
    }
}

impl<Transport> ChildDispatchFactory for AcpContext<Transport> {
    fn approval_policy(&self) -> Option<&dyn trogonai_harness_permissions::approval_policy::ApprovalDecisionPolicy> {
        self.handles().cfg.approval_policy.as_deref()
    }

    fn for_call(
        &self,
        request: &trogonai_harness_agent::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Box<dyn AdmittedChildDispatch> {
        Box::new(self.admitted_tool_machine(request))
    }
}

/// The host's directory tree, reached through the platform host the
/// connection already lends every tool call.
///
/// A child's own copy of [`crate::prompt::tool_world`]'s private `HostTree`:
/// [`Host::directories`] lends the tree, [`FileTargetPreparer::new`] wants to
/// own it, and holding the (cheaply cloned) host and answering `root`
/// through it is the one way to own a tree without a second accessor on
/// [`Host`]. Kept as its own copy rather than reused from that module, since
/// its adapter is private there.
struct ChildDirectoryTree(Host);

#[async_trait]
impl DirectoryTree for ChildDirectoryTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        match self.0.directories() {
            Some(tree) => tree.root().await,
            None => Err(FsError::Unsupported),
        }
    }
}

struct ChildMcpCaller<Transport> {
    context: AcpContext<Transport>,
    max_result_bytes: usize,
}

#[async_trait(?Send)]
impl<Transport: HttpTransport + Clone + 'static> trogonai_harness_mcp::runtime::DynamicToolCaller
    for ChildMcpCaller<Transport>
{
    async fn call(
        &self,
        name: &str,
        arguments_json: &str,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        self.call_with_access(name, arguments_json, trogonai_harness_mcp::runtime::Access::Disabled)
            .await
    }
    async fn call_with_access(
        &self,
        name: &str,
        arguments_json: &str,
        access: trogonai_harness_mcp::runtime::Access<'_>,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        self.call_with_meta(
            name,
            arguments_json,
            access,
            trogonai_harness_mcp::runtime::CallMeta::default(),
        )
        .await
    }
    async fn call_with_meta(
        &self,
        name: &str,
        arguments_json: &str,
        access: trogonai_harness_mcp::runtime::Access<'_>,
        meta: trogonai_harness_mcp::runtime::CallMeta<'_>,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        if let Some(broker) = &self.context.handles().mcp_broker {
            return broker.call_with_meta(name, arguments_json, access, meta).await;
        }
        crate::prompt::mcp_bridge::mcp_call_tool(
            &self.context,
            name,
            arguments_json,
            trogonai_harness_tooling::OutputLimit {
                max_bytes: self.max_result_bytes,
            },
            trogonai_harness_mcp::runtime::CallOptions {
                requests: None,
                cancel_flag: Some(self.context.handles().session.cancel_flag.as_ref()),
                progress: None,
                input_responder: None,
                continuation: None,
                access,
                meta,
            },
        )
        .await
        .map_err(|error| trogonai_harness_mcp::runtime::RuntimeError::failed(format!("{error:?}")))
    }
}

/// Runs a subagent child's turn on the ACP session that started it, once
/// this runner is told which [`Runtime`] carries its calls back to the
/// parent.
///
/// [`Runtime::new`] takes its `child_runner` as `&dyn ChildRunner` before the `Runtime` it
/// builds exists, and [`Config::host`] this runner eventually builds needs a reference to that
/// very `Runtime` -- so neither can hand the other a reference at construction time. The
/// two-step init below is what breaks that cycle: [`Self::new`] builds a runner with nothing to
/// forward through, [`Runtime::new`] borrows it as `child_runner`, and [`Self::bind`] is called
/// once, immediately after, with the runtime it just returned.
pub struct SubagentChild<'call, Transport> {
    ctx: &'call AcpContext<Transport>,
    runtime: Cell<Option<&'call Runtime<'call>>>,
}

impl<'call, Transport> SubagentChild<'call, Transport> {
    /// A runner over `ctx`, with no runtime to forward a child's calls
    /// through yet.
    #[must_use]
    pub const fn new(ctx: &'call AcpContext<Transport>) -> Self {
        Self {
            ctx,
            runtime: Cell::new(None),
        }
    }

    /// Wires this runner to the [`Runtime`] whose `child_runner` it is.
    ///
    /// Called exactly once, right after `Runtime::new` returns. Whoever
    /// reaches a live child afterward -- `handle_prompt`'s prompt loop among
    /// them -- goes through that same `Runtime`, not through this runner
    /// directly, so this is the only caller that ever needs it.
    pub fn bind(&self, runtime: &'call Runtime<'call>) {
        self.runtime.set(Some(runtime));
    }

    /// Whether [`Self::bind`] has run yet.
    ///
    /// A call to [`ChildRunner::run`] before this is `true` cannot reach a
    /// parent at all, so it refuses immediately instead of touching anything
    /// else it was handed.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.runtime.get().is_some()
    }
}

#[async_trait(?Send)]
impl<'call, Transport> ChildRunner for SubagentChild<'call, Transport>
where
    Transport: HttpTransport + Clone + 'static,
{
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        admission: AdmissionSnapshot,
        cancel: &CancelToken,
        _communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        let Some(host) = self.runtime.get() else {
            return Err(ServiceError::ProviderFailed);
        };

        let handles = self.ctx.handles();
        // The parent session's tally, which the child's replies are charged to.
        let parent_spent = handles.session.tokens_spent().await;
        // A session with no workspace runs no child, as before; one that has
        // one roots the child's tools at the child's own session root, which
        // is its worktree when it was isolated.
        let Some(launch_root) = handles.workspace_root.clone() else {
            return Err(ServiceError::ProviderFailed);
        };
        let Ok(project_root) = trogonai_harness_workspace::root::WorkspaceRoot::new(turn.workspace_root().as_path())
        else {
            return Err(ServiceError::ProviderFailed);
        };
        let project_root = &project_root;
        // The file tools were admitted to the session's root when they were
        // registered, so a child rooted elsewhere is given copies admitted to
        // its own root, or no turn at all; never the parent's.
        //
        // Two registries are rebound: the one the child's model is shown and
        // the one its calls dispatch through, which carries whatever the
        // session's context installed (`with_active_tools`) and so is not the
        // same set. The composition builds a root's components once and serves
        // both from them, so the second rebind only swaps tools by name.
        let rebind = |registry: &trogonai_harness_tooling::Registry| {
            trogonai_harness_agent::workspace_tools::registry_for_root(
                registry,
                launch_root.as_path(),
                project_root.as_path(),
                handles.cfg.workspace_tools(),
            )
            .map_err(|_| ServiceError::ProviderFailed)
        };
        let limits = handles.context_limits;
        let trace_log_path = handles.host.tracer.log_path();

        let active_tools = crate::prompt::host_tools::ActiveToolSet::for_turn(handles, None)
            .map_err(|_| ServiceError::ProviderFailed)?;
        let gateway_tools = build_gateway_tool_projection(handles, &active_tools.registry);
        let child_tools = rebind(&active_tools.registry)?;

        let (
            skills_prompt_section,
            skills_omitted,
            skills_snapshot,
            diagnostics_snapshot,
            context_enabled,
            project_context,
            lifecycle_view,
        ) = {
            let connection = handles.connection.borrow();
            let bounded = connection.skills.bounded_prompt_section(&limits, trace_log_path);
            (
                bounded.text,
                bounded.omitted_count > 0,
                connection.skills.skills().to_vec(),
                connection.skills.diagnostics().to_vec(),
                connection.context_enabled,
                connection.context_snapshot.model_visible_text().to_owned(),
                connection.lifecycle_view.clone(),
            )
        };

        let (
            authorization,
            credential_source,
            agent_step_limit,
            turn_tokens,
            fast_mode,
            service_tier,
            routing,
            first_call_tool_choice,
            max_tool_result_bytes,
        ) = {
            let settings = handles.session.settings.borrow();
            (
                settings.authorization.clone(),
                settings.credential_source,
                // A child is held to the session's cap and to its own,
                // whichever is tighter: delegating must not be a way around
                // either.
                settings.agent_step_limit.tighter(settings.subagent_step_limit),
                settings.turn_tokens,
                settings.fast_mode,
                settings
                    .service_tier
                    .process_override
                    .unwrap_or_else(|| turn.service_tier_preference()),
                settings.provider_routing.clone(),
                settings.first_call_tool_choice.clone(),
                settings.max_tool_result_bytes,
            )
        };

        let catalog = Catalog {
            skills: &skills_snapshot,
            diagnostics: &diagnostics_snapshot,
        };
        let plan = explicit_binding_plan(catalog.skills, &message.content, &[]);
        let mut preloaded: HashMap<PathBuf, SkillExecution> = HashMap::with_capacity(plan.len());
        for binding in &plan {
            let request = SkillRequest {
                name: binding.name,
                location: Some(binding.path),
                resource: None,
                offset: 0,
            };
            let execution = load_skill(
                LoadEnv {
                    host: SkillHost::new(handles.host.files.as_ref(), handles.host.platform.directories()),
                    tracer: &handles.host.tracer,
                    catalog,
                    limits: &limits,
                    max_tool_result_bytes: Some(max_tool_result_bytes),
                    authorities: &handles.cfg.skill_symlink_authorities().current(),
                },
                request,
            )
            .await
            .unwrap_or_else(|error| {
                SkillExecution::Failure(SkillOutput {
                    model_output: error.to_string(),
                    ..SkillOutput::default()
                })
            });
            preloaded.insert(binding.path.to_path_buf(), execution);
        }
        let explicit_skills = explicit_prompt_section(catalog, &message.content, &[], |name, path| {
            preloaded.remove(path).unwrap_or_else(|| {
                SkillExecution::Failure(SkillOutput {
                    model_output: format!("the skill \"{name}\" was not preloaded for this turn"),
                    ..SkillOutput::default()
                })
            })
        });

        let synthetic_call = ToolCall::local(
            const { ToolCallId::from_static(CHILD_TOOL_WORLD_CALL_ID) },
            const { ToolName::from_static("bash") },
            "{}".to_owned(),
        );
        let tool_machine_parts = self.ctx.tool_machine(&synthetic_call);
        let dispatched_tools = rebind(tool_machine_parts.dispatcher().registry())?;
        let tool_machine_parts = tool_machine_parts.for_child(project_root.as_path().to_path_buf(), dispatched_tools);
        let resolver = handles.host.tool_path_resolver();
        let targets = WorkspaceTargets::new(handles.host.tool_path_resolver());
        let mutations = FileTargetPreparer::new(Arc::new(ChildDirectoryTree(handles.host.tool_host())));
        let classifiers = RuntimeClassifier::new(None, None);
        let permission_reviewer = handles.connection.borrow().permission_reviewer.clone();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "ACP child MCP callers stay on their executor thread"
        )]
        let mcp_caller: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCaller> = Arc::new(ChildMcpCaller {
            context: self.ctx.detached(),
            max_result_bytes: max_tool_result_bytes.max_bytes,
        });
        let mcp_admission =
            crate::prompt::mcp_catalog::SessionMcpCatalog::new(handles.clone(), self.ctx.captured().clone());
        let managed_skills = handles.host.home.as_ref().map_or_else(
            || std::path::PathBuf::from(".trogonai-agent/skills"),
            |home| home.profile().managed_skills_dir(),
        );
        let capability_search = trogonai_harness_tools::capability_search::CapabilitySearchTool::new(managed_skills)
            .with_symlink_authorities(handles.cfg.skill_symlink_authorities().clone())
            .with_limits(handles.context_limits)
            .with_max_tool_result_bytes(max_tool_result_bytes.max_bytes);
        let file_mutations = handles.host.platform.directories().map(|directories| {
            trogonai_harness_agent::tool_runtime::FileMutationMachine {
                environment: trogonai_harness_tooling::mutation_commit::ApplyEnvironment {
                    directories,
                    entropy: handles.host.entropy.as_ref(),
                    clock: handles.host.clock.as_ref(),
                    cancel,
                },
                tracer: handles.host.tracer.as_ref(),
            }
        });
        let tools = ToolWorld {
            dispatcher: tool_machine_parts.dispatcher(),
            tool_context: tool_machine_parts.context(),
            dynamic_tools: Some(&mcp_caller),
            admission: Some(&mcp_admission),
            catalog: Some(&mcp_admission),
            capability_search: Some(&capability_search),
            file_mutations: file_mutations.as_ref(),
            journal: Some(tool_machine_parts.journal()),
            workspace_root: project_root,
            targets: &targets,
            resolver: &resolver,
            mutations: &mutations,
            classifiers: &classifiers,
            project: &handles.cfg.context_registry,
            reviewer: permission_reviewer.as_deref(),
            sandbox_default: HostSandboxDefault::default(),
            target_os: TargetOs::current(),
            login_shell: handles.host.login_shell.as_deref(),
        };

        let local_usage = trogonai_harness_agent::local_usage::LocalUsage::of(
            handles.host.usage_ledger.as_ref(),
            credential_source,
            handles.session.settings().provider,
            admission.model.as_str(),
            &handles.host.tracer,
            cancel,
        );
        let prompt_policy = handles
            .cfg
            .prompt_policy
            .for_route(&handles.session.settings().provider, &admission.model);
        let config = Config {
            host,
            tools,
            system_prompt: prompt_policy.system_prompt().to_owned(),
            skills_prompt_section,
            skills_omitted,
            explicit_skills_prompt_section: explicit_skills.text,
            turn_guidance: prompt_policy.turn_guidance().to_owned(),
            definition: Some(prompt_policy.digest()),
            custom_tool_guidance: gateway_tools.custom_tool_guidance,
            context_providers: &[],
            context_enabled,
            project_context,
            lifecycle_view,
            authorization,
            credential_source,
            account_id: handles
                .session
                .settings()
                .account_id
                .as_deref()
                .and_then(|account| trogonai_harness_types::CredentialAccountId::parse(account).ok()),
            max_tool_result_bytes: Some(max_tool_result_bytes.max_bytes),
            first_call_tool_choice,
            fast_mode,
            service_tier,
            routing,
            workspace_root: Some(project_root.clone()),
            gateway_retry_count: handles.cfg.gateway_retry_count,
            gateway_chat_url: handles.cfg.gateway_chat_url.clone(),
            agent_step_limit,
            turn_tokens,
            // A child has no ceiling of its own here; it draws on the session's.
            session_tokens: trogonai_harness_config::MaxSessionTokens::Unbounded,
            parent_budget: Some(trogonai_harness_agent::session_spend::SessionBudget::new(
                parent_spent,
                handles.connection.borrow().session_tokens,
                None,
            )),
            access_scope: Some(handles.workspace_access.scope(project_root.clone())),
            context_limits: limits,
            agent_stream_provider: crate::server::stream_provider_for(
                &handles.cfg,
                handles.session.settings().provider,
                &handles.connection.borrow(),
                &handles.host,
                cancel.clone(),
                // A child's turns belong to the parent's conversation.
                Some(&handles.session.session_id),
            ),
            provider: handles.session.settings().provider,
            tool_registry: &child_tools,
            capabilities: self.ctx,
            local_usage: local_usage
                .as_ref()
                .map(|local| local as &dyn trogonai_harness_agent::runtime_deps::UsageTally),
            observation: handles
                .hooks
                .as_ref()
                .map(|hooks| hooks.observation(handles.session.session_id.clone(), self.ctx.turn_id())),
            parent_calls: Some(trogonai_harness_agent::subagent_adapter::context::ParentCalls {
                journal: handles.session.diagnostics.as_ref(),
                turn: std::num::NonZeroU64::new(self.ctx.turn_id().get()),
            }),
            telemetry: self.ctx.child_telemetry(turn.child_id()),
            // An ACP session has no run time limit to share.
            run_clock: None,
            // Only the launch plugin may reach a child, and only through its
            // own child hook. Session hooks, parent hooks and hosted
            // approvals stay on the parent turn.
            model_call: handles.cfg.model_call_hook.as_ref().and_then(|hook| hook.child_hook()),
        };

        let parent_prompter =
            crate::prompt::prompter::AcpPrompter::new(std::rc::Rc::new(std::cell::RefCell::new(self.ctx.detached())));
        let prompter = turn
            .child_id()
            .cloned()
            .zip(turn.active_work_id().cloned())
            .map(|(child_id, work_id)| host.permission_prompter(&parent_prompter, child_id, work_id, cancel));
        run_child_turn(
            config,
            turn,
            message,
            admission,
            cancel,
            prompter
                .as_ref()
                .map(|prompter| prompter as &dyn trogonai_harness_permissions::Prompter),
            Some(self.ctx),
        )
        .await
    }
}

#[cfg(test)]
mod tests;
