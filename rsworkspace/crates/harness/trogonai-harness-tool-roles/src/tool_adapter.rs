//! Presents loaded tool roles as tools in a native registry.
//!
//! A role is a component; the registry holds [`Tool`]s. This module joins them
//! through the host-tool runtime the embedding surfaces already use, so a
//! component-served tool passes the same dispatcher, permission gate, and
//! replay ledger as any other tool.
//!
//! [`Tool`]: trogonai_harness_contracts::Tool

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use async_trait::async_trait;
use futures_channel::{mpsc, oneshot};
use futures_util::{SinkExt, StreamExt};
use trogonai_harness_contracts::{
    AdmittedToolInvocation, ApprovalPolicy, CallPresentation, FileRead, HostToolConcurrency, HostToolEffect,
    HostToolExecutionPolicy, HostToolReplayPolicy, LabelArgKind, PermissionName, PermissionTarget, RetainedMutation,
    ToolConcurrencyCapacity, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{Clock, trace_event};
use trogonai_harness_tooling::argument_mapping::ArgumentMapping;
use trogonai_harness_tooling::host_tool_runtime::{
    HostFileMutation, HostToolDefinition, HostToolExecutor, HostToolInvocation, HostToolRuntime, ParseError,
};
use trogonai_harness_types::{
    ContentHash, ReadCoverage, ToolActivityKind, ToolCall, ToolCallId, ToolImage, ToolName, ToolUsage,
};

use crate::mutation_approval::{ComponentMutationApproval, MutationWorkspace};
use crate::native_tool_roles::{CompiledToolRoles, NativeToolRoles, RoleCallError, RoleCallRequest, ToolComponentPath};
use crate::staged_mutation::{
    MutationAdmission, StageRequest, StagedCall, StagedFileMutation, StagedMutationError, StagedMutationRunner,
    StagedMutations,
};
use crate::tool_role::ToolRoleWorld;
use crate::tool_types::trogonstack::trogonai_tool::types as wit;
use crate::{Capability, CapabilityAuthority, ComponentProfile, HostToolCallContext, InvocationRegistry};

mod constants;
mod presentation;
pub use constants::TOOL_COMPONENT_TRACE_SCOPE;
use constants::{EDIT_PERMISSION, REQUEST_BACKLOG};
use presentation::PresentedNames;
pub use presentation::{ToolPresentation, ToolPresentations};

/// Why loaded roles could not be presented as tools.
#[derive(Debug, thiserror::Error)]
pub enum ComponentToolError {
    /// A role described itself in a way the tool contract cannot carry.
    #[error("tool component `{0}` describes a tool the registry cannot represent")]
    InvalidDefinition(String),
    /// A role's declared file change does not match the world its component
    /// was admitted as, so no staged change could be held to it.
    #[error("tool component `{0}` declares a file change its world cannot make")]
    MutationUnsupported(String),
    /// The described tools could not form one runtime.
    #[error("tool components cannot be registered together: {0}")]
    Runtime(#[from] ParseError),
    /// The thread that runs role calls could not start.
    #[error("the tool component worker could not start: {0}")]
    Worker(#[source] std::io::Error),
    /// A presentation names a tool no loaded component serves.
    #[error("no tool component serves `{0}`, so it cannot be presented")]
    NotServed(String),
    /// A component tool was given more than one presentation.
    #[error("tool component `{0}` already has a presentation")]
    PresentedTwice(String),
}

/// Builds the tools `roles` serve, ready to register.
///
/// Each call a component answers is recorded in `tracer` under
/// [`TOOL_COMPONENT_TRACE_SCOPE`], so whoever reads the trace can tell which
/// calls a component served and which an approved external target was lent to.
///
/// A role runs unattended only when the host admitted its component as a
/// `workspace-read` or `search` world, which gives it no import that writes,
/// spawns, or reaches the network, and it declares read-only risk. Every other
/// role requires approval whatever it says about itself.
///
/// # Errors
///
/// Returns [`ComponentToolError`] when a role cannot be represented, declares a
/// file change its world cannot make, or the worker thread cannot start.
///
/// A role admitted as the `workspace-mutation` world is served only through a
/// staged change: the change is staged and previewed before permission, and
/// the component runs once, held to the exact change that was approved.
pub fn component_tools(
    roles: NativeToolRoles,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<HostToolRuntime, ComponentToolError> {
    presented_component_tools(roles, ToolPresentations::default(), clock, tracer)
}

/// Builds the tools `roles` serve, as [`component_tools`] does, offering each
/// one `presentations` names in its presentation instead of the way its
/// component describes it.
///
/// A presented tool still runs the component that serves it, under that
/// component's own name and with arguments in the shape it takes, and keeps
/// everything that decides what a call may do: its risk, permission target,
/// approval, execution policy, and declared file change. A tool with no
/// presentation is built exactly as [`component_tools`] builds it.
///
/// # Errors
///
/// Returns [`ComponentToolError::NotServed`] when a presentation names a tool
/// no loaded component serves, and otherwise fails as [`component_tools`]
/// does.
pub fn presented_component_tools(
    roles: NativeToolRoles,
    presentations: ToolPresentations,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
) -> Result<HostToolRuntime, ComponentToolError> {
    if let Some(unserved) = presentations
        .components()
        .find(|component| !roles.described().any(|(definition, _)| definition.name == *component))
    {
        return Err(ComponentToolError::NotServed(unserved.to_owned()));
    }
    let definitions = roles
        .described()
        .map(|(definition, world)| {
            let mut served = match presentations.get(&definition.name) {
                Some(presentation) => host_definition_with_presentation(definition, world, presentation)?,
                None => host_definition(definition, world)?,
            };
            if world == ToolRoleWorld::Check
                && let Some(checks) = roles.checks()
            {
                name_the_declared_checks(&mut served, &checks.catalog);
            }
            Ok(served)
        })
        .collect::<Result<Vec<_>, ComponentToolError>>()?;
    let served = ServedMutations::of(&roles);
    let executor = ComponentToolExecutor::start(roles, served, presentations.names(), clock, tracer)?;
    Ok(HostToolRuntime::from_admitted_definitions(
        definitions,
        Arc::new(executor),
    )?)
}

/// Tells the model which checks it may run: the names become the schema's
/// `enum`, and each name and purpose is listed after the role's description.
///
/// The role describes itself once, for every admission, so the checks an
/// admission declares are added here, where that admission is known.
fn name_the_declared_checks(definition: &mut HostToolDefinition, catalog: &crate::check_service::CheckCatalog) {
    let names: Vec<serde_json::Value> = catalog
        .checks()
        .iter()
        .map(|check| serde_json::Value::String(check.name.clone()))
        .collect();
    if let Some(name) = definition
        .spec
        .input_schema
        .pointer_mut("/properties/name")
        .and_then(serde_json::Value::as_object_mut)
    {
        name.insert("enum".to_owned(), serde_json::Value::Array(names));
    }
    let listed: Vec<String> = catalog
        .checks()
        .iter()
        .map(|check| format!("`{}`: {}", check.name, check.description))
        .collect();
    definition.spec.description = format!("{} Declared checks: {}", definition.spec.description, listed.join("; "));
}

/// Loads and describes tool components for a caller that runs no async runtime.
///
/// The compiled code carries no authority; admit it per session with
/// [`NativeToolRoles::from_compiled_admitted`].
///
/// # Errors
///
/// Returns why a component could not be read, was refused, or describes a tool
/// another component already provides.
pub fn compile_tool_components(paths: &[ToolComponentPath]) -> anyhow::Result<Arc<CompiledToolRoles>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    Ok(Arc::new(runtime.block_on(CompiledToolRoles::load(paths))?))
}

/// Loads and describes tool components from bytes, such as the ones a binary
/// carries, for a caller that runs no async runtime.
///
/// Each entry is a name for messages and the component's bytes. With a `cache`
/// directory, compiled code is kept there and reused while the bytes are
/// unchanged. The compiled code carries no authority, as with
/// [`compile_tool_components`].
///
/// # Errors
///
/// Returns why a component was refused or describes a tool another component
/// already provides.
pub fn compile_embedded_tool_components(
    components: &[crate::EmbeddedComponent<'_>],
    cache: Option<&Path>,
) -> anyhow::Result<Arc<CompiledToolRoles>> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    Ok(Arc::new(
        runtime.block_on(CompiledToolRoles::load_embedded(components, cache))?,
    ))
}

/// Whether a world gives its component nothing but reads of the admitted workspace.
const fn reads_only(world: ToolRoleWorld) -> bool {
    matches!(world, ToolRoleWorld::WorkspaceRead | ToolRoleWorld::Search)
}

/// The permission category a component's file change files its calls under.
///
/// A component that writes or edits files plays the role `write_file` and
/// `edit_file` play, so the `edit` rules a person wrote hold it whatever it is
/// named. A name that already files under `edit` declares nothing, which keeps
/// such a component's spec exactly what it was before categories existed.
fn declared_permission_category(name: &ToolName, file_mutation: Option<HostFileMutation>) -> Option<PermissionName> {
    match file_mutation {
        Some(HostFileMutation::Write | HostFileMutation::Edit)
            if PermissionName::for_tool(name).as_str() != EDIT_PERMISSION =>
        {
            Some(PermissionName::new(EDIT_PERMISSION))
        }
        _ => None,
    }
}

fn host_definition(
    definition: &wit::Definition,
    world: ToolRoleWorld,
) -> Result<HostToolDefinition, ComponentToolError> {
    host_definition_with(definition, world, None)
}

/// The definition of one component tool, offered as `presentation` describes
/// when it has one.
fn host_definition_with_presentation(
    definition: &wit::Definition,
    world: ToolRoleWorld,
    offered: &ToolPresentation,
) -> Result<HostToolDefinition, ComponentToolError> {
    host_definition_with(definition, world, Some(offered))
}

fn host_definition_with(
    definition: &wit::Definition,
    world: ToolRoleWorld,
    offered: Option<&ToolPresentation>,
) -> Result<HostToolDefinition, ComponentToolError> {
    let invalid = || ComponentToolError::InvalidDefinition(definition.name.clone());
    // A file change is only ever made by a mutation-world component, and a
    // mutation-world component makes only the change its definition names.
    let file_mutation = match (definition.file_mutation, world) {
        (Some(wit::FileMutation::Write), ToolRoleWorld::WorkspaceMutation) => Some(HostFileMutation::Write),
        (Some(wit::FileMutation::Edit), ToolRoleWorld::WorkspaceMutation) => Some(HostFileMutation::Edit),
        (Some(wit::FileMutation::CreateDirectory), ToolRoleWorld::WorkspaceMutation) => {
            Some(HostFileMutation::CreateDirectory)
        }
        (Some(wit::FileMutation::Remove), ToolRoleWorld::WorkspaceMutation) => Some(HostFileMutation::Remove),
        (Some(wit::FileMutation::Rename), ToolRoleWorld::WorkspaceMutation) => Some(HostFileMutation::Rename),
        (Some(wit::FileMutation::Copy), ToolRoleWorld::WorkspaceMutation) => Some(HostFileMutation::Copy),
        (None, world) if world != ToolRoleWorld::WorkspaceMutation => None,
        _ => {
            return Err(ComponentToolError::MutationUnsupported(definition.name.clone()));
        }
    };
    let risk = match definition.risk {
        wit::Risk::ReadOnly => ToolRisk::ReadOnly,
        wit::Risk::Reversible => ToolRisk::Reversible,
        wit::Risk::Irreversible => ToolRisk::Irreversible,
    };
    // What the host checked decides this, not what the role claims: a role in
    // any other world keeps requiring approval even if it says it reads only.
    let unattended = reads_only(world) && risk == ToolRisk::ReadOnly;
    let declared = execution_policy(definition.execution_policy.as_ref()).ok_or_else(invalid)?;
    let execution_policy = if unattended && declared.effect() != HostToolEffect::ReadOnly {
        HostToolExecutionPolicy::new(HostToolEffect::ReadOnly, HostToolConcurrency::Serial, declared.replay())
            .map_err(|_| invalid())?
    } else {
        declared
    };
    let mut served = HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new(definition.name.clone()).map_err(|_| invalid())?,
            description: definition.description.clone(),
            input_schema: serde_json::from_str(&definition.input_schema_json).map_err(|_| invalid())?,
            risk,
            permission_target: match definition.permission_target {
                wit::PermissionTarget::ToolName => PermissionTarget::ToolName,
                wit::PermissionTarget::PathExisting => PermissionTarget::PathExisting,
                wit::PermissionTarget::PathOptionalExisting => PermissionTarget::PathOptionalExisting,
                wit::PermissionTarget::PathCreateParent => PermissionTarget::PathCreateParent,
                wit::PermissionTarget::PathExistingParent => PermissionTarget::PathExistingParent,
                wit::PermissionTarget::CommandCwd => PermissionTarget::CommandCwd,
                wit::PermissionTarget::Url => PermissionTarget::Url,
            },
            permission_category: None,
        },
        approval_policy: match definition.approval_policy {
            wit::ApprovalPolicy::Standard => ApprovalPolicy::Standard,
            wit::ApprovalPolicy::AskOnly => ApprovalPolicy::AskOnly,
            wit::ApprovalPolicy::AutoDenyOnAsk => ApprovalPolicy::AutoDenyOnAsk,
        },
        requires_approval: !unattended,
        available: definition.available,
        provider_executed: definition.provider_executed,
        runs_in_parallel: false,
        execution_policy,
        // The registry is how the model is offered a native tool, so a
        // component-served one is advertised like the tool it stands in for.
        advertised: true,
        guidance: definition.guidance.clone(),
        presentation: presentation(&definition.presentation),
        file_mutation,
        arguments: ArgumentMapping::default(),
    };
    if let Some(offered) = offered {
        offered.present(&definition.name, &mut served);
    }
    // Read from the name the model is offered, so a component presented as
    // `write` still answers to the `edit` rules its declared change belongs to.
    served.spec.permission_category = declared_permission_category(&served.spec.name, file_mutation);
    Ok(served)
}

fn execution_policy(policy: Option<&wit::HostExecutionPolicy>) -> Option<HostToolExecutionPolicy> {
    let Some(policy) = policy else {
        return Some(HostToolExecutionPolicy::default());
    };
    let effect = match policy.effect {
        wit::HostEffect::Unknown => HostToolEffect::Unknown,
        wit::HostEffect::ReadOnly => HostToolEffect::ReadOnly,
        wit::HostEffect::Write => HostToolEffect::Write,
    };
    let replay = match policy.replay {
        wit::HostReplayPolicy::Never => HostToolReplayPolicy::Never,
        wit::HostReplayPolicy::Idempotent => HostToolReplayPolicy::Idempotent,
    };
    let concurrency = match policy.concurrency {
        None => HostToolConcurrency::host_default(effect, replay),
        Some(wit::HostConcurrency::Serial) => HostToolConcurrency::Serial,
        Some(wit::HostConcurrency::BoundedRead(capacity)) => {
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::new(usize::try_from(capacity).ok()?).ok()?)
        }
    };
    HostToolExecutionPolicy::new(effect, concurrency, replay).ok()
}

