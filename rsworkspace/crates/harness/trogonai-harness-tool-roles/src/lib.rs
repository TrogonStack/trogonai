//! Loads, admits and runs trogonai tool components on Wasmtime.
//!
//! A tool component exports one tool and imports only what its world names:
//! workspace files, workspace search, a process, a pseudo-terminal, a URL
//! opener, or `wasi:http`. This crate classifies a component by those imports,
//! refuses one whose world the caller did not admit, and runs each call in a
//! fresh store under a policy derived from the call the core approved.
//!
//! It owns no session, provider, or guest lifecycle. A host that serves a whole
//! guest world builds on it; so can an application that only wants tools.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "a mutation approval and the workspace files that stage it, the staging service and the tool adapter that drives it, and the file adapter and the search service it installs name each other's types and entry points, so the coupling runs both ways by design"
    )
)]

use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::uri::Scheme;
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use tokio::sync::{Notify, Semaphore};
use wasmtime::component::Component;
use wasmtime::{
    Config, Engine, EngineWeak, InstanceAllocationStrategy, PoolingAllocationConfig, StoreLimits, StoreLimitsBuilder,
};
use wasmtime_wasi_http::{Error as HttpError, RequestOptions, WasiHttpHooks, default_send_request};

mod boundary;
pub mod check_service;
pub mod desktop_service;
mod epoch_hold;
pub mod http_service;
mod invocation;
pub mod invocation_adapter;
pub mod mutation_approval;
pub mod native_tool_roles;
mod precompiled;
pub mod process_service;
pub mod pty_service;
pub mod staged_mutation;
#[cfg(feature = "test-components")]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test support: a test that cannot load its components should fail loudly"
)]
pub mod test_components;
pub mod tool_adapter;
pub mod tool_role;
pub mod workspace_files;
pub mod workspace_search;

/// Finds and verifies built component artifacts for the tests that run them.
#[cfg(test)]
#[path = "../tests/support/artifacts.rs"]
mod test_artifacts;

pub use boundary::{
    AuthorityEpoch, BOUNDARY_INVENTORY, Boundary, BoundaryOwnership, BoundarySupport, Capability, CapabilityAuthority,
    CapabilityCatalog, CapabilityError, CapabilityState, ComponentProfile, ComponentRole, ContractPackage,
    ContractVersion, HookEvent, HookFailure, HookFailureAction, Location, PACKAGE_SUPPORT, PackageActivation,
    PackageSupport, RegistrationError, declared_capabilities, hook_failure_action, supported_version,
    validate_registration, validate_role_registration,
};
use epoch_hold::{EPOCH_CLOCK, EpochClock, EpochHold};
pub use invocation::{
    ByteBudget, Invocation, InvocationError, InvocationInfo, InvocationInput, InvocationRegistry, WorkspaceScopeId,
};
pub use native_tool_roles::{CompiledToolRoles, EmptyToolComponentPathError, NativeToolRoles, ToolComponentPath};
pub use precompiled::{load_embedded_component, precompile_component, precompile_metered_component};
pub use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::component_engine_config as engine_config;

mod constants;
pub use constants::{EPOCH_TICK, FORBIDDEN_IMPORTS, INTERRUPTED, MAX_CAPTURE_BYTES};
use constants::{MAX_INSTANCE_POOLS, POOL_SLOTS, STACKS_PER_POOL_SLOT};

/// Generated bindings for the tool package's shared value types.
///
/// Every role world and every host world that names a tool value uses these,
/// so a definition a role describes is the same type a host lists.
#[allow(missing_docs)]
pub mod tool_types;

