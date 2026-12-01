//! The `process` import as the language-server component sees it.
//!
//! The tool roles' process host runs one approved command to completion. A
//! language server is the opposite: it lives as long as the session, and the
//! conversation over its pipes is the point. So this host starts children
//! through [`NativeProcessAttach`], keeps their input open for repeated writes,
//! and streams their output with the attach queue's backpressure in place of a
//! total cap. What it does not relax is who decides: a command runs only if it
//! is exactly one the host itself was configured with, in a directory inside a
//! workspace root. The guest names; the host matches.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Component, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};

use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::Stream;
use futures_util::lock::Mutex;
use futures_util::task::AtomicWaker;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_harness_host::process::Command;
use trogonai_harness_host::{AttachedProcess, ChildOutput, ExitStatus, ProcessAttach};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Access, Accessor, Destination, HasSelf, Resource, StreamProducer, StreamReader, StreamResult,
};

use super::bindings::trogonstack::trogonai_tool::{execution_values as values, process};
use crate::NativeProcessAttach;

mod constants;
use constants::{INHERITED_VARIABLES, MAX_WRITE_BYTES};

/// One command the host will start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllowedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// Why a start was refused before anything ran.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NotConfigured,
    OutsideRoots,
    Malformed,
}

/// Decides whether `command` may start, and with what working directory.
///
/// Matching is exact on program, arguments and environment, because a server
/// command is configured as a whole: a guest that could add one argument could
/// turn a language server into anything that binary can do.
pub(crate) fn admit(
    allowed: &[AllowedCommand],
    roots: &[PathBuf],
    command: &values::Command,
) -> Result<PathBuf, Refusal> {
    if command.stdin.is_some() {
        return Err(Refusal::Malformed);
    }
    let mut env = BTreeMap::new();
    for (name, value) in &command.env {
        if name.is_empty() || name.contains('=') || name.contains('\0') || value.contains('\0') {
            return Err(Refusal::Malformed);
        }
        if env.insert(name.clone(), value.clone()).is_some() {
            return Err(Refusal::Malformed);
        }
    }
    let configured = allowed.iter().any(|candidate| {
        candidate.program == command.program && candidate.args == command.args && candidate.env == env
    });
    if !configured {
        return Err(Refusal::NotConfigured);
    }
    let cwd = PathBuf::from(command.cwd.as_deref().ok_or(Refusal::OutsideRoots)?);
    let lexical = cwd.is_absolute()
        && cwd
            .components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)));
    if !lexical || !roots.iter().any(|root| cwd.starts_with(root)) {
        return Err(Refusal::OutsideRoots);
    }
    Ok(cwd)
}

/// A started server: its handle, and its output until the guest takes it.
///
/// Cancelling is a flag rather than a call on the handle, because the handle is
/// held for the whole of a `wait`, and a cancellation that queued behind that
/// wait would arrive only once the child had exited by itself.
pub(crate) struct Running {
    process: Mutex<Box<dyn AttachedProcess>>,
    output: StdMutex<Option<ChildOutput>>,
    cancelled: AtomicBool,
    cancel_waker: AtomicWaker,
}

