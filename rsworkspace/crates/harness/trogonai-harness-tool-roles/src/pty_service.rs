//! Host backend for the `pty` import of the `pty-tool` world.
//!
//! A service is open to an embedder that trusts its guest, denied by default
//! in a tool-role store, or admitted under a grant. A grant adds three things
//! the guest cannot influence: a per-call authorizer that sees the request
//! before anything spawns, a working directory confined to the admitted
//! workspace root, and an environment built from a host allowlist. The host
//! also bounds output, wall time, and concurrent sessions, and kills a
//! session's process group when it closes, is cancelled, or is dropped.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::collections::{BTreeMap, HashMap};
use std::future::{Future, pending};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::Mutex;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::process::{Command, DetachedProcesses, ExitStatus, ParentEnvironment};
use trogonai_harness_host::terminal_session::{
    TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalLifecycle, TerminalSessionError,
    TerminalSessions, TerminalSize,
};
use trogonai_harness_host_native::NativeTerminalSessions;
use wasmtime::component::{Accessor, HasSelf, Linker, Resource};

use crate::process_service::{HostEnvironment, resolve_cwd};

/// Generated guest contract for the `pty-tool` world.
#[allow(missing_docs)]
pub mod bindings;

use bindings::trogonstack::trogonai_tool::{execution_values as values, pty};

mod constants;
use constants::DEFAULT_TERM;

type PtyData = HasSelf<PtyService>;

/// Host ceilings applied before bytes or resources cross the PTY boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtyLimits {
    /// Maximum concurrently owned PTY sessions.
    pub sessions: usize,
    /// Maximum bytes accepted by one write.
    pub write_bytes: usize,
    /// Maximum bytes accepted as initial input.
    pub initial_input_bytes: usize,
    /// Maximum bytes accepted as a bootstrap script.
    pub bootstrap_bytes: usize,
    /// Maximum bytes returned in one output event.
    pub event_bytes: usize,
    /// Longest a session may run. An open service refuses a larger guest
    /// timeout; an admitted one clamps to it and applies it when the guest
    /// names none.
    pub timeout: Duration,
    /// Most output bytes a session hands the guest before the host kills it.
    pub output_bytes: usize,
    /// Time given to a child before close escalates to an unconditional kill.
    pub close_grace: Duration,
}

impl Default for PtyLimits {
    fn default() -> Self {
        Self {
            sessions: 16,
            write_bytes: 64 * 1024,
            initial_input_bytes: 1024 * 1024,
            bootstrap_bytes: 1024 * 1024,
            event_bytes: 64 * 1024,
            timeout: Duration::from_secs(24 * 60 * 60),
            output_bytes: 64 * 1024 * 1024,
            close_grace: Duration::from_secs(2),
        }
    }
}

struct OwnedSession {
    handle: Mutex<Box<dyn TerminalHandle>>,
    events: Mutex<TerminalEvents>,
    input_closed: AtomicBool,
    closed: AtomicBool,
    close_grace: Duration,
    output_cap: usize,
    output_seen: AtomicUsize,
    overflowed: AtomicBool,
    timed_out: AtomicBool,
    locked_input: bool,
    released: CancelToken,
}

struct AdmittedLaunch {
    launch: TerminalLaunch,
    initial_input: Option<Vec<u8>>,
    timeout: Option<Duration>,
    locked_input: bool,
}

struct AdmittedCommand {
    command: Command,
    initial_input: Option<Vec<u8>>,
    timeout: Option<Duration>,
}

/// What the guest asked to run, as the authorizer sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtyRequest {
    /// Executable the guest named.
    pub program: String,
    /// Arguments the guest passed.
    pub args: Vec<String>,
    /// Working directory the guest named, relative to the workspace root.
    pub cwd: Option<String>,
    /// Variables the guest wants added to the host's.
    pub env: BTreeMap<String, String>,
    /// Input the guest asked to have written when the session opens.
    pub input: Option<Vec<u8>>,
    /// Whether the guest supplied a bootstrap script.
    pub has_bootstrap: bool,
}

type PtyAuthorizer = Arc<dyn Fn(&PtyRequest) -> bool + Send + Sync>;

/// What the host is willing to run in a PTY for tool components, before a
/// workspace is known: the environment sessions see and the ceilings they run
/// under.
#[derive(Clone, Debug)]
pub struct PtyAdmission {
    /// Variables a session inherits from the host.
    pub environment: HostEnvironment,
    /// Ceilings on output, wall time, and concurrency.
    pub limits: PtyLimits,
}

