//! Production loader and call path for the active tool-role worlds.
//!
//! A role component targets one world, which the loader reads off the imports
//! it declares: `pure-tool`, `workspace-read-tool`, `search-tool`,
//! `workspace-mutation-tool`, `process-tool`, `check-tool`, `pty-tool`, `http-tool`, or `desktop-tool`. Only the imports that world declares are linked.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};

use trogonai_harness_host::CancelToken;
use wasmtime::component::{Component, HasSelf, InstancePre, Linker, Resource, ResourceTable};
use wasmtime::{Engine, Store, StoreLimits, UpdateDeadline};
use wasmtime_wasi::clocks::{WasiClocksCtx, WasiClocksCtxView, WasiClocksView};
use wasmtime_wasi::random::{WasiRandomCtx, WasiRandomView};
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

use crate::check_service::{self, CheckAdmission, CheckService, bindings::CheckTool};
use crate::desktop_service::{self, DesktopGrant, DesktopRequest, DesktopService, bindings::DesktopTool};
use crate::http_service::{HostResolver, HttpGrant, HttpLimits, HttpService, bindings::HttpTool};

use crate::invocation::{InvocationError, InvocationInput};
use crate::invocation_adapter::InvocationAdapter;
use crate::process_service::{self, ProcessGrant, ProcessRequest, ProcessService, bindings::ProcessTool};
use crate::pty_service::{self, PtyGrant, PtyRequest, PtyService, bindings::PtyTool};
use crate::workspace_files::{
    MutationPreview, WorkspaceFileLimits, WorkspaceFiles, add_mutation_to_linker, add_read_to_linker,
    add_search_to_linker,
};
use crate::workspace_search::bindings::SearchTool;
use crate::{
    Capability, ComponentProfile, ComponentRole, ContractPackage, ContractVersion, EpochHold, INTERRUPTED,
    Interruption, ResourceBudget, RoleLoadError, engine, load_component, validate_role_registration,
};

/// Generated bindings for the active workspace-read tool world.
#[allow(missing_docs)]
pub mod bindings;

/// Generated bindings for the active workspace-mutation tool world.
#[allow(missing_docs)]
pub mod mutation_bindings;

use bindings::trogonstack::trogonai_tool::types::{CallError, CallRequest, Definition, Outcome};

use crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context::{
    Invocation as InvocationResource, ToolAuthority as AuthorityResource,
};

mod constants;
pub use constants::{
    CHECK_RECEIPTS_IMPORT, HTTP_IMPORT, PROCESS_IMPORT, PTY_IMPORT, URL_OPENER_IMPORT, WORKSPACE_MUTATE_IMPORT,
    WORKSPACE_READ_IMPORT, WORKSPACE_SEARCH_IMPORT,
};
use constants::{EXECUTION_VALUES_IMPORT, HTTP_SUPPORT_IMPORTS, INVOCATION_IMPORT_PREFIX, TOOL_TYPES_IMPORT};

/// The tool-role world a component targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolRoleWorld {
    /// `pure-tool`: no workspace import.
    Pure,
    /// `workspace-read-tool`: reads admitted files by handle.
    WorkspaceRead,
    /// `search-tool`: greps and globs the admitted workspace.
    Search,
    /// `workspace-mutation-tool`: reads, then stages changes the host commits.
    WorkspaceMutation,
    /// `process-tool`: runs host-authorized commands in the admitted workspace.
    Process,
    /// `check-tool`: runs declared checks, reusing a receipt whose inputs are unchanged.
    Check,
    /// `pty-tool`: runs host-authorized commands on a pseudo-terminal in the admitted workspace.
    Pty,
    /// `http-tool`: fetches over the network the host grants.
    Http,
    /// `desktop-tool`: opens a URL or path the host has approved.
    Desktop,
}

impl ToolRoleWorld {
    /// Whether the world needs an admitted workspace to do anything.
    #[must_use]
    pub const fn needs_workspace(self) -> bool {
        matches!(
            self,
            Self::WorkspaceRead
                | Self::Search
                | Self::WorkspaceMutation
                | Self::Process
                | Self::Check
                | Self::Pty
                | Self::Desktop
        )
    }
}

