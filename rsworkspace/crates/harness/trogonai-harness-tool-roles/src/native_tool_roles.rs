//! Tool-role components served to a running guest as native host tools.
//!
//! A role is loaded and described once at startup. Each call then runs in a
//! fresh store: no guest memory, file handle, or authority survives from one
//! call to the next.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use trogonai_harness_contracts::permission::ApprovedReadTarget;
use trogonai_harness_host::DirectoryTree;
use trogonai_harness_tooling::search_read_judge::SearchReadJudge;
use trogonai_harness_types::ToolName;
use wasmtime::component::Component;

use crate::check_service::CheckAdmission;
use crate::desktop_service::{DesktopAdmission, DesktopGrant, DesktopRequest};
use crate::http_service::{HttpGrant, HttpLimits};
use crate::mutation_approval::{ComponentMutationApproval, MutationWorkspace};
use crate::process_service::{ProcessAdmission, ProcessGrant, ProcessRequest};
use crate::pty_service::{PtyAdmission, PtyGrant, PtyRequest};
use crate::tool_role::bindings::trogonstack::trogonai_tool::types::{CallError, Definition, FileMutation, Outcome};
use crate::tool_role::{
    ToolRoleCall, ToolRolePre, ToolRoleState, ToolRoleWorld, load_tool_component, load_tool_component_embedded,
};
use crate::workspace_files::{
    MutationKind, MutationPreview, WorkspaceFileError, WorkspaceFileLimits, WorkspaceFiles, on_blocking_pool,
    relative_components,
};
use crate::{EmbeddedComponent, HostToolCallContext, NetworkGrant, ResourceBudget, RoleLoadError, engine};

mod constants;
use constants::{DESCRIBE_TIMEOUT, EXTERNAL_TARGET_ID, MAX_DEFINITION_TEXT_BYTES, WORKSPACE_ID};

/// Path to a tool-role component artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolComponentPath(PathBuf);

/// A tool component path that names nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a tool component path must not be empty")]
pub struct EmptyToolComponentPathError;

impl ToolComponentPath {
    /// Wraps a non-empty path.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, EmptyToolComponentPathError> {
        let path = path.into();
        if path.as_os_str().is_empty() {
            return Err(EmptyToolComponentPathError);
        }
        Ok(Self(path))
    }

    /// The path as given.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

struct LoadedRole {
    name: ToolName,
    definition: Definition,
    pre: ToolRolePre,
}

/// Immutable compiled tool-role code without session authority.
///
/// Each admitted view retains this fixed set until its last shared handle drops.
/// Loading a set does not grant a workspace or any external service access.
pub struct CompiledToolRoles {
    roles: Vec<LoadedRole>,
}