/// An admission bound to the one workspace root sessions start in.
#[derive(Clone, Debug)]
pub struct PtyGrant {
    root: PathBuf,
    environment: HostEnvironment,
    limits: PtyLimits,
}

impl PtyGrant {
    /// Grants PTY sessions rooted at `root` under `admission`.
    pub fn new(root: &Path, admission: &PtyAdmission) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            environment: admission.environment.clone(),
            limits: admission.limits,
        })
    }
}

#[derive(Clone)]
enum Policy {
    Open,
    Denied,
    Granted {
        grant: Arc<PtyGrant>,
        authorizer: PtyAuthorizer,
    },
}

impl OwnedSession {
    fn new(handle: Box<dyn TerminalHandle>, events: TerminalEvents, limits: PtyLimits, locked_input: bool) -> Self {
        Self {
            handle: Mutex::new(handle),
            events: Mutex::new(events),
            input_closed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            close_grace: limits.close_grace,
            output_cap: limits.output_bytes,
            output_seen: AtomicUsize::new(0),
            overflowed: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            locked_input,
            released: CancelToken::new(),
        }
    }

    async fn write(&self, bytes: &[u8], limit: usize) -> Result<(), values::ExecutionError> {
        if bytes.len() > limit {
            return Err(values::ExecutionError::Failed);
        }
        if self.input_closed.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            return Err(values::ExecutionError::Conflict);
        }
        self.handle.lock().await.write(bytes).await.map_err(map_error)
    }

    async fn close_input(&self) -> Result<(), values::ExecutionError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(values::ExecutionError::Conflict);
        }
        if self.input_closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let result = self.handle.lock().await.close_input().await.map_err(map_error);
        if result.is_err() {
            self.input_closed.store(false, Ordering::Release);
        }
        result
    }

    async fn resize(&self, size: TerminalSize) -> Result<(), values::ExecutionError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(values::ExecutionError::Conflict);
        }
        self.handle.lock().await.resize(size).await.map_err(map_error)
    }

    fn stopped_by_host(&self) -> Option<values::ExecutionError> {
        if self.overflowed.load(Ordering::Acquire) {
            Some(values::ExecutionError::Denied)
        } else if self.timed_out.load(Ordering::Acquire) {
            Some(values::ExecutionError::TimedOut)
        } else {
            None
        }
    }

    async fn next_event(&self, limit: usize) -> Result<Option<pty::Event>, values::ExecutionError> {
        loop {
            let event = self.events.lock().await.next().await.transpose().map_err(map_error)?;
            match event {
                Some(TerminalEvent::Output(mut bytes)) => {
                    if self.overflowed.load(Ordering::Acquire) {
                        continue;
                    }
                    let room = self.output_cap.saturating_sub(self.output_seen.load(Ordering::Acquire));
                    if bytes.len() > room {
                        bytes.truncate(room);
                        self.overflowed.store(true, Ordering::Release);
                        self.close().await;
                    }
                    self.output_seen.fetch_add(bytes.len(), Ordering::AcqRel);
                    if bytes.is_empty() {
                        continue;
                    }
                    return event_to_wit(TerminalEvent::Output(bytes), limit).map(Some);
                }
                Some(event @ TerminalEvent::Ended(_)) => {
                    if let Some(error) = self.stopped_by_host() {
                        return Err(error);
                    }
                    return event_to_wit(event, limit).map(Some);
                }
                Some(event) => return event_to_wit(event, limit).map(Some),
                None => {
                    return match self.stopped_by_host() {
                        Some(error) => Err(error),
                        None => Ok(None),
                    };
                }
            }
        }
    }

    async fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.input_closed.store(true, Ordering::Release);
        self.released.cancel();
        self.handle.lock().await.close(self.close_grace).await;
    }
}

async fn supervise(session: Arc<OwnedSession>, timeout: Option<Duration>, cancellation: Option<CancelToken>) {
    let deadline = async {
        match timeout {
            Some(timeout) => tokio::time::sleep(timeout).await,
            None => pending().await,
        }
    };
    let cancelled = async {
        match &cancellation {
            Some(cancellation) => cancellation.cancelled().await,
            None => pending().await,
        }
    };
    tokio::select! {
        biased;
        () = session.released.cancelled() => {}
        () = cancelled => session.close().await,
        () = deadline => {
            session.timed_out.store(true, Ordering::Release);
            session.close().await;
        }
    }
}

