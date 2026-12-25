//! Host backend for the `process` import of the `process-tool` world.
//!
//! A guest asks to start a command and the host decides. The decision has
//! three parts the guest cannot influence: a per-call authorizer that sees the
//! request before anything spawns, a working directory confined to the admitted
//! workspace root, and an environment built from a host allowlist. Children run
//! through the same pipeline backend as the native captured command, so they
//! share its process-group supervision, and the host adds ceilings on output,
//! wall time, and concurrent children.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use trogonai_harness_host::{
    CancelToken, Command, DetachedProcesses, Environment, ExitStatus, ParentEnvironment, Pipeline, PipelineEvent,
    PipelineEvents, PipelineSpawn, PipelineStream, ProcessError,
};
use trogonai_harness_host_native::NativeProcessSpawn;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Access, Accessor, Destination, HasSelf, Linker, Resource, StreamProducer, StreamReader, StreamResult,
};

/// Generated guest contract for the `process-tool` world.
#[allow(missing_docs)]
pub mod bindings;

use bindings::trogonstack::trogonai_tool::{execution_values as values, process};

mod constants;
use constants::FALLBACK_PATH;
pub use constants::INHERITED_VARIABLES;

type ProcessData = HasSelf<ProcessService>;

/// Host ceilings applied to every child a store starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLimits {
    /// Most bytes of each output stream handed to the guest.
    pub output_bytes: usize,
    /// Longest a child may run, whatever the guest asks for.
    pub wall_time: Duration,
    /// Most children running at once.
    pub concurrent: usize,
    /// Most bytes of initial input accepted.
    pub input_bytes: usize,
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self {
            output_bytes: crate::MAX_CAPTURE_BYTES,
            wall_time: Duration::from_secs(10 * 60),
            concurrent: 4,
            input_bytes: 64 * 1024,
        }
    }
}

/// The variables a child is given from the host, after the allowlist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostEnvironment(BTreeMap<String, String>);

impl HostEnvironment {
    /// Keeps only the allowlisted variables `environment` can see.
    #[must_use]
    pub fn from_environment(environment: &dyn Environment) -> Self {
        let visible = environment.snapshot().unwrap_or_default();
        let mut kept: BTreeMap<String, String> = INHERITED_VARIABLES
            .iter()
            .filter_map(|name| visible.get(*name).map(|value| ((*name).to_owned(), value.clone())))
            .collect();
        kept.entry("PATH".to_owned())
            .or_insert_with(|| FALLBACK_PATH.to_owned());
        Self(kept)
    }

    /// The variables, by name.
    #[must_use]
    pub fn variables(&self) -> &BTreeMap<String, String> {
        &self.0
    }
}

/// What the guest asked to run, as the authorizer sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessRequest {
    /// Executable the guest named.
    pub program: String,
    /// Arguments the guest passed.
    pub args: Vec<String>,
    /// Working directory the guest named, relative to the workspace root.
    pub cwd: Option<String>,
    /// Variables the guest wants added to the host's.
    pub env: BTreeMap<String, String>,
    /// Whether the guest supplied initial input.
    pub has_input: bool,
}

type Authorizer = Arc<dyn Fn(&ProcessRequest) -> bool + Send + Sync>;

/// What the host is willing to run for tool components, before a workspace
/// is known: the environment children see and the ceilings they run under.
#[derive(Clone, Debug)]
pub struct ProcessAdmission {
    /// Variables a child inherits from the host.
    pub environment: HostEnvironment,
    /// Ceilings on output, wall time, and concurrency.
    pub limits: ProcessLimits,
}

/// An admission bound to the one workspace root children start in.
#[derive(Clone, Debug)]
pub struct ProcessGrant {
    root: PathBuf,
    environment: HostEnvironment,
    limits: ProcessLimits,
}

impl ProcessGrant {
    /// Grants processes rooted at `root` under `admission`.
    pub fn new(root: &Path, admission: &ProcessAdmission) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            environment: admission.environment.clone(),
            limits: admission.limits,
        })
    }
}