fn presentation(presentation: &wit::Presentation) -> CallPresentation {
    CallPresentation::new(match presentation.activity {
        wit::ActivityKind::Read => ToolActivityKind::Read,
        wit::ActivityKind::Listing => ToolActivityKind::List,
        wit::ActivityKind::Write => ToolActivityKind::Write,
        wit::ActivityKind::Edit => ToolActivityKind::Edit,
        wit::ActivityKind::Open => ToolActivityKind::Open,
        wit::ActivityKind::Command => ToolActivityKind::Command,
        wit::ActivityKind::Subagent => ToolActivityKind::Subagent,
        wit::ActivityKind::Ask => ToolActivityKind::Ask,
    })
    .labelled(
        presentation.action_label.clone(),
        presentation.completed_action_label.clone(),
    )
    .naming(
        match presentation.label_arg_kind {
            wit::LabelArgKind::None => LabelArgKind::None,
            wit::LabelArgKind::Name => LabelArgKind::Name,
            wit::LabelArgKind::Path => LabelArgKind::Path,
            wit::LabelArgKind::Pattern => LabelArgKind::Pattern,
            wit::LabelArgKind::Url => LabelArgKind::Url,
            wit::LabelArgKind::Command => LabelArgKind::Command,
            wit::LabelArgKind::Description => LabelArgKind::Description,
            wit::LabelArgKind::Source => LabelArgKind::Source,
            wit::LabelArgKind::ResourceName => LabelArgKind::Resource,
            wit::LabelArgKind::OldPath => LabelArgKind::OldPath,
            wit::LabelArgKind::Action => LabelArgKind::Action,
            wit::LabelArgKind::Query => LabelArgKind::Query,
            wit::LabelArgKind::Server => LabelArgKind::Server,
            wit::LabelArgKind::Selector => LabelArgKind::Selector,
            wit::LabelArgKind::SessionId => LabelArgKind::SessionId,
        },
        presentation.label_arg_default.clone(),
    )
}