/// Production adapter owning every PTY handle minted for one component store.
pub struct PtyService {
    registry: Arc<StdMutex<Registry>>,
    backend: Arc<dyn TerminalSessions>,
    limits: PtyLimits,
    policy: Policy,
    cancellation: Option<CancelToken>,
}

struct Registry {
    sessions: HashMap<u32, SessionSlot>,
    next_id: u32,
}

enum SessionSlot {
    Opening,
    Active(Arc<OwnedSession>),
}

struct OpeningReservation {
    registry: Arc<StdMutex<Registry>>,
    id: u32,
    committed: bool,
}

impl OpeningReservation {
    fn activate(&self, session: Arc<OwnedSession>) -> Result<(), values::ExecutionError> {
        let mut registry = self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = registry
            .sessions
            .get_mut(&self.id)
            .ok_or(values::ExecutionError::Cancelled)?;
        *slot = SessionSlot::Active(session);
        Ok(())
    }

    fn commit(mut self) -> u32 {
        self.committed = true;
        self.id
    }
}

impl Drop for OpeningReservation {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let session = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .remove(&self.id);
        if let Some(SessionSlot::Active(session)) = session {
            futures_executor::block_on(session.close());
        }
    }
}

struct Opener {
    registry: Arc<StdMutex<Registry>>,
    backend: Arc<dyn TerminalSessions>,
    limits: PtyLimits,
    policy: Policy,
    cancellation: Option<CancelToken>,
}

impl Opener {
    fn admit(&self, launch: pty::Launch) -> Result<AdmittedLaunch, values::ExecutionError> {
        match &self.policy {
            Policy::Open => launch_from_wit(launch, self.limits),
            Policy::Denied => Err(values::ExecutionError::Denied),
            Policy::Granted { grant, authorizer } => granted_launch(launch, grant, authorizer.as_ref()),
        }
    }

    async fn open(self, launch: pty::Launch) -> Result<Resource<pty::Session>, values::ExecutionError> {
        let reservation = reserve(&self.registry, self.limits.sessions)?;
        let admitted = self.admit(launch)?;
        let mut handle = self.backend.open(admitted.launch).await.map_err(map_error)?;
        let events = handle.events().ok_or(values::ExecutionError::Conflict)?;
        let session = Arc::new(OwnedSession::new(handle, events, self.limits, admitted.locked_input));
        reservation.activate(Arc::clone(&session))?;
        if admitted.timeout.is_some() || self.cancellation.is_some() {
            tokio::spawn(supervise(Arc::clone(&session), admitted.timeout, self.cancellation));
        }
        if let Some(bytes) = admitted.initial_input
            && let Err(error) = session.write(&bytes, self.limits.initial_input_bytes).await
        {
            session.close().await;
            return Err(error);
        }
        let id = reservation.commit();
        Ok(Resource::new_own(id))
    }
}

impl PtyService {
    /// Creates a service over an injected terminal implementation, open to
    /// whatever its guest asks for within `limits`.
    #[must_use]
    pub fn new(backend: Arc<dyn TerminalSessions>, limits: PtyLimits) -> Self {
        Self {
            registry: Arc::new(StdMutex::new(Registry {
                sessions: HashMap::new(),
                next_id: 1,
            })),
            backend,
            limits,
            policy: Policy::Open,
            cancellation: None,
        }
    }

    /// Creates the production native PTY service.
    #[must_use]
    pub fn native(limits: PtyLimits) -> Self {
        Self::new(Arc::new(NativeTerminalSessions::new()), limits)
    }

    /// A service that refuses every session.
    #[must_use]
    pub fn denied() -> Self {
        let mut service = Self::native(PtyLimits::default());
        service.policy = Policy::Denied;
        service
    }

    /// A service that runs sessions under `grant`, once an authorizer allows.
    #[must_use]
    pub fn admitted(grant: PtyGrant) -> Self {
        let mut service = Self::native(grant.limits);
        service.policy = Policy::Granted {
            grant: Arc::new(grant),
            authorizer: Arc::new(|_| false),
        };
        service
    }