/// A component whose imports match no supported tool-role world.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UnsupportedToolWorldError {
    /// An import that no supported world declares.
    #[error("imports `{0}`, which no supported tool-role world declares")]
    Import(String),
    /// Imports from more than one workspace world.
    #[error("imports more than one workspace world, which no tool-role world combines")]
    Combined,
    /// `workspace-mutate` without the `workspace-read` its world pairs it with.
    #[error("imports workspace-mutate without workspace-read, which no tool-role world declares")]
    MutationWithoutRead,
    /// Execution values without the `process` or `pty` import they serve.
    #[error("imports execution-values without process or pty, which no tool-role world declares")]
    ValuesWithoutService,
    /// Check receipts without the reads and process the `check-tool` world pairs them with.
    #[error("imports check-receipts without workspace-read and process, which no tool-role world declares")]
    ReceiptsWithoutCheck,
    /// Clock or random imports without the `wasi:http` client they serve.
    #[error("imports wasi clocks or random without wasi:http, which no tool-role world declares")]
    ClocksWithoutHttp,
}

/// The name [`UnsupportedToolWorldError`] had before every error type ended in `Error`.
pub type UnsupportedToolWorld = UnsupportedToolWorldError;

/// Reads the world a component targets from the imports it declares.
pub fn tool_role_world(engine: &Engine, component: &Component) -> Result<ToolRoleWorld, UnsupportedToolWorldError> {
    let mut reads = false;
    let mut searches = false;
    let mut mutates = false;
    let mut executes = false;
    let mut terminals = false;
    let mut valued = false;
    let mut fetches = false;
    let mut desktops = false;
    let mut clocked = false;
    let mut checks = false;
    for (name, _) in component.component_type().imports(engine) {
        if name.starts_with(WORKSPACE_READ_IMPORT) {
            reads = true;
        } else if name.starts_with(WORKSPACE_MUTATE_IMPORT) {
            mutates = true;
        } else if name.starts_with(WORKSPACE_SEARCH_IMPORT) {
            searches = true;
        } else if name.starts_with(PROCESS_IMPORT) {
            executes = true;
        } else if name.starts_with(PTY_IMPORT) {
            terminals = true;
        } else if name.starts_with(EXECUTION_VALUES_IMPORT) {
            valued = true;
        } else if name.starts_with(CHECK_RECEIPTS_IMPORT) {
            checks = true;
        } else if name.starts_with(URL_OPENER_IMPORT) {
            desktops = true;
        } else if name.starts_with(HTTP_IMPORT) {
            fetches = true;
        } else if HTTP_SUPPORT_IMPORTS.iter().any(|prefix| name.starts_with(prefix)) {
            clocked = true;
        } else if !(name.starts_with(TOOL_TYPES_IMPORT) || name.starts_with(INVOCATION_IMPORT_PREFIX)) {
            return Err(UnsupportedToolWorldError::Import(name.to_owned()));
        }
    }
    if clocked && !fetches {
        return Err(UnsupportedToolWorldError::ClocksWithoutHttp);
    }
    if valued && !(executes || terminals) {
        return Err(UnsupportedToolWorldError::ValuesWithoutService);
    }
    if checks {
        // The one world that reads and executes: only with declared checks.
        return if reads && executes && !(mutates || searches || terminals || fetches || desktops) {
            Ok(ToolRoleWorld::Check)
        } else {
            Err(UnsupportedToolWorldError::ReceiptsWithoutCheck)
        };
    }
    match (reads, mutates, searches, executes, terminals, fetches, desktops) {
        (false, false, false, false, false, false, false) => Ok(ToolRoleWorld::Pure),
        (true, false, false, false, false, false, false) => Ok(ToolRoleWorld::WorkspaceRead),
        (false, false, true, false, false, false, false) => Ok(ToolRoleWorld::Search),
        (true, true, false, false, false, false, false) => Ok(ToolRoleWorld::WorkspaceMutation),
        (false, false, false, true, false, false, false) => Ok(ToolRoleWorld::Process),
        (false, false, false, false, true, false, false) => Ok(ToolRoleWorld::Pty),
        (false, false, false, false, false, true, false) => Ok(ToolRoleWorld::Http),
        (false, false, false, false, false, false, true) => Ok(ToolRoleWorld::Desktop),
        (false, true, false, false, false, false, false) => Err(UnsupportedToolWorldError::MutationWithoutRead),
        _ => Err(UnsupportedToolWorldError::Combined),
    }
}