struct Running {
    stop: CancelToken,
    force: CancelToken,
    events: StdMutex<Option<mpsc::UnboundedReceiver<Result<process::Event, values::ExecutionError>>>>,
    done: watch::Receiver<Option<Result<values::ExitStatus, values::ExecutionError>>>,
    pending: StdMutex<Option<Pending>>,
}

struct Pending {
    launch: Launch,
    approved: Vec<u8>,
    written: bool,
}

impl Running {
    fn write(&self, bytes: &[u8]) -> Result<(), values::ExecutionError> {
        let mut pending = self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = pending.as_mut().ok_or(values::ExecutionError::Conflict)?;
        if pending.written || bytes != pending.approved {
            return Err(values::ExecutionError::Denied);
        }
        pending.written = true;
        Ok(())
    }

    fn take_pending(&self) -> Option<Pending> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    async fn launch(&self) -> Result<(), values::ExecutionError> {
        match self.take_pending() {
            Some(pending) => pending.begin().await,
            None => Ok(()),
        }
    }

    fn launch_detached(&self) {
        if let Some(pending) = self.take_pending() {
            tokio::spawn(async move {
                let _ = pending.begin().await;
            });
        }
    }

    fn cancel(&self) {
        self.stop.cancel();
    }

    fn kill(&self) {
        self.stop.cancel();
        self.force.cancel();
    }
}

#[derive(Default)]
struct Registry {
    running: HashMap<u32, Arc<Running>>,
    next_id: u32,
}

/// Waits until every child a service started has been reaped.
#[derive(Clone)]
pub struct ProcessSettle {
    permits: Arc<Semaphore>,
    total: u32,
}

impl ProcessSettle {
    /// Resolves once no child of the service is left running.
    pub async fn wait(&self) {
        // The semaphore is never closed. Were it closed, no child could hold a
        // permit either, so there would be nothing left to wait for.
        let _ = self.permits.acquire_many(self.total).await;
    }
}

/// Host-owned children for one tool-role store.
pub struct ProcessService {
    registry: Arc<StdMutex<Registry>>,
    spawn: Arc<dyn PipelineSpawn>,
    grant: Option<ProcessGrant>,
    authorizer: Authorizer,
    approved_input: Option<Vec<u8>>,
    permits: Arc<Semaphore>,
    cancellation: CancelToken,
}

impl ProcessService {
    /// A service that refuses every command.
    #[must_use]
    pub fn denied() -> Self {
        Self::build(None, ProcessLimits::default().concurrent)
    }

    /// A service that runs commands under `grant`, once an authorizer allows.
    #[must_use]
    pub fn admitted(grant: ProcessGrant) -> Self {
        let concurrent = grant.limits.concurrent;
        Self::build(Some(grant), concurrent)
    }

    fn build(grant: Option<ProcessGrant>, concurrent: usize) -> Self {
        Self {
            registry: Arc::new(StdMutex::new(Registry {
                running: HashMap::new(),
                next_id: 1,
            })),
            spawn: Arc::new(NativeProcessSpawn::new()),
            grant,
            authorizer: Arc::new(|_| false),
            approved_input: None,
            permits: Arc::new(Semaphore::new(concurrent)),
            cancellation: CancelToken::new(),
        }
    }

    /// Sets the policy that decides whether a request may spawn.
    #[must_use]
    pub fn with_authorizer(mut self, authorizer: impl Fn(&ProcessRequest) -> bool + Send + Sync + 'static) -> Self {
        self.authorizer = Arc::new(authorizer);
        self
    }

    /// Sets the one input the core approved for this call.
    ///
    /// A child started without initial input then waits for it: the guest may
    /// write exactly these bytes, once, before the child launches. The child
    /// launches when the guest closes input, asks for events, or waits, and
    /// its standard input is closed right after the approved bytes, or empty
    /// when none were written. Empty input counts as none.
    #[must_use]
    pub fn with_approved_input(mut self, input: Vec<u8>) -> Self {
        self.approved_input = Some(input).filter(|input| !input.is_empty());
        self
    }