struct Request {
    call: RoleCallRequest,
    context: HostToolCallContext,
    /// The sealed approval a staged change's commit is held to, or `None` for
    /// an ordinary call.
    approval: Option<Arc<ComponentMutationApproval>>,
    /// The answer, and every request the host sent out to the network for it.
    reply: oneshot::Sender<(
        Result<wit::Outcome, RoleCallError>,
        Vec<trogonai_harness_types::web::ToolNetworkCall>,
    )>,
}

/// What the loaded roles say about the file changes they make, read once
/// before the roles move to their worker.
///
/// Staging runs on the caller's thread, which never holds the roles; the
/// staging service only needs their definitions and the workspace a change
/// lands in, and neither changes for the life of the registered tools.
#[derive(Clone, Debug)]
struct ServedMutations {
    definitions: Vec<wit::Definition>,
    workspaces: Vec<(String, MutationWorkspace)>,
}

impl ServedMutations {
    fn of(roles: &NativeToolRoles) -> Self {
        let workspaces = roles
            .described()
            .filter(|(_, world)| *world == ToolRoleWorld::WorkspaceMutation)
            .filter_map(|(definition, _)| {
                roles
                    .mutation_workspace(&definition.name)
                    .ok()
                    .map(|workspace| (definition.name.clone(), workspace))
            })
            .collect();
        Self {
            definitions: roles.definitions(),
            workspaces,
        }
    }