enum RoleGuest {
    Read(bindings::WorkspaceReadTool),
    Search(SearchTool),
    Mutation(mutation_bindings::WorkspaceMutationTool),
    Process(ProcessTool),
    Check(CheckTool),
    Pty(PtyTool),
    Http(HttpTool),
    Desktop(DesktopTool),
}

impl RoleGuest {
    fn instantiate(
        world: ToolRoleWorld,
        store: &mut Store<ToolRoleState>,
        instance: &wasmtime::component::Instance,
    ) -> anyhow::Result<Self> {
        Ok(match world {
            ToolRoleWorld::Pure | ToolRoleWorld::WorkspaceRead => {
                Self::Read(bindings::WorkspaceReadTool::new(store, instance)?)
            }
            ToolRoleWorld::Search => Self::Search(SearchTool::new(store, instance)?),
            ToolRoleWorld::WorkspaceMutation => {
                Self::Mutation(mutation_bindings::WorkspaceMutationTool::new(store, instance)?)
            }
            ToolRoleWorld::Process => Self::Process(ProcessTool::new(store, instance)?),
            ToolRoleWorld::Check => Self::Check(CheckTool::new(store, instance)?),
            ToolRoleWorld::Pty => Self::Pty(PtyTool::new(store, instance)?),
            ToolRoleWorld::Http => Self::Http(HttpTool::new(store, instance)?),
            ToolRoleWorld::Desktop => Self::Desktop(DesktopTool::new(store, instance)?),
        })
    }
}

type InvocationData = HasSelf<InvocationAdapter>;

/// Host store for one tool-role instance.
pub struct ToolRoleState {
    /// Admitted workspace roots the guest may open by opaque id.
    pub files: WorkspaceFiles,
    /// Host-minted invocation and tool-authority resources.
    pub invocation: InvocationAdapter,
    /// Host-owned children the guest may start, refused unless granted.
    pub processes: ProcessService,
    /// Declared checks and their receipts, none unless granted.
    pub checks: CheckService,
    /// Host-owned pseudo-terminal sessions the guest may open, refused unless granted.
    pub terminals: PtyService,
    /// Host policy for the guest's `wasi:http` client, refused unless granted.
    pub http: HttpService,
    /// Host policy for the guest's desktop opens, refused unless granted.
    pub desktop: DesktopService,
    http_ctx: WasiHttpCtx,
    clocks: WasiClocksCtx,
    random: WasiRandomCtx,
    table: ResourceTable,
    limits: StoreLimits,
    interruption: Interruption,
    cancellation: CancelToken,
}