/// How much of the host one guest instance may hold.
///
/// These are host policy: a guest cannot read or raise them, and a grow that
/// would cross one fails inside the guest rather than taking memory from the
/// process. The defaults fit an interactive trogonai-agent session with room to spare
/// and stop a runaway guest well before the machine notices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceBudget {
    /// The most bytes any one linear memory may reach.
    ///
    /// The engine's memory pool is sized from the default, so a budget can
    /// lower this but not raise it: a grow past the default fails in the guest
    /// as a grow past the budget does.
    pub memory_bytes: usize,
    /// The most elements any one table may reach.
    pub table_elements: usize,
    /// The most core instances one store may hold.
    pub instances: usize,
    /// The most tables one store may hold.
    pub tables: usize,
    /// The most linear memories one store may hold.
    pub memories: usize,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self {
            memory_bytes: 1 << 30,
            table_elements: 1 << 20,
            instances: 16,
            tables: 16,
            memories: 16,
        }
    }
}

impl ResourceBudget {
    /// The store limits that enforce this budget.
    #[must_use]
    pub fn store_limits(self) -> StoreLimits {
        StoreLimitsBuilder::new()
            .memory_size(self.memory_bytes)
            .table_elements(self.table_elements)
            .instances(self.instances)
            .tables(self.tables)
            .memories(self.memories)
            .build()
    }
}