    fn changes_files(&self, name: &str) -> bool {
        self.definitions
            .iter()
            .any(|definition| definition.name == name && stages_content(definition))
    }
}

/// Whether a definition's calls are staged as content changes before approval.
///
/// A directory creation is approved as a path and runs directly, so it is not
/// one of them.
pub(crate) fn stages_content(definition: &wit::Definition) -> bool {
    matches!(
        definition.file_mutation,
        Some(wit::FileMutation::Write | wit::FileMutation::Edit)
    )
}

impl MutationAdmission for ServedMutations {
    fn definitions(&self) -> Result<Vec<wit::Definition>, StagedMutationError> {
        Ok(self.definitions.clone())
    }

    fn requires_mutation_resource(&self, name: &str) -> bool {
        !self.definitions.iter().any(|definition| definition.name == name)
    }

    fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, StagedMutationError> {
        self.workspaces
            .iter()
            .find(|(served, _)| served == name)
            .map(|(_, workspace)| workspace.clone())
            .ok_or(StagedMutationError::Denied)
    }
}

/// Sends an approved change's commit to the worker that holds the roles.
struct WorkerRunner(mpsc::Sender<Request>);

#[async_trait(?Send)]
impl StagedMutationRunner for WorkerRunner {
    async fn run_staged(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<wit::Outcome, RoleCallError> {
        let (reply, answer) = oneshot::channel();
        self.0
            .clone()
            .send(Request {
                call: request,
                context,
                approval: Some(approval),
                reply,
            })
            .await
            .map_err(|_| RoleCallError::Failed)?;
        answer.await.map_or(Err(RoleCallError::Failed), |(outcome, _)| outcome)
    }
}

/// A staging refusal of `name`, as the agent loop shows it.
///
/// A refusal the model can correct keeps the wording a native preparation
/// gives. A target the host does not admit, such as one outside the workspace
/// the component is confined to, is a policy denial and says so in the same
/// body the permission gate writes, so the turn records it as one and the
/// model is told not to retry it unchanged. The rest say only which kind of
/// refusal it was.
fn stage_error(name: &ToolName, error: StagedMutationError) -> ToolError {
    match error {
        StagedMutationError::Refused(message) => ToolError::Failed(message),
        StagedMutationError::Denied => ToolError::Denied(
            trogonai_harness_contracts::PermissionDenied::new(
                name.clone(),
                trogonai_harness_contracts::permission::DenialReason::PolicyDenied,
            )
            .to_json(),
        ),
        StagedMutationError::Cancelled => ToolError::Cancelled,
        error => ToolError::Failed(format!("file change not staged: {error}")),
    }
}

/// Runs admitted calls against loaded roles on a thread of its own.
///
/// The roles' services wait on tokio's timer and sockets, and the callers of
/// a registry name no runtime. The executor keeps one current-thread runtime
/// on its worker, so nothing above it has to bring one.
struct ComponentToolExecutor {
    requests: mpsc::Sender<Request>,
    clock: Arc<dyn Clock>,
    served: ServedMutations,
    /// Which component a call to a presented tool runs, and how to speak of
    /// what it answers in the names the model was offered.
    presented: PresentedNames,
    staged: StagedMutations,
    invocations: InvocationRegistry,
    authority: CapabilityAuthority,
    tracer: Arc<Tracer>,
}

impl ComponentToolExecutor {
    fn start(
        roles: NativeToolRoles,
        served: ServedMutations,
        presented: PresentedNames,
        clock: Arc<dyn Clock>,
        tracer: Arc<Tracer>,
    ) -> Result<Self, ComponentToolError> {
        let (requests, mut incoming) = mpsc::channel::<Request>(REQUEST_BACKLOG);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(ComponentToolError::Worker)?;
        std::thread::Builder::new()
            .name("trogonai-tool-roles".to_owned())
            .spawn(move || {
                let roles = Arc::new(roles);
                let calls = tokio::task::LocalSet::new();
                // The worker ends when every sender is gone, which is when the
                // last registered tool is dropped.
                calls.block_on(&runtime, async {
                    while let Some(request) = incoming.next().await {
                        let roles = Arc::clone(&roles);
                        tokio::task::spawn_local(async move {
                            let outcome = match request.approval {
                                // A staged change sends nothing to the network.
                                Some(approval) => (
                                    roles
                                        .call_staged_mutation(request.call, request.context, approval)
                                        .await,
                                    Vec::new(),
                                ),
                                None => roles.call_reporting(request.call, request.context).await,
                            };
                            // A caller that stopped waiting was cancelled; its
                            // answer has nowhere to go.
                            let _ = request.reply.send(outcome);
                        });
                    }
                });
            })
            .map_err(ComponentToolError::Worker)?;
        // The registry's own turns are the only callers, so the authority the
        // staging service checks invocations against grants tool calls and
        // nothing else.
        let authority = CapabilityAuthority::new(ComponentProfile::Tool);
        authority
            .grant(Capability::ToolCall)
            .and_then(|_| authority.set_available(Capability::ToolCall, true))
            .map_err(|_| {
                ComponentToolError::Worker(std::io::Error::other(
                    "the tool component call authority could not be granted",
                ))
            })?;
        Ok(Self {
            requests,
            clock,
            served,
            presented,
            staged: StagedMutations::new(),
            invocations: InvocationRegistry::default(),
            authority,
            tracer,
        })
    }
}

#[async_trait(?Send)]
impl HostToolExecutor for ComponentToolExecutor {
    async fn call(
        &self,
        _call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Denied(
            "tool component call did not carry admitted turn authority".to_owned(),
        ))
    }