    /// Makes `cancellation` stop every child this service starts.
    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancelToken) -> Self {
        self.set_cancellation(cancellation);
        self
    }

    /// Replaces the token that stops children started from now on.
    pub fn set_cancellation(&mut self, cancellation: CancelToken) {
        self.cancellation = cancellation;
    }

    /// A handle that resolves when every child has been reaped, usable after
    /// the service itself is gone.
    #[must_use]
    pub fn settle(&self) -> ProcessSettle {
        ProcessSettle {
            permits: Arc::clone(&self.permits),
            total: self
                .grant
                .as_ref()
                .map_or(ProcessLimits::default().concurrent, |grant| grant.limits.concurrent)
                .try_into()
                .unwrap_or(u32::MAX),
        }
    }

    /// Children the guest still holds a resource for.
    #[must_use]
    pub fn held(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .running
            .len()
    }

    fn prepare(&self, command: values::Command) -> Result<Prepared, values::ExecutionError> {
        let grant = self.grant.as_ref().ok_or(values::ExecutionError::Denied)?;
        let request = request_from_wit(&command)?;
        if !(self.authorizer)(&request) {
            return Err(values::ExecutionError::Denied);
        }
        let cwd = resolve_cwd(&grant.root, request.cwd.as_deref())?;
        if command
            .stdin
            .as_ref()
            .is_some_and(|bytes| bytes.len() > grant.limits.input_bytes)
        {
            return Err(values::ExecutionError::Failed);
        }
        let has_initial_input = command.stdin.is_some();
        let wall = command
            .timeout_millis
            .map_or(grant.limits.wall_time, Duration::from_millis)
            .min(grant.limits.wall_time);
        let mut env = grant.environment.variables().clone();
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
        let stop = CancelToken::new();
        let force = CancelToken::new();
        let mut pipeline = Pipeline::of(vec![child])
            .within(wall)
            .stopped_by(stop.clone())
            .killed_by(force.clone());
        if let Some(input) = command.stdin {
            pipeline = pipeline.fed_with(input);
        }
        let deferred = if has_initial_input {
            None
        } else {
            self.approved_input.clone()
        };
        if deferred
            .as_ref()
            .is_some_and(|input| input.len() > grant.limits.input_bytes)
        {
            return Err(values::ExecutionError::Failed);
        }
        let permit = Arc::clone(&self.permits)
            .try_acquire_owned()
            .map_err(|_| values::ExecutionError::Denied)?;
        Ok(Prepared {
            deferred,
            pipeline,
            permit,
            stop,
            force,
            output_bytes: grant.limits.output_bytes,
            spawn: Arc::clone(&self.spawn),
            registry: Arc::clone(&self.registry),
            cancellation: self.cancellation.clone(),
        })
    }

    fn running(&self, id: u32) -> Result<Arc<Running>, values::ExecutionError> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .running
            .get(&id)
            .map(Arc::clone)
            .ok_or(values::ExecutionError::Conflict)
    }

    fn release(&self, id: u32) {
        let running = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .running
            .remove(&id);
        if let Some(running) = running {
            running.cancel();
        }
    }
}

impl Drop for ProcessService {
    fn drop(&mut self) {
        let running: Vec<_> = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .running
            .drain()
            .map(|(_, running)| running)
            .collect();
        for running in running {
            running.kill();
        }
    }
}

struct Prepared {
    pipeline: Pipeline,
    permit: OwnedSemaphorePermit,
    stop: CancelToken,
    force: CancelToken,
    output_bytes: usize,
    spawn: Arc<dyn PipelineSpawn>,
    registry: Arc<StdMutex<Registry>>,
    cancellation: CancelToken,
    deferred: Option<Vec<u8>>,
}