    /// Sets the policy that decides whether a request may spawn.
    #[must_use]
    pub fn with_authorizer(mut self, authorizer: impl Fn(&PtyRequest) -> bool + Send + Sync + 'static) -> Self {
        if let Policy::Granted { grant, .. } = &self.policy {
            self.policy = Policy::Granted {
                grant: Arc::clone(grant),
                authorizer: Arc::new(authorizer),
            };
        }
        self
    }

    /// Makes `cancellation` close every session this service opens.
    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancelToken) -> Self {
        self.set_cancellation(cancellation);
        self
    }

    /// Replaces the token that closes sessions opened from now on.
    pub fn set_cancellation(&mut self, cancellation: CancelToken) {
        self.cancellation = Some(cancellation);
    }

    /// Sessions the guest still holds a resource for.
    #[must_use]
    pub fn held(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .len()
    }

    fn opener(&self) -> Opener {
        Opener {
            registry: Arc::clone(&self.registry),
            backend: Arc::clone(&self.backend),
            limits: self.limits,
            policy: self.policy.clone(),
            cancellation: self.cancellation.clone(),
        }
    }

    /// Opens one resource using the same lifecycle as the generated host import.
    pub async fn open(&mut self, launch: pty::Launch) -> Result<Resource<pty::Session>, values::ExecutionError> {
        self.opener().open(launch).await
    }

    fn session(&self, id: u32) -> Result<Arc<OwnedSession>, values::ExecutionError> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .get(&id)
            .and_then(|slot| match slot {
                SessionSlot::Opening => None,
                SessionSlot::Active(session) => Some(Arc::clone(session)),
            })
            .ok_or(values::ExecutionError::Conflict)
    }

    async fn drop_session(&mut self, id: u32) {
        let session = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .remove(&id);
        if let Some(SessionSlot::Active(session)) = session {
            session.close().await;
        }
    }
}

impl Drop for PtyService {
    fn drop(&mut self) {
        let sessions: Vec<_> = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .drain()
            .filter_map(|(_, slot)| match slot {
                SessionSlot::Opening => None,
                SessionSlot::Active(session) => Some(session),
            })
            .collect();
        for session in sessions {
            futures_executor::block_on(session.close());
        }
    }
}

/// Adds only the PTY import to a role linker.
pub fn add_to_linker<T: Send>(linker: &mut Linker<T>, get: fn(&mut T) -> &mut PtyService) -> wasmtime::Result<()> {
    pty::add_to_linker::<T, PtyData>(linker, get)
}

fn with_service<T, R>(accessor: &Accessor<T, PtyData>, operation: impl FnOnce(&mut PtyService) -> R) -> R {
    accessor.with(|mut access| operation(access.get()))
}

impl pty::Host for PtyService {}

impl pty::HostSession for PtyService {
    fn drop(&mut self, session: Resource<pty::Session>) -> wasmtime::Result<()> {
        futures_executor::block_on(self.drop_session(session.rep()));
        Ok(())
    }
}

impl<T: Send> pty::HostWithStore<T> for PtyData {
    fn open(
        accessor: &Accessor<T, Self>,
        launch: pty::Launch,
    ) -> impl Future<Output = Result<Resource<pty::Session>, values::ExecutionError>> + Send {
        let opener = with_service(accessor, |service| service.opener());
        opener.open(launch)
    }
}

fn reserve(registry: &Arc<StdMutex<Registry>>, limit: usize) -> Result<OpeningReservation, values::ExecutionError> {
    let mut state = registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.sessions.len() >= limit {
        return Err(values::ExecutionError::Denied);
    }
    for _ in 0..u32::MAX {
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1).max(1);
        if let std::collections::hash_map::Entry::Vacant(entry) = state.sessions.entry(id) {
            entry.insert(SessionSlot::Opening);
            return Ok(OpeningReservation {
                registry: Arc::clone(registry),
                id,
                committed: false,
            });
        }
    }
    Err(values::ExecutionError::Failed)
}

impl<T: Send> pty::HostSessionWithStore<T> for PtyData {
    fn write(
        accessor: &Accessor<T, Self>,
        resource: Resource<pty::Session>,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let session = with_service(accessor, |service| service.session(resource.rep()));
        let limit = with_service(accessor, |service| service.limits.write_bytes);
        async move {
            let session = session?;
            if session.locked_input {
                return Err(values::ExecutionError::Denied);
            }
            session.write(&bytes, limit).await
        }
    }