impl ToolRoleState {
    /// Builds a tool-role store with an empty workspace admission set.
    ///
    /// Staged changes are denied until a policy is set with
    /// [`ToolRoleState::with_mutation_policy`].
    #[must_use]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            fallible_new,
            reason = "the tool profile declares tool-call and the grant was made on the line above, so neither expectation can fail for any caller"
        )
    )]
    pub fn new(limits: WorkspaceFileLimits) -> Self {
        let mut invocation = InvocationAdapter::new(ComponentProfile::Tool);
        invocation
            .authority()
            .grant(Capability::ToolCall)
            .expect("tool-call is declared for the tool profile");
        invocation
            .authority()
            .set_available(Capability::ToolCall, true)
            .expect("tool-call is granted");
        let cancellation = CancelToken::new();
        invocation.set_cancellation(cancellation.clone());
        let mut files = WorkspaceFiles::new(limits, |_| false);
        files.set_mutation_cancellation(cancellation.clone());
        Self {
            files,
            invocation,
            processes: ProcessService::denied(),
            checks: CheckService::denied(),
            terminals: PtyService::denied(),
            http: HttpService::denied(),
            desktop: DesktopService::denied(),
            http_ctx: WasiHttpCtx::new(),
            clocks: WasiClocksCtx::default(),
            random: WasiRandomCtx::default(),
            table: ResourceTable::new(),
            limits: ResourceBudget::default().store_limits(),
            interruption: Interruption::default(),
            cancellation,
        }
    }

    /// Replaces the default budget the guest runs under.
    #[must_use]
    pub fn with_budget(mut self, budget: ResourceBudget) -> Self {
        self.limits = budget.store_limits();
        self
    }

    /// Sets the policy that settles whether a staged change may commit.
    ///
    /// The guest cannot assert approval: `authorize` consults this policy with
    /// the immutable preview the host captured at staging.
    #[must_use]
    pub fn with_mutation_policy(mut self, policy: impl Fn(&MutationPreview) -> bool + Send + Sync + 'static) -> Self {
        self.files.set_authorizer(policy);
        self
    }

    /// Grants the guest processes under `grant`, each gated by `authorize`.
    ///
    /// The guest cannot assert approval: `authorize` consults the host's
    /// policy with the request the guest made, before anything spawns.
    #[must_use]
    pub fn with_process_policy(
        mut self,
        grant: ProcessGrant,
        authorize: impl Fn(&ProcessRequest) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.processes = ProcessService::admitted(grant)
            .with_authorizer(authorize)
            .with_cancellation(self.cancellation.clone());
        self
    }

    /// Lets the guest write exactly `input` to a child it starts, the input the
    /// core approved for this call. Anything else the guest writes is denied.
    #[must_use]
    pub fn with_process_input(mut self, input: Vec<u8>) -> Self {
        self.processes = std::mem::replace(&mut self.processes, ProcessService::denied()).with_approved_input(input);
        self
    }

    /// Grants the guest the declared checks in `admission`, and processes under
    /// `grant` limited to exactly those checks' commands.
    #[must_use]
    pub fn with_check_policy(mut self, grant: ProcessGrant, admission: CheckAdmission) -> Self {
        let policy = check_service::declared_command_policy(std::sync::Arc::clone(&admission.catalog));
        self = self.with_process_policy(grant, policy);
        self.checks = CheckService::admitted(admission);
        self
    }

    /// Grants the guest PTY sessions under `grant`, each gated by `authorize`.
    ///
    /// The guest cannot assert approval: `authorize` consults the host's
    /// policy with the request the guest made, before anything spawns. Under
    /// a grant the guest may write input only when it opens the session.
    #[must_use]
    pub fn with_pty_policy(
        mut self,
        grant: PtyGrant,
        authorize: impl Fn(&PtyRequest) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.terminals = PtyService::admitted(grant)
            .with_authorizer(authorize)
            .with_cancellation(self.cancellation.clone());
        self
    }

    /// Grants the guest desktop opens under `grant`, each gated by `authorize`.
    ///
    /// The guest cannot assert approval: `authorize` consults the host's
    /// policy with the exact target the guest passed, before anything opens.
    #[must_use]
    pub fn with_desktop_policy(
        mut self,
        grant: DesktopGrant,
        authorize: impl Fn(&DesktopRequest) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.desktop = DesktopService::admitted(grant)
            .with_authorizer(authorize)
            .with_cancellation(self.cancellation.clone());
        self
    }

    /// Grants the guest HTTP requests under `grant`, bounded by `limits`.
    ///
    /// Everything the guest sends is checked by the host against the grant;
    /// the guest cannot widen it.
    #[must_use]
    pub fn with_http_policy(mut self, grant: HttpGrant, limits: HttpLimits) -> Self {
        self.http = HttpService::admitted(grant)
            .with_limits(limits)
            .with_cancellation(self.cancellation.clone());
        self
    }

    /// Resolves names for the guest's HTTP requests through `resolver`.
    ///
    /// Call after [`Self::with_http_policy`], which installs a fresh service.
    #[must_use]
    pub fn with_http_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.http.set_resolver(resolver);
        self
    }

    /// The handle that traps the guest this state will run.
    ///
    /// Take it before the state moves into [`describe_and_call`]; every
    /// clone points at the same request.
    #[must_use]
    pub fn interruption(&self) -> Interruption {
        self.interruption.clone()
    }

    /// Makes `cancellation` the token that cancels the call this state runs,
    /// so a host-minted invocation and the guest observe the same request.
    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancelToken) -> Self {
        self.invocation.set_cancellation(cancellation.clone());
        self.files.set_mutation_cancellation(cancellation.clone());
        self.processes.set_cancellation(cancellation.clone());
        self.terminals.set_cancellation(cancellation.clone());
        self.http.set_cancellation(cancellation.clone());
        self.desktop.set_cancellation(cancellation.clone());
        self.cancellation = cancellation;
        self
    }

    /// The handle that cancels the call this state will run.
    ///
    /// The guest observes it through `invocation.cancelled()` and is expected
    /// to answer `CallError::Cancelled`. Take it before the state moves.
    #[must_use]
    pub fn cancellation(&self) -> CancelToken {
        self.cancellation.clone()
    }
}