struct Launch {
    pipeline: Pipeline,
    permit: OwnedSemaphorePermit,
    stop: CancelToken,
    output_bytes: usize,
    spawn: Arc<dyn PipelineSpawn>,
    cancellation: CancelToken,
    sender: mpsc::UnboundedSender<Result<process::Event, values::ExecutionError>>,
    done: watch::Sender<Completion>,
}

impl Pending {
    async fn begin(self) -> Result<(), values::ExecutionError> {
        let input = if self.written { self.approved } else { Vec::new() };
        let launch = self.launch;
        match launch
            .spawn
            .start(launch.pipeline.fed_with(input))
            .await
            .map_err(map_error)
        {
            Ok(events) => {
                tokio::spawn(pump(
                    events,
                    launch.output_bytes,
                    launch.sender,
                    launch.done,
                    launch.stop,
                    launch.cancellation,
                    launch.permit,
                ));
                Ok(())
            }
            Err(error) => {
                let _ = launch.sender.send(Err(error));
                let _ = launch.done.send(Some(Err(error)));
                Err(error)
            }
        }
    }
}

impl Prepared {
    async fn start(self) -> Result<Resource<process::RunningCommand>, values::ExecutionError> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (done_sender, done) = watch::channel(None);
        let mut running = Running {
            stop: self.stop.clone(),
            force: self.force,
            events: StdMutex::new(Some(receiver)),
            done,
            pending: StdMutex::new(None),
        };
        let launched = match self.deferred {
            Some(approved) => {
                running.pending = StdMutex::new(Some(Pending {
                    launch: Launch {
                        pipeline: self.pipeline,
                        permit: self.permit,
                        stop: self.stop,
                        output_bytes: self.output_bytes,
                        spawn: self.spawn,
                        cancellation: self.cancellation,
                        sender,
                        done: done_sender,
                    },
                    approved,
                    written: false,
                }));
                None
            }
            None => {
                let events = self.spawn.start(self.pipeline).await.map_err(map_error)?;
                Some((
                    events,
                    self.output_bytes,
                    sender,
                    done_sender,
                    self.stop,
                    self.cancellation,
                    self.permit,
                ))
            }
        };
        let id = {
            let mut registry = self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = registry.next_id;
            registry.next_id = registry.next_id.wrapping_add(1).max(1);
            registry.running.insert(id, Arc::new(running));
            id
        };
        if let Some((events, cap, sender, done, stop, cancellation, permit)) = launched {
            tokio::spawn(pump(events, cap, sender, done, stop, cancellation, permit));
        }
        Ok(Resource::new_own(id))
    }
}

#[derive(Default)]
struct StreamTally {
    kept: usize,
    total: u64,
}

impl StreamTally {
    fn take(&mut self, mut bytes: Vec<u8>, cap: usize) -> Option<process::OutputChunk> {
        self.total += bytes.len() as u64;
        bytes.truncate(cap - self.kept);
        self.kept += bytes.len();
        if bytes.is_empty() {
            return None;
        }
        Some(self.chunk(bytes))
    }

    fn closing(&self, incomplete: bool) -> Option<process::OutputChunk> {
        (self.total > self.kept as u64 || incomplete).then(|| process::OutputChunk {
            bytes: Vec::new(),
            total_bytes: self.total,
            truncated: true,
        })
    }

    fn chunk(&self, bytes: Vec<u8>) -> process::OutputChunk {
        process::OutputChunk {
            bytes,
            total_bytes: self.total,
            truncated: self.total > self.kept as u64,
        }
    }
}

type Completion = Option<Result<values::ExitStatus, values::ExecutionError>>;