    async fn stage_file_mutation(&self, invocation: HostToolInvocation) -> Result<Option<RetainedMutation>, ToolError> {
        let Some(component) = self.presented.component_of(&invocation.name) else {
            return Ok(None);
        };
        if !self.served.changes_files(component) {
            return Ok(None);
        }
        // The component is staged under its own name; the call the change is
        // retained for keeps the name the model called, so the agent can tell
        // the change belongs to the call it admitted.
        let component = component.to_owned();
        let deadline_after = invocation
            .deadline
            .map(|deadline| deadline.remaining(self.clock.as_ref()));
        let staged = self
            .staged
            .stage(
                &self.served,
                &self.invocations,
                &self.authority,
                StageRequest {
                    session_id: invocation.session_id.as_str().to_owned(),
                    turn_id: invocation.turn_id.get(),
                    id: invocation.call_id.as_str().to_owned(),
                    name: component,
                    input_json: invocation.arguments_json.clone(),
                    workspace_ids: invocation.workspace_ids.clone(),
                    input_byte_length: invocation.input_bytes.get(),
                    max_result_bytes: invocation.max_result_bytes.get(),
                    deadline_after,
                },
            )
            .await
            .map_err(|error| {
                self.presented
                    .offered_error(&invocation.name, stage_error(&invocation.name, error))
            })?;
        let lease = StagedFileMutation::new(
            staged,
            StagedCall {
                call: ToolCall::local(
                    invocation.call_id.clone(),
                    invocation.name.clone(),
                    invocation.arguments_json,
                ),
                session: invocation.session_id,
                invocation: AdmittedToolInvocation {
                    turn_id: invocation.turn_id,
                    input_bytes: invocation.input_bytes,
                    max_result_bytes: invocation.max_result_bytes,
                    deadline: invocation.deadline,
                },
            },
            Rc::new(self.served.clone()),
            Rc::new(WorkerRunner(self.requests.clone())),
            self.authority.clone(),
        );
        Ok(Some(RetainedMutation(Rc::new(lease))))
    }

    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        // A component's own name is not a tool the model was offered when a
        // presentation offers it under another.
        let Some(component) = self.presented.component_of(&invocation.name) else {
            return Err(ToolError::InvalidArguments(format!(
                "no tool is offered as `{}`",
                invocation.name.as_str()
            )));
        };
        // The role that serves a file tool trusts its caller to have approved
        // the exact change; a call that reaches here was never staged, so it
        // carries no approval to hold the role to.
        if self.served.changes_files(component) {
            return Err(ToolError::Denied(
                "a file change runs only as the staged change that was approved".to_owned(),
            ));
        }
        let component = component.to_owned();
        let (reply, answer) = oneshot::channel();
        let call_id = invocation.call_id.clone();
        let tool_name = invocation.name.clone();
        // Whether a target outside the workspace was lent, never which one: a
        // trace is diagnostic, and the path is the call's to report.
        let external_target = if invocation.approved_read.is_some() {
            "lent"
        } else {
            "none"
        };
        let deadline: Option<Duration> = invocation
            .deadline
            .map(|deadline| deadline.remaining(self.clock.as_ref()));
        self.requests
            .clone()
            .send(Request {
                call: RoleCallRequest {
                    session_id: invocation.session_id.as_str().to_owned(),
                    turn_id: invocation.turn_id.get(),
                    id: invocation.call_id.as_str().to_owned(),
                    name: component,
                    input_json: invocation.arguments_json,
                    input_byte_length: invocation.input_bytes.get(),
                    approved_read: invocation.approved_read,
                    home: invocation.home,
                    read_judge: invocation.read_judge,
                },
                context: HostToolCallContext {
                    cancel: invocation.cancel,
                    deadline,
                    max_result_bytes: invocation.max_result_bytes.get(),
                },
                approval: None,
                reply,
            })
            .await
            .map_err(|_| ToolError::Failed("the tool component worker stopped".to_owned()))?;
        let answered = match answer.await {
            Ok((Ok(outcome), sent)) => Ok(tool_outcome(outcome).reporting_network_calls(sent)),
            Ok((Err(error), sent)) => Err(self
                .presented
                .offered_error(&tool_name, tool_error(error).with_network_calls(sent))),
            Err(oneshot::Canceled) => Err(ToolError::Failed("the tool component worker stopped".to_owned())),
        };
        trace_event!(
            self.tracer,
            TOOL_COMPONENT_TRACE_SCOPE,
            "served",
            TraceContext::new(),
            "call_id={} tool_name={} external_target={external_target} result={}",
            call_id.as_str(),
            tool_name.as_str(),
            if answered.is_ok() { "answered" } else { "failed" }
        );
        answered
    }
}