/// Loads a tool-role component after package activation checks.
pub fn load_tool_component(engine: &Engine, path: impl AsRef<Path>) -> Result<Component, RoleLoadError> {
    validate_role_registration(ComponentRole::Tool, ContractPackage::Tool, ContractVersion::V0_1_0)
        .map_err(RoleLoadError::Registration)?;
    // A tool world is classified by its imports when it is admitted, so there
    // is no further world shape to validate here.
    load_component(engine, path).map_err(RoleLoadError::Component)
}

/// Loads a tool-role component from `bytes`, named `name` in messages, after
/// the same package activation checks as [`load_tool_component`].
pub fn load_tool_component_bytes(engine: &Engine, name: &str, bytes: &[u8]) -> Result<Component, RoleLoadError> {
    validate_role_registration(ComponentRole::Tool, ContractPackage::Tool, ContractVersion::V0_1_0)
        .map_err(RoleLoadError::Registration)?;
    crate::load_component_bytes(engine, name, bytes).map_err(RoleLoadError::Component)
}

/// Links invocation-context and the imports `world` declares for a tool-role
/// store. A world's workspace imports are the only ones the guest can reach.
pub fn tool_role_linker(engine: &Engine, world: ToolRoleWorld) -> anyhow::Result<Linker<ToolRoleState>> {
    let mut linker = Linker::new(engine);
    crate::invocation_adapter::bindings::trogonstack::trogonai_invocation::invocation_context::add_to_linker::<
        ToolRoleState,
        InvocationData,
    >(&mut linker, |state| &mut state.invocation)?;
    match world {
        ToolRoleWorld::Pure => {}
        ToolRoleWorld::WorkspaceRead => {
            add_read_to_linker(&mut linker, |state| &mut state.files)?;
        }
        ToolRoleWorld::Search => {
            add_search_to_linker(&mut linker, |state| &mut state.files)?;
        }
        ToolRoleWorld::WorkspaceMutation => {
            add_mutation_to_linker(&mut linker, |state| &mut state.files)?;
        }
        ToolRoleWorld::Process => {
            process_service::add_to_linker(&mut linker, |state| &mut state.processes)?;
        }
        ToolRoleWorld::Check => {
            add_read_to_linker(&mut linker, |state| &mut state.files)?;
            process_service::add_to_linker(&mut linker, |state| &mut state.processes)?;
            check_service::add_to_linker(&mut linker, |state| &mut state.checks)?;
        }
        ToolRoleWorld::Pty => {
            pty_service::add_to_linker(&mut linker, |state| &mut state.terminals)?;
        }
        ToolRoleWorld::Desktop => {
            desktop_service::add_to_linker(&mut linker, |state| &mut state.desktop)?;
        }
        ToolRoleWorld::Http => {
            wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
            wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
            wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
        }
    }
    Ok(linker)
}

/// A tool-role component linked once for its world.
///
/// Linking resolves the component's imports against the host functions its
/// world grants; doing it here, once per component, leaves each call only the
/// store and the instance to build. Cloning shares the linked component.
#[derive(Clone)]
pub struct ToolRolePre {
    world: ToolRoleWorld,
    pre: InstancePre<ToolRoleState>,
    pool_slots: u32,
    /// The engine's pool admission, shared by every component linked on it;
    /// `None` when the engine has no pool to run out of.
    pool: Option<Arc<Semaphore>>,
}