async fn pump(
    mut events: PipelineEvents,
    cap: usize,
    sender: mpsc::UnboundedSender<Result<process::Event, values::ExecutionError>>,
    done: watch::Sender<Completion>,
    stop: CancelToken,
    cancellation: CancelToken,
    _permit: OwnedSemaphorePermit,
) {
    let mut stdout = StreamTally::default();
    let mut stderr = StreamTally::default();
    let mut forwarded = false;
    let completion = loop {
        let next = tokio::select! {
            biased;
            () = cancellation.cancelled(), if !forwarded => {
                stop.cancel();
                forwarded = true;
                continue;
            }
            next = events.next() => next,
        };
        match next {
            Some(Ok(PipelineEvent::Wrote { stream, bytes, .. })) => {
                let (tally, wrap): (_, fn(process::OutputChunk) -> process::Event) = match stream {
                    PipelineStream::Stdout => (&mut stdout, process::Event::Stdout),
                    PipelineStream::Stderr => (&mut stderr, process::Event::Stderr),
                };
                if let Some(chunk) = tally.take(bytes, cap) {
                    let _ = sender.send(Ok(wrap(chunk)));
                }
            }
            Some(Ok(PipelineEvent::Ended { status, completeness })) => {
                let incomplete = completeness.is_incomplete();
                if let Some(chunk) = stdout.closing(incomplete) {
                    let _ = sender.send(Ok(process::Event::Stdout(chunk)));
                }
                if let Some(chunk) = stderr.closing(incomplete) {
                    let _ = sender.send(Ok(process::Event::Stderr(chunk)));
                }
                let status = status_to_wit(status);
                if let Ok(status) = &status {
                    let _ = sender.send(Ok(process::Event::Exited(*status)));
                }
                break status;
            }
            Some(Err(error)) => {
                let error = map_error(error);
                let _ = sender.send(Err(error));
                break Err(error);
            }
            None => {
                let error = values::ExecutionError::Failed;
                let _ = sender.send(Err(error));
                break Err(error);
            }
        }
    };
    drop(events);
    drop(sender);
    let _ = done.send(Some(completion));
}

struct EventProducer {
    receiver: Option<mpsc::UnboundedReceiver<Result<process::Event, values::ExecutionError>>>,
}

impl<D: 'static> StreamProducer<D> for EventProducer {
    type Item = Result<process::Event, values::ExecutionError>;
    type Buffer = Option<Self::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if finish {
            self.receiver.take();
            return Poll::Ready(Ok(StreamResult::Cancelled));
        }
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let Some(receiver) = &mut self.receiver else {
            return Poll::Ready(Ok(StreamResult::Dropped));
        };
        match receiver.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                self.receiver.take();
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Ready(Some(event)) => {
                destination.set_buffer(Some(event));
                Poll::Ready(Ok(StreamResult::Completed))
            }
        }
    }
}

/// Adds only the `process` import to a role linker.
pub fn add_to_linker<T: Send>(linker: &mut Linker<T>, get: fn(&mut T) -> &mut ProcessService) -> wasmtime::Result<()> {
    process::add_to_linker::<T, ProcessData>(linker, get)
}

fn with_service<T, R>(accessor: &Accessor<T, ProcessData>, operation: impl FnOnce(&mut ProcessService) -> R) -> R {
    accessor.with(|mut access| operation(access.get()))
}

impl process::Host for ProcessService {}

impl process::HostRunningCommand for ProcessService {
    fn cancel(&mut self, command: Resource<process::RunningCommand>) {
        if let Ok(running) = self.running(command.rep()) {
            running.cancel();
        }
    }

    fn drop(&mut self, command: Resource<process::RunningCommand>) -> wasmtime::Result<()> {
        self.release(command.rep());
        Ok(())
    }
}

impl<T: Send> process::HostRunningCommandWithStore<T> for ProcessData {
    fn events(
        mut access: Access<'_, T, Self>,
        command: Resource<process::RunningCommand>,
    ) -> Result<StreamReader<Result<process::Event, values::ExecutionError>>, values::ExecutionError> {
        let running = access.get().running(command.rep())?;
        running.launch_detached();
        let receiver = running
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or(values::ExecutionError::Conflict)?;
        StreamReader::new(
            &mut access,
            EventProducer {
                receiver: Some(receiver),
            },
        )
        .map_err(|_| values::ExecutionError::Failed)
    }