impl Running {
    fn new(process: Box<dyn AttachedProcess>, output: ChildOutput) -> Self {
        Self {
            process: Mutex::new(process),
            output: StdMutex::new(Some(output)),
            cancelled: AtomicBool::new(false),
            cancel_waker: AtomicWaker::new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel_waker.wake();
    }

    /// Resolves once the child has been asked to stop.
    fn cancellation(&self) -> impl Future<Output = ()> + '_ {
        futures_util::future::poll_fn(move |context| {
            self.cancel_waker.register(context.waker());
            if self.cancelled.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
    }
}

/// The process host for one component instance.
pub(crate) struct LspProcesses {
    allowed: Vec<AllowedCommand>,
    roots: Vec<PathBuf>,
    next: u32,
    running: HashMap<u32, Arc<Running>>,
    /// Whether a child's captured standard error follows its output. A
    /// language server's stderr is its own log, never part of the
    /// conversation; a contract check's stderr is usually why it failed.
    forward_stderr: bool,
    /// Variables the person running the host chose to hand every child, on
    /// top of [`INHERITED_VARIABLES`]. They are added after admission, so a
    /// guest neither sees nor names them.
    passed_env: BTreeMap<String, String>,
}

impl LspProcesses {
    pub(crate) fn new(allowed: Vec<AllowedCommand>, roots: Vec<PathBuf>) -> Self {
        Self {
            allowed,
            roots,
            next: 0,
            running: HashMap::new(),
            forward_stderr: false,
            passed_env: BTreeMap::new(),
        }
    }

    /// The same processes, each also given `env`.
    pub(crate) fn passing_env(self, env: BTreeMap<String, String>) -> Self {
        Self {
            passed_env: env,
            ..self
        }
    }

    /// Processes whose captured standard error is sent after their output ends.
    pub(crate) fn forwarding_stderr(allowed: Vec<AllowedCommand>, roots: Vec<PathBuf>) -> Self {
        Self {
            forward_stderr: true,
            ..Self::new(allowed, roots)
        }
    }

    fn running(&self, rep: u32) -> Result<Arc<Running>, values::ExecutionError> {
        self.running.get(&rep).cloned().ok_or(values::ExecutionError::Conflict)
    }

    fn insert(&mut self, running: Running) -> Result<u32, values::ExecutionError> {
        let id = self.next;
        self.next = self.next.checked_add(1).ok_or(values::ExecutionError::Failed)?;
        self.running.insert(id, Arc::new(running));
        Ok(id)
    }

    fn command(&self, request: &values::Command, cwd: PathBuf) -> Command {
        let mut env: BTreeMap<String, String> = INHERITED_VARIABLES
            .iter()
            .filter_map(|name| SystemEnv.var(name).ok().map(|value| ((*name).to_owned(), value)))
            .collect();
        env.extend(self.passed_env.clone());
        for (name, value) in &request.env {
            env.insert(name.clone(), value.clone());
        }
        let mut command = Command::new(request.program.clone()).current_dir(cwd).with_only(env);
        command.args.clone_from(&request.args);
        command
    }
}

type ProcessData = HasSelf<LspProcesses>;

fn with_processes<T, R>(accessor: &Accessor<T, ProcessData>, operation: impl FnOnce(&mut LspProcesses) -> R) -> R {
    accessor.with(|mut access| operation(access.get()))
}

/// Adds the `process` import, served by the processes `get` reaches.
pub(crate) fn add_to_linker<T: Send>(
    linker: &mut wasmtime::component::Linker<T>,
    get: fn(&mut T) -> &mut LspProcesses,
) -> wasmtime::Result<()> {
    process::add_to_linker::<T, ProcessData>(linker, get)
}

impl process::Host for LspProcesses {}

impl process::HostRunningCommand for LspProcesses {
    fn cancel(&mut self, command: Resource<process::RunningCommand>) {
        if let Ok(running) = self.running(command.rep()) {
            running.cancel();
            // A `wait` in progress sees the flag and terminates the child
            // itself; otherwise nobody holds the handle and it is done here.
            drop(tokio::spawn(async move {
                if let Some(mut process) = running.process.try_lock() {
                    process.terminate().await;
                }
            }));
        }
    }

    fn drop(&mut self, command: Resource<process::RunningCommand>) -> wasmtime::Result<()> {
        // Dropping the last handle disconnects the child's supervisor, which
        // ends its process group and reaps it.
        self.running.remove(&command.rep());
        Ok(())
    }
}

impl<T: Send> process::HostRunningCommandWithStore<T> for ProcessData {
    fn events(
        mut access: Access<'_, T, Self>,
        command: Resource<process::RunningCommand>,
    ) -> Result<StreamReader<Result<process::Event, values::ExecutionError>>, values::ExecutionError> {
        let processes = access.get();
        let running = processes.running(command.rep())?;
        let stderr_from = processes.forward_stderr.then(|| Arc::clone(&running));
        let output = running
            .output
            .lock()
            .map_err(|_| values::ExecutionError::Failed)?
            .take()
            .ok_or(values::ExecutionError::Conflict)?;
        StreamReader::new(
            &mut access,
            OutputProducer {
                output: Some(output),
                total: 0,
                stderr_from,
            },
        )
        .map_err(|_| values::ExecutionError::Failed)
    }

    fn write_input(
        accessor: &Accessor<T, Self>,
        command: Resource<process::RunningCommand>,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let running = with_processes(accessor, |processes| processes.running(command.rep()));
        async move {
            let running = running?;
            if bytes.len() > MAX_WRITE_BYTES {
                return Err(values::ExecutionError::Denied);
            }
            running
                .process
                .lock()
                .await
                .write(&bytes)
                .await
                .map_err(|_| values::ExecutionError::Failed)
        }
    }

    fn close_input(
        accessor: &Accessor<T, Self>,
        command: Resource<process::RunningCommand>,
    ) -> impl Future<Output = Result<(), values::ExecutionError>> + Send {
        let running = with_processes(accessor, |processes| processes.running(command.rep()));
        async move {
            running?.process.lock().await.close_input().await;
            Ok(())
        }
    }

    fn wait(
        accessor: &Accessor<T, Self>,
        command: Resource<process::RunningCommand>,
    ) -> impl Future<Output = Result<values::ExitStatus, values::ExecutionError>> + Send {
        let running = with_processes(accessor, |processes| processes.running(command.rep()));
        async move {
            let running = running?;
            let mut process = running.process.lock().await;
            let status = {
                let reaped = Box::pin(process.reap());
                match futures_util::future::select(reaped, Box::pin(running.cancellation())).await {
                    futures_util::future::Either::Left((status, _)) => Some(status),
                    futures_util::future::Either::Right(_) => None,
                }
            };
            let status = match status {
                Some(status) => status,
                None => {
                    process.terminate().await;
                    process.reap().await
                }
            };
            match status {
                Some(ExitStatus::Code(code)) => Ok(values::ExitStatus::Code(code)),
                Some(ExitStatus::Signal(signal)) => {
                    Ok(values::ExitStatus::Signal(u32::try_from(signal).unwrap_or(u32::MAX)))
                }
                None => Err(values::ExecutionError::Failed),
            }
        }
    }
}

impl<T: Send> process::HostWithStore<T> for ProcessData {
    fn start(
        accessor: &Accessor<T, Self>,
        command: values::Command,
    ) -> impl Future<Output = Result<Resource<process::RunningCommand>, values::ExecutionError>> + Send {
        let prepared = with_processes(accessor, |processes| {
            admit(&processes.allowed, &processes.roots, &command)
                .map(|cwd| processes.command(&command, cwd))
                .map_err(|refusal| match refusal {
                    Refusal::NotConfigured | Refusal::OutsideRoots => values::ExecutionError::Denied,
                    Refusal::Malformed => values::ExecutionError::Conflict,
                })
        });
        async move {
            let command = prepared?;
            let attached = NativeProcessAttach.attach(command).await.map_err(|error| match error {
                trogonai_harness_host::ProcessError::NotFound(_) => values::ExecutionError::NotFound,
                _ => values::ExecutionError::Failed,
            })?;
            let id = with_processes(accessor, |processes| {
                processes.insert(Running::new(attached.process, attached.output))
            })?;
            Ok(Resource::new_own(id))
        }
    }
}

/// A server's standard output, as the stream the guest reads.
///
/// Its standard error stays with the host's bounded capture: it is the
/// server's own account of itself, not part of the conversation.
struct OutputProducer {
    output: Option<ChildOutput>,
    total: u64,
    /// The child whose captured stderr is sent once its output ends, when
    /// this host forwards stderr at all.
    stderr_from: Option<Arc<Running>>,
}

/// What a child wrote to its standard error, as one chunk the guest can read.
///
/// The capture keeps a head and a tail; when it had to drop the middle, a
/// marker says so rather than splicing two unrelated lines together.
fn stderr_bytes(capture: &trogonai_harness_host::StderrCapture) -> Vec<u8> {
    capture.joined(b"\n[...]\n")
}

/// The stderr chunk to send after `running`'s output, if it wrote any.
///
/// Read without waiting: the attach host lets its stderr reader finish before
/// it ends stdout, so the capture is complete by now, and nothing else holds
/// the handle while output is still draining. If something does, the chunk is
/// left out rather than holding the stream open behind it.
fn captured_stderr(running: &Running) -> Option<process::OutputChunk> {
    let process = running.process.try_lock()?;
    let bytes = stderr_bytes(&process.diagnostics().stderr);
    if bytes.is_empty() {
        return None;
    }
    let total_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    Some(process::OutputChunk {
        bytes,
        total_bytes,
        truncated: false,
    })
}

impl<D: 'static> StreamProducer<D> for OutputProducer {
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
            self.output.take();
            return Poll::Ready(Ok(StreamResult::Cancelled));
        }
        if destination.remaining(&mut store).unwrap_or(1) == 0 {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let Some(output) = self.output.as_mut() else {
            return Poll::Ready(Ok(StreamResult::Dropped));
        };
        match Pin::new(output).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                self.output.take();
                let stderr = self.stderr_from.take().and_then(|running| captured_stderr(&running));
                match stderr {
                    Some(chunk) => {
                        destination.set_buffer(Some(Ok(process::Event::Stderr(chunk))));
                        Poll::Ready(Ok(StreamResult::Completed))
                    }
                    None => Poll::Ready(Ok(StreamResult::Dropped)),
                }
            }
            Poll::Ready(Some(Err(_))) => {
                self.output.take();
                destination.set_buffer(Some(Err(values::ExecutionError::Failed)));
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Some(Ok(bytes))) => {
                self.total = self
                    .total
                    .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                destination.set_buffer(Some(Ok(process::Event::Stdout(process::OutputChunk {
                    bytes: bytes.to_vec(),
                    total_bytes: self.total,
                    truncated: false,
                }))));
                Poll::Ready(Ok(StreamResult::Completed))
            }
        }
    }
}

#[cfg(test)]
mod tests;