impl ToolRolePre {
    /// Classifies `component`'s world and links the imports that world declares.
    ///
    /// # Errors
    ///
    /// Returns why the component targets no supported world, or an import the
    /// world's linker cannot satisfy.
    pub fn new(engine: &Engine, component: &Component) -> anyhow::Result<Self> {
        let world = tool_role_world(engine, component)?;
        let pre = tool_role_linker(engine, world)?.instantiate_pre(component)?;
        let budget = ResourceBudget::default();
        let pool_slots = component.resources_required().map_or_else(
            // Only a component that imports core modules leaves this unknown,
            // and the engine refuses those; assume the most a store allows.
            || u32::try_from(budget.memories.max(budget.tables)).unwrap_or(u32::MAX),
            |required| required.num_memories.max(required.num_tables).max(1),
        );
        Ok(Self {
            world,
            pre,
            pool_slots,
            pool: crate::pool_admission(engine),
        })
    }

    /// The world the component targets.
    #[must_use]
    pub fn world(&self) -> ToolRoleWorld {
        self.world
    }

    /// How many pool slots one instance takes: its memories or its tables,
    /// whichever is more, and at least one for its component instance.
    #[must_use]
    pub fn pool_slots(&self) -> u32 {
        self.pool_slots
    }

    /// Waits for this instance's slots in the engine's pool, so a full pool
    /// holds a call rather than failing it; the slots free when the permit drops.
    async fn admit(&self) -> anyhow::Result<Option<SemaphorePermit<'_>>> {
        match &self.pool {
            Some(pool) => Ok(Some(pool.acquire_many(self.pool_slots).await?)),
            None => Ok(None),
        }
    }

    /// Takes this call's pool slots, waiting at most until `deadline_after`,
    /// and returns them with what is left of the deadline.
    ///
    /// A free slot is taken even for a cancelled or interrupted call, so the
    /// guest still sees the stop and answers it; only a wait is cut short.
    /// Only a wait on a full pool starts a Tokio timer, so that wait needs a
    /// runtime with its time driver enabled.
    async fn admit_call(
        &self,
        cancellation: &CancelToken,
        interruption: &Interruption,
        deadline_after: Option<Duration>,
    ) -> anyhow::Result<(Option<SemaphorePermit<'_>>, Option<Duration>)> {
        let Some(pool) = &self.pool else {
            return Ok((None, deadline_after));
        };
        if let Ok(slots) = pool.try_acquire_many(self.pool_slots) {
            return Ok((Some(slots), deadline_after));
        }
        let started = tokio::time::Instant::now();
        let wait = async {
            tokio::select! {
                biased;
                slots = self.admit() => slots,
                () = cancellation.cancelled() => Err(anyhow::anyhow!("cancelled while waiting for a pool slot")),
                () = interruption.until_requested() => {
                    interruption.deliver();
                    Err(anyhow::anyhow!(INTERRUPTED))
                }
            }
        };
        let slots = match deadline_after {
            Some(deadline) => tokio::time::timeout(deadline, wait)
                .await
                .map_err(|_| anyhow::anyhow!("the deadline passed while waiting for a pool slot"))??,
            None => wait.await?,
        };
        Ok((
            slots,
            deadline_after.map(|deadline| deadline.saturating_sub(started.elapsed())),
        ))
    }

    async fn instantiate(&self, store: &mut Store<ToolRoleState>) -> anyhow::Result<RoleGuest> {
        let instance = self.pre.instantiate_async(&mut *store).await?;
        RoleGuest::instantiate(self.world, store, &instance)
    }

    /// [`describe`] for the linked component.
    pub async fn describe(&self) -> anyhow::Result<Definition> {
        let engine = self.pre.engine();
        let state = ToolRoleState::new(WorkspaceFileLimits::default());
        let interruption = state.interruption();
        let _slots = self.admit().await?;
        let mut store = tool_role_store(engine, state);
        let _epoch = EpochHold::new(engine)?;
        let guest = self.instantiate(&mut store).await?;
        Ok(interruptible(&interruption, describe_guest(&mut store, &guest)).await???)
    }

    /// [`describe_and_call`] for the linked component.
    pub async fn describe_and_call(&self, state: ToolRoleState, call: ToolRoleCall) -> anyhow::Result<ToolRoleRun> {
        let engine = self.pre.engine();
        let world = self.world;
        let read_scope = state.files.read_scope();
        let interruption = state.interruption();
        let cancellation = state.cancellation();
        let (_slots, deadline_after) = self
            .admit_call(&cancellation, &interruption, call.deadline_after)
            .await?;
        let mut store = tool_role_store(engine, state);
        let _epoch = EpochHold::new(engine)?;
        let guest = self.instantiate(&mut store).await?;

        let definition = interruptible(&interruption, describe_guest(&mut store, &guest)).await???;

        let input = InvocationInput {
            session: call.session,
            turn: call.turn,
            call: Some(call.call.clone()),
            workspaces: call.workspaces,
            max_input_bytes: call.max_input_bytes,
            max_result_bytes: call.max_result_bytes,
            deadline_after,
        };
        let invocation = store
            .data_mut()
            .invocation
            .begin(input, Capability::ToolCall)
            .map_err(invocation_error)?;
        let authority = store
            .data_mut()
            .invocation
            .prove_tool(&invocation, &call.name)
            .map_err(invocation_error)?;
        let invocation_cancel = store
            .data()
            .invocation
            .cancel_token(&invocation)
            .map_err(invocation_error)?;
        if cancellation.is_cancelled() {
            invocation_cancel.cancel();
        }
        store
            .data_mut()
            .files
            .set_search_cancellation(invocation_cancel.clone());

        let request = CallRequest {
            id: call.call,
            name: call.name,
            input_json: call.input_json,
        };
        let forward_cancellation = async {
            cancellation.cancelled().await;
            invocation_cancel.cancel();
            std::future::pending::<()>().await;
        };
        let mut outcome = interruptible(&interruption, async {
            tokio::select! {
                biased;
                () = cancellation.cancelled(), if world == ToolRoleWorld::WorkspaceRead => {
                    invocation_cancel.cancel();
                    Ok(Ok(Err(CallError::Cancelled)))
                },
                // The guest reads `cancellation` itself; this wakes the work that
                // waits on the invocation's own token.
                () = forward_cancellation => unreachable!("cancellation forwarding never completes"),
                outcome = call_guest(
                    &mut store,
                    &guest,
                    Resource::new_own(invocation.rep()),
                    Resource::new_own(authority.rep()),
                    request,
                ) => outcome,
            }
        })
        .await???;

        if world == ToolRoleWorld::WorkspaceRead && cancellation.is_cancelled() {
            invocation_cancel.cancel();
            outcome = Err(CallError::Cancelled);
        }
        let mut state = store.into_data();
        if world == ToolRoleWorld::WorkspaceRead && matches!(outcome, Err(CallError::Cancelled)) {
            state.files.release_reads_since(read_scope)?;
            state.invocation.release_tool_call(invocation, authority);
        }
        Ok(ToolRoleRun {
            definition,
            outcome,
            state,
        })
    }
}