impl std::fmt::Debug for CompiledToolRoles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledToolRoles")
            .field("tools", &self.roles.iter().map(|role| &role.name).collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl CompiledToolRoles {
    /// Loads, validates and describes an immutable set without session grants.
    ///
    /// Artifact paths are no longer needed after loading. Each description runs
    /// in a fresh denied store under the existing description timeout and limits.
    pub async fn load(paths: &[ToolComponentPath]) -> anyhow::Result<Self> {
        Self::load_checked(paths, |_, _| Ok(())).await
    }

    /// The tool names the compiled roles provide, in load order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.roles.iter().map(|role| &role.name)
    }

    /// Loads, validates and describes an immutable set from component bytes,
    /// such as the ones a binary carries, each named for messages.
    ///
    /// It admits exactly what [`Self::load`] admits from files. With a `cache`
    /// directory, compiled code is kept there and reused while the bytes are
    /// unchanged.
    ///
    /// A component that carries precompiled code loads from it when Wasmtime
    /// accepts it for this engine, and compiles its bytes otherwise.
    pub async fn load_embedded(components: &[EmbeddedComponent<'_>], cache: Option<&Path>) -> anyhow::Result<Self> {
        let engine = match cache {
            Some(cache) => crate::engine_with_cache(cache)?,
            None => engine()?,
        };
        // Compiling is nearly all of the cost, and each component compiles on
        // its own, so they compile side by side rather than one after another.
        let compiled: Vec<Result<Component, RoleLoadError>> = std::thread::scope(|scope| {
            let engine = &engine;
            let compiling: Vec<_> = components
                .iter()
                .map(|component| scope.spawn(move || load_tool_component_embedded(engine, component)))
                .collect();
            compiling
                .into_iter()
                .map(|compiling| {
                    compiling.join().unwrap_or_else(|_| {
                        Err(RoleLoadError::Component(anyhow::anyhow!(
                            "compiling the component panicked"
                        )))
                    })
                })
                .collect()
        });
        let mut roles: Vec<LoadedRole> = Vec::new();
        for (carried, component) in components.iter().zip(compiled) {
            let name = carried.name();
            let component = component.map_err(|error| anyhow::anyhow!("tool component {name} refused: {error}"))?;
            let pre = ToolRolePre::new(&engine, &component)
                .map_err(|error| anyhow::anyhow!("tool component {name} refused: {error:#}"))?;
            let role = describe_role(&roles, name, pre).await?;
            roles.push(role);
        }
        Ok(Self { roles })
    }

    async fn load_checked(
        paths: &[ToolComponentPath],
        before_describe: impl Fn(ToolRoleWorld, &ToolComponentPath) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let engine = engine()?;
        let mut roles: Vec<LoadedRole> = Vec::new();
        for path in paths {
            let shown = path.as_path().display();
            let component = load_tool_component(&engine, path.as_path())
                .map_err(|error| anyhow::anyhow!("tool component {shown} refused: {error}"))?;
            let pre = ToolRolePre::new(&engine, &component)
                .map_err(|error| anyhow::anyhow!("tool component {shown} refused: {error:#}"))?;
            before_describe(pre.world(), path)?;
            let role = describe_role(&roles, &shown.to_string(), pre).await?;
            roles.push(role);
        }
        Ok(Self { roles })
    }
}

/// Describes one loaded component and admits the tool it declares, refusing a
/// name `roles` already provides.
async fn describe_role(roles: &[LoadedRole], shown: &str, pre: ToolRolePre) -> anyhow::Result<LoadedRole> {
    let definition = tokio::time::timeout(DESCRIBE_TIMEOUT, pre.describe())
        .await
        .map_err(|_| anyhow::anyhow!("tool component {shown} did not describe itself"))?
        .with_context(|| format!("tool component {shown} could not be described"))?;
    let name =
        admit_definition(&definition).with_context(|| format!("tool component {shown} declares an invalid tool"))?;
    if roles.iter().any(|role| role.name == name) {
        bail!("tool component {shown} declares `{name}`, which is already provided");
    }
    Ok(LoadedRole { name, definition, pre })
}

struct ToolRoleAuthority {
    workspace: Option<PathBuf>,
    process: Option<ProcessGrant>,
    pty: Option<PtyGrant>,
    desktop: Option<DesktopGrant>,
    network: Option<NetworkGrant>,
}

impl ToolRoleAuthority {
    fn new(
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
        network: Option<&NetworkGrant>,
        pty: Option<&PtyAdmission>,
        desktop: Option<&DesktopAdmission>,
    ) -> anyhow::Result<Self> {
        let process = workspace
            .zip(process)
            .map(|(root, admission)| ProcessGrant::new(root, admission))
            .transpose()
            .context("the workspace root could not be resolved for process execution")?;
        let pty = workspace
            .zip(pty)
            .map(|(root, admission)| PtyGrant::new(root, admission))
            .transpose()
            .context("the workspace root could not be resolved for terminal sessions")?;
        let desktop = workspace
            .zip(desktop)
            .map(|(root, admission)| DesktopGrant::new(root, admission))
            .transpose()
            .context("the workspace root could not be resolved for desktop opens")?;
        Ok(Self {
            workspace: workspace.map(Path::to_path_buf),
            process,
            pty,
            desktop,
            network: network.cloned(),
        })
    }

    fn check(&self, world: ToolRoleWorld, shown: impl std::fmt::Display) -> anyhow::Result<()> {
        if self.workspace.is_none() && world.needs_workspace() {
            bail!(
                "tool component {shown} uses the workspace, but no workspace was admitted; \
                 pass --allow-workspace-files or --admit-workspace"
            );
        }
        if matches!(world, ToolRoleWorld::Process | ToolRoleWorld::Check) && self.process.is_none() {
            bail!(
                "tool component {shown} runs processes, but process execution was not \
                 admitted; pass --admit-process"
            );
        }
        if world == ToolRoleWorld::Pty && self.pty.is_none() {
            bail!(
                "tool component {shown} opens terminals, but terminal sessions were not \
                 admitted; pass --admit-pty"
            );
        }
        if world == ToolRoleWorld::Desktop && self.desktop.is_none() {
            bail!(
                "tool component {shown} opens things on the desktop, but desktop opens \
                 were not admitted; pass --admit-desktop"
            );
        }
        if world == ToolRoleWorld::Http && self.network.is_none() {
            bail!(
                "tool component {shown} uses the network, but network access was not \
                 admitted; pass --admit-network with --allow-network or --allow-network-to"
            );
        }
        Ok(())
    }
}

/// One admitted call, as the host that approved it names it.
#[derive(Clone, Debug)]
pub struct RoleCallRequest {
    /// Persisted session identity.
    pub session_id: String,
    /// Turn identity within the session.
    pub turn_id: u64,
    /// The call's identity within the turn.
    pub id: String,
    /// The tool the call names.
    pub name: String,
    /// The approved argument document.
    pub input_json: String,
    /// The most input bytes the invocation admits.
    pub input_byte_length: u64,
    /// The one path outside the workspace the core approved this call to
    /// read, with the open resource permission policy judged it through.
    ///
    /// A `workspace-read` or `search` role is lent exactly that held file or
    /// directory for the call, under its own id; no other role is lent it.
    pub approved_read: Option<ApprovedReadTarget>,
    /// The home directory the core's call carried, if any.
    ///
    /// A search role reads the user's git config under it so that files
    /// ignored globally stay out of its candidates, as they do natively. It
    /// lends no read authority.
    pub home: Option<PathBuf>,
    /// The core's live permission gate, lent for the files a search opens.
    ///
    /// A search role asks it about each file below the admitted root before
    /// reading it, so a rule that denies something inside an allowed root
    /// holds as it does natively. `None` when the core supplied no gate.
    pub read_judge: Option<SearchReadJudge>,
}

/// Why a role call produced no outcome.
#[derive(Clone, Debug)]
pub enum RoleCallError {
    /// A grant the role's world needs was not admitted.
    Unavailable,
    /// No loaded role provides the named tool.
    InvalidRequest,
    /// The host refused the call.
    Denied,
    /// The invocation was cancelled before the role finished.
    Cancelled,
    /// The invocation's deadline passed before the role finished.
    Deadline,
    /// The role trapped, or described a different tool than it was loaded as.
    Failed,
    /// The role ran and reported this failure itself.
    Role(Box<CallError>),
}

/// Shared tool-role code with independently admitted session authority and budgets.
pub struct NativeToolRoles {
    compiled: Arc<CompiledToolRoles>,
    authority: ToolRoleAuthority,
    budget: ResourceBudget,
    /// The embedding's own directory tree, when it serves the workspace itself.
    directories: Option<Arc<dyn DirectoryTree>>,
    /// The embedding's own filesystem, by path, for search.
    files: Option<Arc<dyn trogonai_harness_host::FileSystem>>,
    /// The declared checks a `check-tool` role may run, and their receipts.
    checks: Option<CheckAdmission>,
}

impl std::fmt::Debug for NativeToolRoles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeToolRoles")
            .field("tools", &self.names().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl NativeToolRoles {
    /// Admits session authority separately from retained compiled tool-role code.
    ///
    /// Required grants are checked as in [`Self::load_admitted`]. This neither
    /// reloads artifacts nor describes code again. Calls still use fresh stores.
    pub fn from_compiled_admitted(
        compiled: Arc<CompiledToolRoles>,
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
        network: Option<&NetworkGrant>,
        pty: Option<&PtyAdmission>,
        desktop: Option<&DesktopAdmission>,
    ) -> anyhow::Result<Self> {
        let authority = ToolRoleAuthority::new(workspace, process, network, pty, desktop)?;
        for role in &compiled.roles {
            authority.check(role.pre.world(), &role.name)?;
        }
        Ok(Self {
            compiled,
            authority,
            budget: ResourceBudget::default(),
            directories: None,
            files: None,
            checks: None,
        })
    }

    /// Loads, registers, and describes each component.
    ///
    /// `workspace` is the one root the host admits to roles that import
    /// `workspace-read`, `workspace-search`, or `workspace-mutate`; a component that needs it is
    /// refused when `None`.
    /// Two components may not provide the same tool name.
    pub async fn load(paths: &[ToolComponentPath], workspace: Option<&Path>) -> anyhow::Result<Self> {
        Self::load_with_process(paths, workspace, None).await
    }

    /// Like [`Self::load`], and also admits `process-tool` components to run
    /// commands in the workspace under `process`.
    ///
    /// A `process-tool` component is refused unless both a workspace and
    /// `process` are given.
    pub async fn load_with_process(
        paths: &[ToolComponentPath],
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
    ) -> anyhow::Result<Self> {
        Self::load_admitted(paths, workspace, process, None, None, None).await
    }

    /// Like [`Self::load_with_process`], and also admits `http-tool`
    /// components to send requests under `network`, `pty-tool` components
    /// to run commands on a pseudo-terminal under `pty`, and `desktop-tool`
    /// components to open approved targets through `desktop`.
    ///
    /// An `http-tool` component is refused unless `network` is given. The
    /// grant is the same policy the other `wasi:http` guests run under:
    /// HTTPS only, to the hosts it names. A `pty-tool` component is refused
    /// unless both a workspace and `pty` are given. A `desktop-tool` component
    /// is refused unless both a workspace and `desktop` are given.
    pub async fn load_admitted(
        paths: &[ToolComponentPath],
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
        network: Option<&NetworkGrant>,
        pty: Option<&PtyAdmission>,
        desktop: Option<&DesktopAdmission>,
    ) -> anyhow::Result<Self> {
        let authority = ToolRoleAuthority::new(workspace, process, network, pty, desktop)?;
        let compiled =
            CompiledToolRoles::load_checked(paths, |world, path| authority.check(world, path.as_path().display()))
                .await?;
        Ok(Self {
            compiled: Arc::new(compiled),
            authority,
            budget: ResourceBudget::default(),
            directories: None,
            files: None,
            checks: None,
        })
    }

    /// Replaces the budget each call's store runs under.
    #[must_use]
    pub fn with_budget(mut self, budget: ResourceBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Reaches the admitted workspace through the embedding's own files
    /// rather than this machine's filesystem: `directories` to open, read and
    /// change it, and `files`, the same filesystem by path, for search.
    ///
    /// An embedding that serves its own files, such as an SDK host with its
    /// own filesystem, hands them here so every component read, search and
    /// change goes through what that host grants. The workspace must then be
    /// an absolute path in that tree.
    #[must_use]
    pub fn with_host_files(
        mut self,
        directories: Arc<dyn DirectoryTree>,
        files: Arc<dyn trogonai_harness_host::FileSystem>,
    ) -> Self {
        self.directories = Some(directories);
        self.files = Some(files);
        self
    }

    /// Lets a `check-tool` role run the checks `admission` declares and keep
    /// their receipts there. Without it, such a role's calls are unavailable.
    #[must_use]
    pub fn with_checks(mut self, admission: CheckAdmission) -> Self {
        self.checks = Some(admission);
        self
    }

    /// The declared checks a `check-tool` role was admitted to run.
    #[must_use]
    pub fn checks(&self) -> Option<&CheckAdmission> {
        self.checks.as_ref()
    }

    /// Whether no tool was loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.compiled.roles.is_empty()
    }

    /// The tool names the roles provide, in load order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.compiled.roles.iter().map(|role| &role.name)
    }

    /// The definitions the roles described, exactly as the roles declared them.
    #[must_use]
    pub fn definitions(&self) -> Vec<Definition> {
        self.compiled.roles.iter().map(|role| role.definition.clone()).collect()
    }

    /// Each role's definition beside the world its component was admitted as.
    ///
    /// The world is what the host checked, by the imports the component names;
    /// the definition is only what the component says about itself.
    pub fn described(&self) -> impl Iterator<Item = (&Definition, ToolRoleWorld)> {
        self.compiled
            .roles
            .iter()
            .map(|role| (&role.definition, role.pre.world()))
    }

    /// Whether a role provides `name`.
    #[must_use]
    pub fn serves(&self, name: &str) -> bool {
        self.compiled.roles.iter().any(|role| role.name.as_str() == name)
    }

    /// The workspace a staged mutation by the role named `name` lands in.
    ///
    /// # Errors
    ///
    /// Returns [`RoleCallError::Denied`] when no mutation role has that name
    /// or no workspace was admitted.
    pub fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, RoleCallError> {
        if !self
            .compiled
            .roles
            .iter()
            .any(|role| role.name.as_str() == name && role.pre.world() == ToolRoleWorld::WorkspaceMutation)
        {
            return Err(RoleCallError::Denied);
        }
        Ok(MutationWorkspace {
            id: WORKSPACE_ID.to_owned(),
            root: self.authority.workspace.clone().ok_or(RoleCallError::Denied)?,
            directories: self
                .directories
                .clone()
                .unwrap_or_else(|| Arc::new(trogonai_harness_host_native::NativeDirectoryTree::new())),
        })
    }

    /// Runs one admitted mutation call held to `approval`.
    ///
    /// The role may commit only the staged change the approval was issued for.
    ///
    /// # Errors
    ///
    /// As [`Self::call`], and [`RoleCallError::Denied`] when the named role is
    /// not an admitted mutation role.
    pub async fn call_staged_mutation(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError> {
        self.mutation_workspace(&request.name)?;
        self.call_with_approval(request, context, Some(approval)).await
    }

    /// Runs one admitted call in a fresh store.
    ///
    /// The role sees only the admitted workspace, under a host-chosen id; ids
    /// the guest put in the request are not trusted. The invocation's
    /// cancellation is the role's cancellation, and its deadline bounds the
    /// call.
    ///
    /// # Errors
    ///
    /// Returns why the call produced no outcome: a host refusal, or the
    /// failure the role itself reported.
    pub async fn call(&self, request: RoleCallRequest, context: HostToolCallContext) -> Result<Outcome, RoleCallError> {
        self.call_with_approval(request, context, None).await
    }

    /// Runs one admitted call as [`Self::call`] does, and says which requests
    /// the host sent out to the network for it, whether or not it succeeded.
    pub async fn call_reporting(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
    ) -> (
        Result<Outcome, RoleCallError>,
        Vec<trogonai_harness_types::web::ToolNetworkCall>,
    ) {
        let sent = crate::http_service::SentRequests::default();
        let outcome = self
            .call_recording(request, context, None, Some(Arc::clone(&sent)))
            .await;
        let sent = sent.lock().map(|mut sent| std::mem::take(&mut *sent));
        (outcome, sent.unwrap_or_default())
    }

    async fn call_with_approval(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Option<Arc<ComponentMutationApproval>>,
    ) -> Result<Outcome, RoleCallError> {
        self.call_recording(request, context, approval, None).await
    }

    async fn call_recording(
        &self,
        mut request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Option<Arc<ComponentMutationApproval>>,
        sent: Option<crate::http_service::SentRequests>,
    ) -> Result<Outcome, RoleCallError> {
        let role = self
            .compiled
            .roles
            .iter()
            .find(|role| role.name.as_str() == request.name)
            .ok_or(RoleCallError::InvalidRequest)?;
        let world = role.pre.world();
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default())
            .with_budget(self.budget)
            .with_cancellation(context.cancel.clone())
            .with_mutation_policy(approved_path_policy(
                &request.input_json,
                self.authority.workspace.as_deref(),
                ApprovedEntry::of(&role.definition),
            ));
        if let (Some(directories), Some(files)) = (&self.directories, &self.files) {
            state.files.set_host_files(Arc::clone(directories), Arc::clone(files));
        }
        if let Some(approval) = approval {
            state.files.set_component_mutation_approval(approval);
        }
        if world == ToolRoleWorld::Process {
            let grant = self.authority.process.clone().ok_or(RoleCallError::Unavailable)?;
            state = state.with_process_policy(grant, approved_command_policy(&request.input_json));
        }
        if world == ToolRoleWorld::Check {
            let grant = self.authority.process.clone().ok_or(RoleCallError::Unavailable)?;
            let admission = self.checks.clone().ok_or(RoleCallError::Unavailable)?;
            state = state.with_check_policy(grant, admission);
        }
        if world == ToolRoleWorld::Pty {
            let grant = self.authority.pty.clone().ok_or(RoleCallError::Unavailable)?;
            state = state.with_pty_policy(grant, approved_terminal_policy(&request.input_json));
        }
        if world == ToolRoleWorld::Desktop {
            let grant = self.authority.desktop.clone().ok_or(RoleCallError::Unavailable)?;
            state = state.with_desktop_policy(grant, approved_target_policy(&request.input_json));
        }
        if world == ToolRoleWorld::Http {
            let grant = self.authority.network.clone().ok_or(RoleCallError::Unavailable)?;
            state = state.with_http_policy(HttpGrant::new(grant), HttpLimits::default());
            if let Some(sent) = sent {
                state.http.set_sent(sent);
            }
        }
        // Admission opens the root and checks a lent target's identity
        // through the host tree, which may block the thread it runs on. This
        // worker serves every call in flight on one thread, so admission runs
        // on the blocking pool and the state comes back with its grants.
        //
        // If this call is dropped meanwhile, the state is dropped on the pool
        // thread, which is fine: `spawn_blocking` makes it `Send`, so it holds
        // no thread-bound handle; no wasmtime store exists until
        // `describe_and_call`; and its services' `Drop`s (process kill,
        // terminal close, invocation cancel) are synchronous and thread-free.
        let workspace = self.authority.workspace.clone();
        let approved_read = request.approved_read.take();
        let (mut state, admitted) = on_blocking_pool(move || {
            let admitted = admit_call(&mut state.files, workspace.as_deref(), approved_read.as_ref(), world);
            (state, admitted)
        })
        .await
        .ok_or(RoleCallError::Unavailable)?;
        let workspaces = admitted?;
        if world == ToolRoleWorld::Search {
            state.files.set_search_home(request.home.clone());
            state.files.set_search_judge(request.read_judge.clone());
        }
        let name = request.name.clone();
        let call = ToolRoleCall {
            session: request.session_id,
            turn: request.turn_id,
            call: request.id,
            workspaces,
            max_input_bytes: request.input_byte_length,
            max_result_bytes: context.max_result_bytes,
            deadline_after: context.deadline,
            name: request.name,
            input_json: request.input_json,
        };
        let started = tokio::time::Instant::now();
        let run = role.pre.describe_and_call(state, call);
        let run = match context.deadline {
            Some(deadline) => tokio::time::timeout(deadline, run)
                .await
                .map_err(|_| RoleCallError::Deadline)?,
            None => run.await,
        }
        .map_err(|_| {
            if context.cancel.is_cancelled() {
                RoleCallError::Cancelled
            } else if context.deadline.is_some_and(|deadline| started.elapsed() >= deadline) {
                // The call's own pool wait shares this deadline and can end on
                // the same tick, before the timeout above is checked.
                RoleCallError::Deadline
            } else {
                RoleCallError::Failed
            }
        })?;
        if run.definition.name != name {
            return Err(RoleCallError::Failed);
        }
        run.outcome.map_err(|error| RoleCallError::Role(Box::new(error)))
    }
}

/// Admits the workspace root and any read target lent to a call into `files`,
/// answering the ids the guest may name.
fn admit_call(
    files: &mut WorkspaceFiles,
    workspace: Option<&Path>,
    approved_read: Option<&ApprovedReadTarget>,
    world: ToolRoleWorld,
) -> Result<Vec<String>, RoleCallError> {
    let mut workspaces = match workspace {
        Some(root) => {
            files.admit(WORKSPACE_ID, root).map_err(|error| match error {
                // A call cancelled while its root was opening was
                // stopped, not refused: it answers as cancelled.
                WorkspaceFileError::Cancelled => RoleCallError::Cancelled,
                _ => RoleCallError::Unavailable,
            })?;
            vec![WORKSPACE_ID.to_owned()]
        }
        None => Vec::new(),
    };
    // Only a read or search role is lent an approved external target, and
    // only the one object the core judged: it is read through the
    // resource the core held, never by opening its path again. A read
    // role reaches that file or that one directory level; a search role
    // searches that file, or that directory and what lies below it.
    if let Some(approved) = approved_read
        && workspace.is_some()
    {
        let admitted = match world {
            ToolRoleWorld::WorkspaceRead => Some(files.admit_target(EXTERNAL_TARGET_ID, approved)),
            ToolRoleWorld::Search => Some(files.admit_search_target(EXTERNAL_TARGET_ID, approved)),
            _ => None,
        };
        if let Some(admitted) = admitted {
            admitted.map_err(|_| RoleCallError::Denied)?;
            workspaces.push(EXTERNAL_TARGET_ID.to_owned());
        }
    }
    Ok(workspaces)
}

/// Policy for a process: only the shell command the approved call names.
///
/// The core approved this call for one command string, so the role may run
/// `sh -c` over exactly that string in the workspace root, with no extra
/// environment and no input. Any other program, arguments, directory, or
/// variable is refused. The shell is not a login shell, so profile files that
/// export credentials are never read.
fn approved_command_policy(input_json: &str) -> impl Fn(&ProcessRequest) -> bool + use<> {
    let approved = serde_json::from_str::<serde_json::Value>(input_json)
        .ok()
        .and_then(|value| value.get("command")?.as_str().map(str::to_owned))
        .filter(|command| !command.is_empty());
    move |request| {
        approved.as_ref().is_some_and(|command| {
            request.program == "sh"
                && request.args == ["-c", command.as_str()]
                && request.cwd.is_none()
                && request.env.is_empty()
                && !request.has_input
        })
    }
}

/// Policy for a terminal: only the shell command the approved call names.
///
/// The core approved this call for one command string and optional input, so
/// the role may open `sh -c` over exactly that string in the workspace root,
/// with no extra environment, no bootstrap, and only the approved input.
fn approved_terminal_policy(input_json: &str) -> impl Fn(&PtyRequest) -> bool + use<> {
    let value = serde_json::from_str::<serde_json::Value>(input_json).ok();
    let approved = value
        .as_ref()
        .and_then(|value| value.get("command")?.as_str().map(str::to_owned))
        .filter(|command| !command.is_empty());
    let input = value
        .as_ref()
        .and_then(|value| value.get("input")?.as_str().map(|text| text.as_bytes().to_vec()))
        .filter(|input| !input.is_empty());
    move |request| {
        approved.as_ref().is_some_and(|command| {
            request.program == "sh"
                && request.args == ["-c", command.as_str()]
                && request.cwd.is_none()
                && request.env.is_empty()
                && !request.has_bootstrap
                && request.input == input
        })
    }
}

/// Policy for a desktop open: only the target the approved call names.
///
/// The core approved this call for one `path` string, so the role may ask to
/// open exactly that string. The host still resolves it and refuses schemes
/// other than `http` and `https`.
fn approved_target_policy(input_json: &str) -> impl Fn(&DesktopRequest) -> bool + use<> {
    let approved = serde_json::from_str::<serde_json::Value>(input_json)
        .ok()
        .and_then(|value| value.get("path")?.as_str().map(str::to_owned))
        .filter(|path| !path.is_empty());
    move |request| approved.as_ref().is_some_and(|target| *target == request.target)
}

/// What the approved call names, as the role's definition declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApprovedEntry {
    /// A file the role creates or replaces, at `path`.
    File,
    /// A directory the role brings into existence, at `path`.
    Directory,
    /// A file or empty directory the role removes, at `path`.
    Removal,
    /// An entry the role moves from `old_path` to `new_path`.
    Move,
    /// A file the role copies from `source` to `destination`.
    Copy,
}