/// A host-held request to stop the guest a store is running.
///
/// A request is delivered exactly once, in whichever of two places the guest
/// happens to be. Guest code that is executing sees it as a trap at its next
/// epoch check, so it lands inside any loop, including one that never calls
/// back into the host. A guest that is parked on a host future (waiting for
/// stdin, say) executes no code, so no epoch check comes; the runners race
/// the call against [`Self::until_requested`] instead and abandon its driver.
/// Spending the request prevents a later call from receiving the same request;
/// it does not make a store that already trapped reusable.
#[derive(Clone, Debug, Default)]
pub struct Interruption {
    requested: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Interruption {
    /// Asks the guest to stop.
    pub fn interrupt(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Whether a request is pending that no one has delivered yet.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Resolves once a request is pending.
    pub async fn until_requested(&self) {
        let mut notified = pin!(self.notify.notified());
        notified.as_mut().enable();
        if self.requested() {
            return;
        }
        notified.await;
    }

    /// Spends the pending request, if there is one.
    pub fn deliver(&self) -> bool {
        self.requested.swap(false, Ordering::SeqCst)
    }
}

/// Callbacks for one owned epoch worker, executed on that worker's thread.
/// Implementations must not panic or block the worker.
pub trait EpochWorkerObserver: Send + Sync {
    /// The named worker has started.
    fn started(&self);
    /// The named worker has exited its advancement loop.
    fn stopped(&self);
}

/// Advances an engine's epoch on a schedule until dropped.
///
/// Without a ticker the epoch never moves, so a guest is never interrupted
/// and never yields; that is the right shape for a short test call and the
/// wrong one for an interactive session, which the runners give a ticker.
pub struct EpochTicker {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EpochTicker {
    /// Starts advancing `engine`'s epoch every `period`.
    #[must_use]
    pub fn start(engine: &Engine, period: Duration) -> Self {
        Self::start_inner(engine, period, None)
    }

    /// Reports this worker's actual start and exit to its owner.
    #[must_use]
    pub fn start_observed(engine: &Engine, period: Duration, observer: Arc<dyn EpochWorkerObserver>) -> Self {
        Self::start_inner(engine, period, Some(observer))
    }

    fn start_inner(engine: &Engine, period: Duration, observer: Option<Arc<dyn EpochWorkerObserver>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let engine = engine.clone();
        let stopping = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("trogonai-wasm-epoch".to_owned())
            .spawn(move || {
                if let Some(observer) = &observer {
                    observer.started();
                }
                while !stopping.load(Ordering::SeqCst) {
                    std::thread::sleep(period);
                    engine.increment_epoch();
                }
                if let Some(observer) = &observer {
                    observer.stopped();
                }
            })
            .ok();
        Self { stop, thread }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Host-owned limits and cancellation for one admitted tool call.
#[derive(Clone, Debug)]
pub struct HostToolCallContext {
    /// Stops native work when the invocation is cancelled or dropped.
    pub cancel: trogonai_harness_host::CancelToken,
    /// Remaining host-clock deadline, when the active turn supplied one.
    pub deadline: Option<Duration>,
    /// Maximum bytes accepted from the complete tool result.
    pub max_result_bytes: u64,
}

type HttpBody = UnsyncBoxBody<Bytes, HttpError>;

type HttpIo = Box<dyn Future<Output = Result<(), HttpError>> + Send>;

type HttpOutcome = Result<(http::Response<HttpBody>, HttpIo), HttpError>;

/// An explicit grant of outbound HTTPS to the guest's `wasi:http` client.
///
/// Without a grant, a host supports no scheme and every request fails
/// before a connection is attempted. A grant may name the hosts it reaches;
/// a request to any other host fails with `http-request-denied`. Plain
/// `http` is never granted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkGrant {
    hosts: Option<Vec<String>>,
}

impl NetworkGrant {
    /// Grants HTTPS to every host.
    #[must_use]
    pub fn any_host() -> Self {
        Self { hosts: None }
    }

    /// Grants HTTPS to exactly `hosts`, compared case-insensitively.
    #[must_use]
    pub fn to_hosts(hosts: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self {
            hosts: Some(
                hosts
                    .into_iter()
                    .map(|host| host.as_ref().to_ascii_lowercase())
                    .collect(),
            ),
        }
    }

    /// Adds `host` to a grant that names its hosts; `None` for a grant to every host.
    #[must_use]
    pub fn and_host(mut self, host: &str) -> Option<Self> {
        self.hosts.as_mut()?.push(host.to_ascii_lowercase());
        Some(self)
    }

    /// Whether the grant names its hosts rather than reaching every host.
    #[must_use]
    pub fn names_hosts(&self) -> bool {
        self.hosts.is_some()
    }

    /// Whether `host` is one of the hosts the grant names.
    #[must_use]
    pub fn names(&self, host: &str) -> bool {
        self.hosts
            .as_ref()
            .is_some_and(|hosts| hosts.iter().any(|named| named.eq_ignore_ascii_case(host)))
    }

    /// Whether a request to `host` may leave the process.
    #[must_use]
    pub fn allows(&self, host: &str) -> bool {
        self.hosts
            .as_ref()
            .is_none_or(|hosts| hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(host)))
    }
}

impl WasiHttpHooks for NetworkGrant {
    fn is_supported_scheme(&mut self, scheme: &Scheme) -> bool {
        *scheme == Scheme::HTTPS
    }

    fn send_request(
        &mut self,
        request: http::Request<HttpBody>,
        options: Option<RequestOptions>,
        _response_io: HttpIo,
    ) -> Box<dyn Future<Output = HttpOutcome> + Send> {
        if !request.uri().host().is_some_and(|host| self.allows(host)) {
            return Box::new(async { Err(HttpError::HttpRequestDenied) });
        }
        Box::new(async move {
            let (response, io) = default_send_request(request, options).await?;
            Ok((response.map(BodyExt::boxed_unsync), Box::new(io) as HttpIo))
        })
    }
}

/// Creates an engine configured for asynchronous, interruptible components.
///
/// Epoch interruption is on, so every store needs an epoch deadline. The role
/// stores set one, and a host that builds its own stores must too; a bare
/// `Store::new` on this engine traps at once.
pub fn engine() -> anyhow::Result<Engine> {
    pooled_engine(engine_config())
}

/// Creates an asynchronous component engine with store-local fuel accounting.
///
/// Set fuel before instantiating any guest. This engine uses fuel yields in
/// place of epoch ticks, so a busy guest needs no separate timer thread.
pub fn metered_engine() -> anyhow::Result<Engine> {
    pooled_engine(metered_engine_config())
}

fn metered_engine_config() -> Config {
    let mut config = engine_config();
    config.epoch_interruption(false).consume_fuel(true);
    config
}

/// [`engine`], keeping compiled code in the `cache` directory, so a component
/// that has not changed is compiled once rather than every time it is loaded.
///
/// The cache is keyed by the component's bytes and the engine's settings, so a
/// changed component or engine compiles afresh.
///
/// # Errors
///
/// Returns why the cache could not be set up, such as a relative directory.
pub fn engine_with_cache(cache: &Path) -> anyhow::Result<Engine> {
    let mut settings = wasmtime::CacheConfig::new();
    settings.with_directory(cache);
    let mut config = engine_config();
    config.cache(Some(wasmtime::Cache::new(settings)?));
    pooled_engine(config)
}

/// Builds `config`'s engine on an instance pool, or on the on-demand
/// allocator where this process already holds [`MAX_INSTANCE_POOLS`] pools or
/// the pool's address space cannot be reserved, such as under a small
/// `ulimit -v` or a 39-bit address space.
fn pooled_engine(config: Config) -> anyhow::Result<Engine> {
    INSTANCE_POOLS.engine(config, pooling_config())
}

/// The semaphore that admits instances into `engine`'s pool, shared by every
/// component linked on that engine, so a call past the pool's size waits for
/// a slot rather than failing. Only an engine from [`engine`] or
/// [`engine_with_cache`] that got its pool has one.
fn pool_admission(engine: &Engine) -> Option<Arc<Semaphore>> {
    INSTANCE_POOLS.admission(engine)
}

static INSTANCE_POOLS: InstancePools = InstancePools::new(MAX_INSTANCE_POOLS);

/// The live pools this crate built and the admission to each, whose size it
/// knows; an engine a caller built, pooled or not, is not here and allocates
/// without waiting.
struct InstancePools {
    max: usize,
    live: Mutex<Vec<(EngineWeak, Arc<Semaphore>)>>,
}

impl InstancePools {
    const fn new(max: usize) -> Self {
        Self {
            max,
            live: Mutex::new(Vec::new()),
        }
    }

    fn engine(&self, config: Config, pooling: PoolingAllocationConfig) -> anyhow::Result<Engine> {
        // Held while the pool is built, so engines built at once cannot pass
        // the limit together.
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|(weak, _)| weak.upgrade().is_some());
        if live.len() >= self.max {
            tracing::warn!(
                pools = live.len(),
                "this process holds its limit of tool-role instance pools; using the on-demand allocator"
            );
            return Ok(Engine::new(&config)?);
        }
        let mut pooled = config.clone();
        pooled.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
        match Engine::new(&pooled) {
            Ok(engine) => {
                live.push((engine.weak(), Arc::new(Semaphore::new(POOL_SLOTS as usize))));
                Ok(engine)
            }
            Err(error) => {
                tracing::warn!(%error, "tool-role instance pool unavailable; using the on-demand allocator");
                Ok(Engine::new(&config)?)
            }
        }
    }

    fn admission(&self, engine: &Engine) -> Option<Arc<Semaphore>> {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(weak, _)| weak.upgrade().is_some_and(|known| Engine::same(&known, engine)))
            .map(|(_, admission)| Arc::clone(admission))
    }
}

/// Sizes the instance pool every tool-role call allocates from.
///
/// The default on-demand allocator maps and unmaps each call's linear memory
/// and fiber stack, and those calls serialize on the process's address-space
/// lock, so concurrent calls stop scaling with cores. The pool reserves its
/// slots once and reuses them.
///
/// A component may use up to what the default [`ResourceBudget`] lets one
/// store hold, and a larger one is refused when it is loaded. The pool holds
/// [`POOL_SLOTS`] memories, tables, and component instances; an instance holds
/// [`tool_role::ToolRolePre::pool_slots`] of them, and waits for slots to free
/// rather than failing when the pool is full. Fiber stacks are not counted:
/// each slot pools [`STACKS_PER_POOL_SLOT`], and a call that runs more guest
/// tasks at once than that can fail while every slot is busy. Each slot
/// reserves address space, not memory: about 4 GiB per memory, so about
/// 1 TiB per engine. It also costs kernel mappings, which
/// [`MAX_INSTANCE_POOLS`] bounds.
fn pooling_config() -> PoolingAllocationConfig {
    let budget = ResourceBudget::default();
    let count = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    let mut pooling = PoolingAllocationConfig::new();
    pooling
        .total_component_instances(POOL_SLOTS)
        .total_memories(POOL_SLOTS)
        .total_tables(POOL_SLOTS)
        .total_core_instances(POOL_SLOTS.saturating_mul(count(budget.instances)))
        .total_stacks(POOL_SLOTS.saturating_mul(STACKS_PER_POOL_SLOT))
        .max_core_instances_per_component(count(budget.instances))
        .max_memories_per_component(count(budget.memories))
        .max_tables_per_component(count(budget.tables))
        // The pool otherwise allows one of each per core module, refusing a
        // multi-memory module the budget admits.
        .max_memories_per_module(count(budget.memories))
        .max_tables_per_module(count(budget.tables))
        // The pool only counts core instances and allocates each one's
        // metadata when it is built, so its 1 MiB cap would refuse a module
        // with many globals or functions that the on-demand allocator runs.
        .max_core_instance_size(usize::MAX)
        .max_memory_size(budget.memory_bytes)
        .table_elements(budget.table_elements);
    pooling
}

/// Loads the component at `path` and refuses one that needs a forbidden import.
///
/// The check reads the component's resolved type, not its WIT text, so an
/// import reached through a dependency's `use`, or through a nested component
/// in a composition, is refused the same as a direct one.
pub fn load_component(engine: &Engine, path: impl AsRef<Path>) -> anyhow::Result<Component> {
    let path = path.as_ref();
    let component = Component::from_file(engine, path)?;
    check_component_imports(engine, component, path)
}

/// Compiles the component `bytes`, named `name` in messages, and refuses one
/// that needs a forbidden import, exactly as [`load_component`] does for a file.
pub fn load_component_bytes(engine: &Engine, name: &str, bytes: &[u8]) -> anyhow::Result<Component> {
    let component = Component::new(engine, bytes)?;
    check_component_imports(engine, component, Path::new(name))
}

/// Refuses `component`, loaded from `path`, when it needs a forbidden import.
///
/// # Errors
///
/// Names every forbidden interface the component imports.
pub fn check_component_imports(engine: &Engine, component: Component, path: &Path) -> anyhow::Result<Component> {
    let forbidden = forbidden_imports(engine, &component);
    if forbidden.is_empty() {
        Ok(component)
    } else {
        anyhow::bail!(
            "{} imports forbidden interfaces: {}",
            path.display(),
            forbidden.join(", ")
        )
    }
}

/// Why the production role loader refused a component.
#[derive(Debug, thiserror::Error)]
pub enum RoleLoadError {
    /// The role manifest does not identify an active, compatible contract.
    #[error("role registration refused: {0:?}")]
    Registration(RegistrationError),
    /// The admitted component could not be loaded or imports forbidden host APIs.
    #[error("role component refused: {0:#}")]
    Component(#[source] anyhow::Error),
}

/// Every forbidden import the component's resolved type names, in import order.
///
/// Resolved imports are enough: a dependency that `use`s a filesystem type
/// makes the component import that filesystem interface, and a composition
/// that leaves an inner filesystem import unsatisfied surfaces it at the root.
/// The engine accepts neither component-typed imports nor `implements`
/// annotations, so there is no other route.
pub fn forbidden_imports(engine: &Engine, component: &Component) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (name, _) in component.component_type().imports(engine) {
        if FORBIDDEN_IMPORTS.iter().any(|prefix| name.starts_with(prefix)) && !found.iter().any(|seen| seen == name) {
            found.push(name.to_owned());
        }
    }
    found
}

#[cfg(test)]
mod network_grant_tests;
#[cfg(test)]
mod pool_admission_tests;