/// Instantiates a tool-role guest in a fresh store and returns what it
/// says about itself, without running a call.
///
/// This links `component` first; a host that describes or calls a
/// component more than once keeps a [`ToolRolePre`] instead.
pub async fn describe(engine: &Engine, component: &Component) -> anyhow::Result<Definition> {
    ToolRolePre::new(engine, component)?.describe().await
}

/// One call handed to a loaded `workspace-read-tool` guest.
pub struct ToolRoleCall {
    /// Opaque session identity.
    pub session: String,
    /// Turn identity within the session.
    pub turn: u64,
    /// Tool-call identity the authority binds to.
    pub call: String,
    /// Workspace ids already admitted on [`ToolRoleState::files`].
    pub workspaces: Vec<String>,
    /// Maximum argument bytes the guest may accept.
    pub max_input_bytes: u64,
    /// Maximum result bytes the guest may return.
    pub max_result_bytes: u64,
    /// Relative deadline for the call.
    pub deadline_after: Option<Duration>,
    /// Tool name the guest must answer.
    pub name: String,
    /// Per-tool argument document.
    pub input_json: String,
}

/// A finished tool-role run, with the state its guest leaves behind.
pub struct ToolRoleRun {
    /// What the guest said about itself.
    pub definition: Definition,
    /// The guest's answer to the call.
    pub outcome: Result<Outcome, CallError>,
    /// The state after the guest returned; resources the guest still holds
    /// are visible here.
    pub state: ToolRoleState,
}