    fn close_input(
        accessor: &Accessor<T, Self>,
        resource: Resource<pty::Session>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let session = with_service(accessor, |service| service.session(resource.rep()));
        async move { session?.close_input().await }
    }

    fn resize(
        accessor: &Accessor<T, Self>,
        resource: Resource<pty::Session>,
        size: values::TerminalSize,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let session = with_service(accessor, |service| service.session(resource.rep()));
        async move { session?.resize(size_from_wit(size)?).await }
    }

    fn next_event(
        accessor: &Accessor<T, Self>,
        resource: Resource<pty::Session>,
    ) -> impl Future<Output = Result<Option<pty::Event>, values::ExecutionError>> + Send {
        let session = with_service(accessor, |service| service.session(resource.rep()));
        let limit = with_service(accessor, |service| service.limits.event_bytes);
        async move { session?.next_event(limit).await }
    }

    fn close(
        accessor: &Accessor<T, Self>,
        resource: Resource<pty::Session>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let session = with_service(accessor, |service| service.session(resource.rep()));
        async move {
            session?.close().await;
            Ok(())
        }
    }
}

fn launch_from_wit(launch: pty::Launch, limits: PtyLimits) -> Result<AdmittedLaunch, values::ExecutionError> {
    if launch
        .bootstrap
        .as_ref()
        .is_some_and(|bytes| bytes.len() > limits.bootstrap_bytes)
    {
        return Err(values::ExecutionError::Failed);
    }
    let size = size_from_wit(launch.size)?;
    let bootstrap = launch.bootstrap;
    let admitted = command_from_wit(launch.command, limits)?;
    let mut native_launch = TerminalLaunch::bare(admitted.command, size);
    if let Some(bootstrap) = bootstrap {
        native_launch = native_launch.with_bootstrap(bootstrap);
    }
    Ok(AdmittedLaunch {
        launch: native_launch,
        initial_input: admitted.initial_input,
        timeout: admitted.timeout,
        locked_input: false,
    })
}

fn granted_launch(
    launch: pty::Launch,
    grant: &PtyGrant,
    authorizer: &(dyn Fn(&PtyRequest) -> bool + Send + Sync),
) -> Result<AdmittedLaunch, values::ExecutionError> {
    let limits = grant.limits;
    let size = size_from_wit(launch.size)?;
    let command = launch.command;
    validate_text(&command.program)?;
    if command.program.is_empty() {
        return Err(values::ExecutionError::NotFound);
    }
    for arg in &command.args {
        validate_text(arg)?;
    }
    if let Some(cwd) = &command.cwd {
        validate_text(cwd)?;
    }
    let mut env = BTreeMap::new();
    for (name, value) in &command.env {
        validate_text(name)?;
        validate_text(value)?;
        if name.is_empty() || name.contains('=') || env.insert(name.clone(), value.clone()).is_some() {
            return Err(values::ExecutionError::Conflict);
        }
    }
    let request = PtyRequest {
        program: command.program,
        args: command.args,
        cwd: command.cwd,
        env,
        input: command.stdin,
        has_bootstrap: launch.bootstrap.is_some(),
    };
    if !authorizer(&request) {
        return Err(values::ExecutionError::Denied);
    }
    let cwd = resolve_cwd(&grant.root, request.cwd.as_deref())?;
    if request
        .input
        .as_ref()
        .is_some_and(|bytes| bytes.len() > limits.initial_input_bytes)
    {
        return Err(values::ExecutionError::Failed);
    }
    let timeout = command.timeout_millis.map(Duration::from_millis);
    if timeout.is_some_and(|timeout| timeout.is_zero()) {
        return Err(values::ExecutionError::Failed);
    }
    let timeout = timeout.map_or(limits.timeout, |timeout| timeout.min(limits.timeout));
    let mut env = grant.environment.variables().clone();
    env.entry("TERM".to_owned()).or_insert_with(|| DEFAULT_TERM.to_owned());
    env.extend(request.env);
    let child = Command {
        program: request.program,
        args: request.args,
        cwd: Some(cwd),
        env,
        parent_environment: ParentEnvironment::Cleared,
        timeout: None,
        stdin: None,
        detached: DetachedProcesses::Kept,
    };
    Ok(AdmittedLaunch {
        launch: TerminalLaunch::bare(child, size),
        initial_input: request.input,
        timeout: Some(timeout),
        locked_input: true,
    })
}