pub(crate) fn tool_outcome(outcome: wit::Outcome) -> ToolOutcome {
    let mut result = ToolOutcome::text(outcome.content).with_images(
        outcome
            .images
            .into_iter()
            .map(|image| ToolImage {
                data: trogonai_harness_text::base64::encode(&image.data),
                mime_type: image.media_type,
            })
            .collect(),
    );
    if outcome.is_error {
        result = result.as_error();
    }
    for path in outcome.touched_paths {
        result = result.touching(PathBuf::from(path));
    }
    if let Some(coverage) = outcome.coverage {
        result = result.covering(match coverage {
            wit::ReadCoverage::Partial => ReadCoverage::Partial,
            wit::ReadCoverage::FileHashed => ReadCoverage::FileHashed,
            wit::ReadCoverage::FileShown => ReadCoverage::FileShown,
        });
    }
    // Read evidence whose digest is not a SHA-256 is dropped rather than
    // guessed at: a later edit then has nothing to be authorized against.
    if let Some(read) = outcome.read
        && let Ok(digest) = <[u8; 32]>::try_from(read.content_hash.sha256)
    {
        result = result.reading(FileRead {
            path: PathBuf::from(read.path),
            modified: read
                .modified_unix_millis
                .map(|millis| UNIX_EPOCH + Duration::from_millis(millis)),
            content_hash: ContentHash::from_bytes(digest),
        });
    }
    if let Some(usage) = outcome.observations.and_then(|observed| observed.usage) {
        result = result.reporting_usage(ToolUsage {
            input_tokens: usage.input_tokens.unwrap_or(0),
            output_tokens: usage.output_tokens.unwrap_or(0),
            web_search_requests: usage.web_search_requests,
        });
    }
    result
}

pub(crate) fn tool_error(error: RoleCallError) -> ToolError {
    match error {
        RoleCallError::Unavailable => ToolError::Unsupported("the tool component's world was not admitted".to_owned()),
        RoleCallError::InvalidRequest => ToolError::InvalidArguments("no tool component serves this tool".to_owned()),
        RoleCallError::Denied => ToolError::Denied("the host refused the call".to_owned()),
        RoleCallError::Cancelled => ToolError::Cancelled,
        RoleCallError::Deadline => ToolError::Failed("the tool component did not finish in time".to_owned()),
        RoleCallError::Failed => ToolError::Failed("the tool component failed".to_owned()),
        RoleCallError::Role(error) => match *error {
            wit::CallError::InvalidArguments(message) => ToolError::InvalidArguments(message),
            wit::CallError::Denied(message) => ToolError::Denied(message),
            wit::CallError::Unsupported(message) => ToolError::Unsupported(message),
            wit::CallError::Cancelled => ToolError::Cancelled,
            wit::CallError::Failed(message) => ToolError::Failed(message),
            wit::CallError::Reported(failure) => ToolError::Failed(failure.message),
        },
    }
}

#[cfg(test)]
mod tests;