    fn write_input(
        accessor: &Accessor<T, Self>,
        command: Resource<process::RunningCommand>,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let running = with_service(accessor, |service| service.running(command.rep()));
        async move { running?.write(&bytes) }
    }

    fn close_input(
        accessor: &Accessor<T, Self>,
        command: Resource<process::RunningCommand>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let running = with_service(accessor, |service| service.running(command.rep()));
        async move { running?.launch().await }
    }

    fn wait(
        accessor: &Accessor<T, Self>,
        command: Resource<process::RunningCommand>,
    ) -> impl Future<Output = Result<values::ExitStatus, values::ExecutionError>> + Send {
        let running = with_service(accessor, |service| service.running(command.rep()));
        async move {
            let running = running?;
            running.launch().await?;
            let mut done = running.done.clone();
            let completion = done
                .wait_for(Option::is_some)
                .await
                .map_err(|_| values::ExecutionError::Failed)?;
            (*completion).unwrap_or(Err(values::ExecutionError::Failed))
        }
    }
}

impl<T: Send> process::HostWithStore<T> for ProcessData {
    fn start(
        accessor: &Accessor<T, Self>,
        command: values::Command,
    ) -> impl Future<Output = Result<Resource<process::RunningCommand>, values::ExecutionError>> + Send {
        let prepared = with_service(accessor, |service| service.prepare(command));
        async move { prepared?.start().await }
    }
}

fn request_from_wit(command: &values::Command) -> Result<ProcessRequest, values::ExecutionError> {
    let text = |value: &str| {
        if value.as_bytes().contains(&0) {
            Err(values::ExecutionError::Failed)
        } else {
            Ok(())
        }
    };
    text(&command.program)?;
    if command.program.is_empty() {
        return Err(values::ExecutionError::NotFound);
    }
    for arg in &command.args {
        text(arg)?;
    }
    if let Some(cwd) = &command.cwd {
        text(cwd)?;
    }
    let mut env = BTreeMap::new();
    for (name, value) in &command.env {
        text(name)?;
        text(value)?;
        if name.is_empty() || name.contains('=') || env.insert(name.clone(), value.clone()).is_some() {
            return Err(values::ExecutionError::Conflict);
        }
    }
    Ok(ProcessRequest {
        program: command.program.clone(),
        args: command.args.clone(),
        cwd: command.cwd.clone(),
        env,
        has_input: command.stdin.is_some(),
    })
}

pub(crate) fn resolve_cwd(root: &Path, requested: Option<&str>) -> Result<PathBuf, values::ExecutionError> {
    let Some(requested) = requested else {
        return Ok(root.to_path_buf());
    };
    let relative = Path::new(requested);
    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(values::ExecutionError::Denied);
    }
    let resolved = root
        .join(relative)
        .canonicalize()
        .map_err(|_| values::ExecutionError::NotFound)?;
    if !resolved.starts_with(root) {
        return Err(values::ExecutionError::Denied);
    }
    if !resolved.is_dir() {
        return Err(values::ExecutionError::NotFound);
    }
    Ok(resolved)
}

fn status_to_wit(status: ExitStatus) -> Result<values::ExitStatus, values::ExecutionError> {
    match status {
        ExitStatus::Code(code) => Ok(values::ExitStatus::Code(code)),
        ExitStatus::Signal(signal) => u32::try_from(signal)
            .map(values::ExitStatus::Signal)
            .map_err(|_| values::ExecutionError::Failed),
    }
}

fn map_error(error: ProcessError) -> values::ExecutionError {
    match error {
        ProcessError::NotFound(_) => values::ExecutionError::NotFound,
        ProcessError::Timeout(_) => values::ExecutionError::TimedOut,
        ProcessError::Cancelled => values::ExecutionError::Cancelled,
        ProcessError::SpawnFailed(_) => values::ExecutionError::Failed,
    }
}

#[cfg(test)]
mod tests;