impl ApprovedEntry {
    fn of(definition: &Definition) -> Self {
        match definition.file_mutation {
            Some(FileMutation::CreateDirectory) => Self::Directory,
            Some(FileMutation::Remove) => Self::Removal,
            Some(FileMutation::Rename) => Self::Move,
            Some(FileMutation::Copy) => Self::Copy,
            Some(FileMutation::Write | FileMutation::Edit) | None => Self::File,
        }
    }

    /// The arguments that name the approved paths, in the order a staged
    /// change lists them: the source first, then the destination.
    const fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::File | Self::Directory | Self::Removal => &["path"],
            Self::Move => &["old_path", "new_path"],
            Self::Copy => &["source", "destination"],
        }
    }
}

/// Policy for staged changes: only what the approved call names.
///
/// The core approved this call for the paths its arguments name, so a role may
/// make exactly the change its definition declares to exactly those paths, and
/// create the missing parents of the last one, and nothing else:
///
/// - a file role creates or replaces the file at `path`;
/// - a directory role may instead create `path` itself as a directory;
/// - a removal role removes `path` and creates nothing;
/// - a move or copy role moves or copies from its source to its destination,
///   in that order.
///
/// Any other change kind, any other path, and a truncated preview are refused.
fn approved_path_policy(
    input_json: &str,
    root: Option<&Path>,
    entry: ApprovedEntry,
) -> impl Fn(&MutationPreview) -> bool + use<> {
    // The approved call may name a path absolutely inside the root; the staged
    // change names it relative to the workspace, as the adapter does.
    let input = serde_json::from_str::<serde_json::Value>(input_json).ok();
    let approved: Option<Vec<Vec<String>>> = entry
        .arguments()
        .iter()
        .map(|argument| {
            let path = input.as_ref()?.get(*argument)?.as_str()?;
            crate::workspace_files::rooted_components(root, path)
                .ok()
                .filter(|components| !components.is_empty())
        })
        .collect();
    move |preview| {
        let Some(approved) = &approved else {
            return false;
        };
        let Some(destination) = approved.last() else {
            return false;
        };
        if preview.truncated {
            return false;
        }
        let in_workspace = |(workspace, _): &(String, String)| workspace == WORKSPACE_ID;
        if !preview.affected.iter().all(in_workspace) {
            return false;
        }
        let is =
            |path: &str, approved: &[String]| relative_components(path).is_ok_and(|components| components == approved);
        let is_parent_of = |path: &str, approved: &[String]| {
            relative_components(path)
                .is_ok_and(|components| components.len() < approved.len() && approved.starts_with(&components))
        };
        let names_exactly_the_approved_paths = || {
            preview.affected.len() == approved.len()
                && preview
                    .affected
                    .iter()
                    .zip(approved)
                    .all(|((_, path), approved)| is(path, approved))
        };
        match (preview.kind, entry) {
            (MutationKind::Create | MutationKind::Replace, ApprovedEntry::File)
            | (MutationKind::Remove, ApprovedEntry::Removal)
            | (MutationKind::Rename, ApprovedEntry::Move)
            | (MutationKind::Copy, ApprovedEntry::Copy) => names_exactly_the_approved_paths(),
            (MutationKind::CreateDirectory, entry) if entry != ApprovedEntry::Removal => {
                preview.affected.len() == 1
                    && preview.affected.iter().all(|(_, path)| {
                        is_parent_of(path, destination) || (entry == ApprovedEntry::Directory && is(path, destination))
                    })
            }
            (
                MutationKind::Create
                | MutationKind::Replace
                | MutationKind::CreateDirectory
                | MutationKind::Remove
                | MutationKind::Rename
                | MutationKind::Copy,
                _,
            ) => false,
        }
    }
}

fn admit_definition(definition: &Definition) -> anyhow::Result<ToolName> {
    let name = ToolName::new(definition.name.clone())?;
    if definition.provider_executed {
        bail!("`{name}` is provider-executed; a host tool component cannot be");
    }
    if definition.description.len() > MAX_DEFINITION_TEXT_BYTES
        || definition.input_schema_json.len() > MAX_DEFINITION_TEXT_BYTES
    {
        bail!("`{name}` exceeds the description or schema size limit");
    }
    Ok(name)
}

#[cfg(test)]
mod tests;