fn command_from_wit(command: values::Command, limits: PtyLimits) -> Result<AdmittedCommand, values::ExecutionError> {
    validate_text(&command.program)?;
    if command.program.is_empty() {
        return Err(values::ExecutionError::NotFound);
    }
    for arg in &command.args {
        validate_text(arg)?;
    }
    let cwd = command
        .cwd
        .map(|cwd| {
            validate_text(&cwd)?;
            if cwd.is_empty() {
                return Err(values::ExecutionError::Failed);
            }
            Ok(PathBuf::from(cwd))
        })
        .transpose()?;
    let mut env = BTreeMap::new();
    for (name, value) in command.env {
        validate_text(&name)?;
        validate_text(&value)?;
        if name.is_empty() || name.contains('=') || env.insert(name, value).is_some() {
            return Err(values::ExecutionError::Conflict);
        }
    }
    if command
        .stdin
        .as_ref()
        .is_some_and(|bytes| bytes.len() > limits.initial_input_bytes)
    {
        return Err(values::ExecutionError::Failed);
    }
    let timeout = command.timeout_millis.map(Duration::from_millis);
    if timeout.is_some_and(|timeout| timeout.is_zero() || timeout > limits.timeout) {
        return Err(values::ExecutionError::Failed);
    }
    let parent_environment = match command.parent_environment {
        values::ParentEnvironment::Kept => ParentEnvironment::Kept,
        values::ParentEnvironment::Cleared => ParentEnvironment::Cleared,
    };
    let initial_input = command.stdin;
    let command = Command {
        program: command.program,
        args: command.args,
        cwd,
        env,
        parent_environment,
        timeout: None,
        stdin: None,
        detached: DetachedProcesses::Kept,
    };
    Ok(AdmittedCommand {
        command,
        initial_input,
        timeout,
    })
}

fn validate_text(value: &str) -> Result<(), values::ExecutionError> {
    if value.as_bytes().contains(&0) {
        Err(values::ExecutionError::Failed)
    } else {
        Ok(())
    }
}

fn size_from_wit(size: values::TerminalSize) -> Result<TerminalSize, values::ExecutionError> {
    if size.columns == 0 || size.rows == 0 {
        return Err(values::ExecutionError::Failed);
    }
    Ok(TerminalSize::new(size.rows, size.columns))
}

fn event_to_wit(event: TerminalEvent, limit: usize) -> Result<pty::Event, values::ExecutionError> {
    match event {
        TerminalEvent::Output(bytes) if bytes.len() <= limit => Ok(pty::Event::Output(bytes)),
        TerminalEvent::Output(_) => Err(values::ExecutionError::Failed),
        TerminalEvent::Lifecycle(lifecycle) => Ok(pty::Event::Lifecycle(match lifecycle {
            TerminalLifecycle::Prepared => pty::Lifecycle::Prepared,
            TerminalLifecycle::ShellReady(_) => pty::Lifecycle::ShellReady,
            TerminalLifecycle::CommandStarted(_) => pty::Lifecycle::CommandStarted,
            TerminalLifecycle::StartupFailed(failure) => pty::Lifecycle::StartupFailed(failure_to_string(failure)),
        })),
        TerminalEvent::Ended(ExitStatus::Code(code)) => Ok(pty::Event::Ended(values::ExitStatus::Code(code))),
        TerminalEvent::Ended(ExitStatus::Signal(signal)) => u32::try_from(signal)
            .map(values::ExitStatus::Signal)
            .map(pty::Event::Ended)
            .map_err(|_| values::ExecutionError::Failed),
    }
}

fn failure_to_string(failure: trogonai_harness_host::terminal_session::TerminalStartupFailure) -> String {
    match failure {
        trogonai_harness_host::terminal_session::TerminalStartupFailure::ShellUnavailable => "shell unavailable",
        trogonai_harness_host::terminal_session::TerminalStartupFailure::ControlFailed => "control failed",
        trogonai_harness_host::terminal_session::TerminalStartupFailure::ProfileFailed => "profile failed",
    }
    .to_owned()
}

fn map_error(error: TerminalSessionError) -> values::ExecutionError {
    match error {
        TerminalSessionError::Unsupported => values::ExecutionError::Unsupported,
        TerminalSessionError::Refused(_) => values::ExecutionError::Failed,
        TerminalSessionError::Ended => values::ExecutionError::Conflict,
    }
}

#[cfg(test)]
mod tests;