/// Instantiates a tool-role guest, describes it, and runs one authorized call.
///
/// The store enforces the state's [`ResourceBudget`]. An
/// [`Interruption`] traps a running guest and abandons one parked on a host
/// future; the call then fails with [`INTERRUPTED`]. The state's
/// cancellation reaches the guest as `invocation.cancelled()`.
///
/// This links `component` first, as [`describe`] does.
pub async fn describe_and_call(
    engine: &Engine,
    component: &Component,
    state: ToolRoleState,
    call: ToolRoleCall,
) -> anyhow::Result<ToolRoleRun> {
    ToolRolePre::new(engine, component)?
        .describe_and_call(state, call)
        .await
}

async fn describe_guest(
    store: &mut Store<ToolRoleState>,
    guest: &RoleGuest,
) -> wasmtime::Result<wasmtime::Result<Definition>> {
    store
        .run_concurrent(async |accessor| match guest {
            RoleGuest::Read(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Search(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Mutation(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Process(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Check(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Pty(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Http(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
            RoleGuest::Desktop(guest) => guest.trogonstack_trogonai_tool_tool().call_describe(accessor).await,
        })
        .await
}

async fn call_guest(
    store: &mut Store<ToolRoleState>,
    guest: &RoleGuest,
    invocation: Resource<InvocationResource>,
    authority: Resource<AuthorityResource>,
    request: CallRequest,
) -> wasmtime::Result<wasmtime::Result<Result<Outcome, CallError>>> {
    store
        .run_concurrent(async |accessor| match guest {
            RoleGuest::Read(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Search(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Mutation(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Process(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Check(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Pty(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Http(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
            RoleGuest::Desktop(guest) => {
                guest
                    .trogonstack_trogonai_tool_tool()
                    .call_call(accessor, invocation, authority, request)
                    .await
            }
        })
        .await
}

async fn interruptible<T>(interruption: &Interruption, call: impl Future<Output = T>) -> anyhow::Result<T> {
    let outcome = tokio::select! {
        biased;
        () = interruption.until_requested() => Err(anyhow::anyhow!(INTERRUPTED)),
        outcome = call => Ok(outcome),
    };
    interruption.deliver();
    outcome
}

fn invocation_error(error: InvocationError) -> anyhow::Error {
    anyhow::anyhow!("tool-role invocation refused: {error:?}")
}

/// Store for one tool-role instance. It enforces the state's budget and
/// checks its [`Interruption`] at every epoch tick; the shared engine
/// requires an epoch deadline or the first guest call traps as an interrupt.
fn tool_role_store(engine: &Engine, state: ToolRoleState) -> Store<ToolRoleState> {
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limits);
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(|store| {
        if store.data().interruption.deliver() {
            Err(wasmtime::Error::msg(INTERRUPTED))
        } else {
            Ok(UpdateDeadline::Yield(1))
        }
    });
    store
}

impl WasiHttpView for ToolRoleState {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http_ctx,
            table: &mut self.table,
            hooks: &mut self.http,
        }
    }
}

impl WasiClocksView for ToolRoleState {
    fn clocks(&mut self) -> WasiClocksCtxView<'_> {
        WasiClocksCtxView {
            ctx: &mut self.clocks,
            table: &mut self.table,
        }
    }
}

impl WasiRandomView for ToolRoleState {
    fn random(&mut self) -> &mut WasiRandomCtx {
        &mut self.random
    }
}

/// Convenience constructor used by guest-driven tests.
#[must_use]
pub fn default_engine() -> Engine {
    engine().expect("component engine")
}

#[cfg(test)]
mod tests;
