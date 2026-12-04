//! Talking to an MCP server on the other end of a pipe.
//!
//! A question the server puts back is answered by whoever the caller routed it
//! to, exactly as in the sibling HTTP transport: this writes the JSON-RPC error
//! frame when there is nobody to route to or the routing refused, and nothing
//! at all when it succeeded.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Poll, Waker};
use std::time::Duration;

use futures_util::future::Either;
use futures_util::lock::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};
use serde_json::Value;
use trogonai_harness_host::process::{Command, ProcessError};
use trogonai_harness_host::{Attached, AttachedProcess, ChildDiagnostics, ProcessAttach};
use trogonai_harness_jsonrpc::{
    FrameReader, Framing, INTERNAL_ERROR, METHOD_NOT_FOUND, NewlineFraming, Shutdown, close_child, error_response,
    result_response, write_frame,
};

use crate::contract::{NotificationSink, Progress};
use crate::operation_control::DeadlineGate;
use crate::stdio::{
    CANCELLATION_WRITE_TIMEOUT, ConnectionState, Deadline, IMMEDIATE_DRAIN, Inbound, ProgressToken, REQUEST_POLL,
    RequestError, RequestPurpose, RequestReadiness, ResponseId, SERVER_REQUEST_WRITE_TIMEOUT, SHUTDOWN_GRACE,
    WriteControl, WriteOutcome, WritePhase, build_cancellation, classify_inbound, request_deadline_expired,
};

/// What the dispatcher needs from the host.
pub use trogonai_harness_jsonrpc::Seams as DispatcherSeams;

pub use crate::legacy_streamable_http::{PrecommitHandle, ResponseWatcher, ServerRequestRouter};

mod constants;
use constants::REJECTED_OUTPUT_CAPACITY;

/// Tells a caller how far along one of its outstanding requests is.
///
/// Here the dispatcher hands back the request id instead, because the caller that started the
/// requests is the one that knows which of them a report belongs to.
pub trait ProgressRouter {
    /// Records one progress report against the request it is about.
    fn report(&self, request_id: u64, update: &Progress);
}

/// Where each kind of frame the server sends goes.
#[derive(Clone, Copy, Default)]
pub struct Routes<'call> {
    /// Told what the server said that was not addressed to anybody.
    pub notifications: Option<&'call dyn NotificationSink>,
    /// Told how far along an outstanding request is.
    pub progress: Option<&'call dyn ProgressRouter>,
    /// Shown each answer before whoever asked for it sees it.
    pub responses: Option<&'call dyn ResponseWatcher>,
    /// Answers the questions the server puts back.
    pub server_requests: Option<&'call dyn ServerRequestRouter>,
}

impl std::fmt::Debug for Routes<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Routes").finish_non_exhaustive()
    }
}

/// When one request must be given up on, and who may say so.
#[derive(Clone, Copy, Default)]
pub struct RequestControl<'call> {
    /// The deadline of the operation this request is part of.
    pub deadline: Option<Deadline>,
    /// The caller's give-up flag.
    pub cancel_flag: Option<&'call AtomicBool>,
    /// The runtime's retirement flag.
    pub lifecycle_cancel_flag: Option<&'call AtomicBool>,
    /// A separate, usually shorter deadline for getting the bytes out.
    pub commit_deadline: Option<Deadline>,
    /// A give-up flag that applies only while the bytes are going out.
    pub commit_cancel_flag: Option<&'call AtomicBool>,
    /// The gate that moves the deadline while the operation is paused.
    pub deadline_gate: Option<&'call DeadlineGate>,
}

impl RequestControl<'_> {
    /// Whether anybody has asked for the bytes to stop going out.
    #[must_use]
    pub fn write_cancelled(&self) -> bool {
        is_set(self.cancel_flag) || is_set(self.lifecycle_cancel_flag) || is_set(self.commit_cancel_flag)
    }

    /// Whether anybody has asked for the answer to stop being waited for.
    ///
    /// The commit flag is not one of them: it says when the bytes may stop
    /// going out, not how long the server has to answer them.
    #[must_use]
    pub fn wait_cancelled(&self) -> bool {
        is_set(self.cancel_flag) || is_set(self.lifecycle_cancel_flag)
    }
}

impl std::fmt::Debug for RequestControl<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestControl")
            .field("deadline", &self.deadline)
            .field("commit_deadline", &self.commit_deadline)
            .finish_non_exhaustive()
    }
}

fn is_set(flag: Option<&AtomicBool>) -> bool {
    flag.is_some_and(|flag| flag.load(Ordering::SeqCst))
}

/// One request, and everything about it that outlives the call that made it.
pub struct RequestOptions<'call> {
    /// The id the request was issued under.
    pub request_id: u64,
    /// The frame to send, without its newline.
    pub body: &'call str,
    /// The largest answer this request will read.
    pub max_frame_bytes: usize,
    /// How long the request has, measured from now.
    pub timeout: Duration,
    /// What may end it early.
    pub control: RequestControl<'call>,
    /// What it is for.
    pub purpose: RequestPurpose,
    /// Whether the server is told when the request is given up on.
    pub send_cancellation: bool,
    /// The guard held while the bytes are committed.
    pub precommit: Option<&'call mut dyn PrecommitHandle>,
    /// Set to whether the bytes reached the pipe, however the request ends.
    pub started: Option<&'call mut bool>,
    /// How far the request got, for whoever is waiting on that rather than on
    /// the answer.
    pub readiness: Option<&'call mut RequestReadiness>,
    /// Where the frames that arrive while this request waits are sent.
    pub routes: Routes<'call>,
}

impl<'call> RequestOptions<'call> {
    /// A request with no control, no guard and nowhere to route.
    #[must_use]
    pub const fn new(request_id: u64, body: &'call str, max_frame_bytes: usize) -> Self {
        Self {
            request_id,
            body,
            max_frame_bytes,
            timeout: Duration::from_secs(30),
            control: RequestControl {
                deadline: None,
                cancel_flag: None,
                lifecycle_cancel_flag: None,
                commit_deadline: None,
                commit_cancel_flag: None,
                deadline_gate: None,
            },
            purpose: RequestPurpose::Ordinary,
            send_cancellation: true,
            precommit: None,
            started: None,
            readiness: None,
            routes: Routes {
                notifications: None,
                progress: None,
                responses: None,
                server_requests: None,
            },
        }
    }

    /// The same request, given `timeout` to finish in.
    #[must_use]
    pub const fn within(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl std::fmt::Debug for RequestOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestOptions")
            .field("request_id", &self.request_id)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("purpose", &self.purpose)
            .finish_non_exhaustive()
    }
}

/// A request that is in the table and has not been answered.
#[derive(Debug)]
struct Pending {
    max_frame_bytes: usize,
    purpose: RequestPurpose,
    write_committed: bool,
    /// Present once the request's own caller is waiting on it.
    ///
    /// A request that is waited on is handled by its caller's routes, not by
    /// the routes of whoever happens to be reading the pipe when its frames
    /// arrive, so the reader parks what it finds here and wakes the owner.
    inbox: Option<Inbox>,
}

impl Pending {
    fn wake(&mut self) {
        if let Some(waker) = self.inbox.as_mut().and_then(|inbox| inbox.waker.take()) {
            waker.wake();
        }
    }
}

/// What arrived for a waited-on request while somebody else was reading.
#[derive(Debug, Default)]
struct Inbox {
    progress: Vec<Progress>,
    waker: Option<Waker>,
}

/// A line the child wrote on its standard output that was not a JSON-RPC
/// frame.
///
/// Kept as untrusted diagnostic context, never routed back into the
/// protocol: a server's startup banner or a stray print statement says why a
/// handshake never arrived, but it is not an answer to anything that was
/// asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectedOutput {
    /// The rejected line, bounded.
    prefix: String,
    /// Whether the line was longer than what was kept.
    truncated: bool,
}

impl RejectedOutput {
    pub(crate) fn new(frame: &str) -> Self {
        Self {
            truncated: frame.len() > REJECTED_OUTPUT_CAPACITY,
            prefix: trogonai_harness_text::boundary::prefix_by_bytes(frame, REJECTED_OUTPUT_CAPACITY).to_owned(),
        }
    }

    /// The rejected line kept as diagnostic context, bounded.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Whether the line was longer than what was kept.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.truncated
    }
}

/// Everything about a connection that is not one of its pipes.
///
/// Held under a blocking lock that is never kept across an await, so a caller
/// can always look at the table, even while another caller is blocked reading
/// or writing.
#[derive(Debug)]
struct Table {
    state: ConnectionState,
    pending: BTreeMap<u64, Pending>,
    finished: BTreeMap<u64, Result<String, RequestError>>,
    /// Progress parked for a request that was then settled before its caller
    /// came to collect, kept so the caller still reports it before its answer.
    settled_progress: BTreeMap<u64, Vec<Progress>>,
    next_request_id: u64,
    max_frame_bytes: usize,
    rejected_output: Option<RejectedOutput>,
}

impl Table {
    const fn is_running(&self) -> bool {
        matches!(self.state, ConnectionState::Running)
    }

    /// Settles a pending request, waking its caller. Answers whether it was
    /// still pending.
    fn finish(&mut self, request_id: u64, answer: Result<String, RequestError>) -> bool {
        let Some(pending) = self.pending.remove(&request_id) else {
            return false;
        };
        self.settle(request_id, pending, answer);
        true
    }

    fn settle(&mut self, request_id: u64, mut pending: Pending, answer: Result<String, RequestError>) {
        pending.wake();
        if let Some(inbox) = pending.inbox.take()
            && !inbox.progress.is_empty()
        {
            self.settled_progress.insert(request_id, inbox.progress);
        }
        self.finished.insert(request_id, answer);
    }

    /// Forgets everything kept for a request whose caller is done with it.
    fn forget(&mut self, request_id: u64) {
        self.pending.remove(&request_id);
        self.finished.remove(&request_id);
        self.settled_progress.remove(&request_id);
    }

    fn fail_connection(&mut self, error: RequestError) {
        if matches!(self.state, ConnectionState::Stopping | ConnectionState::Stopped) {
            return;
        }
        self.state = ConnectionState::Failed;
        self.fail_all(error);
    }

    fn fail_all(&mut self, error: RequestError) {
        for (request_id, pending) in std::mem::take(&mut self.pending) {
            self.settle(request_id, pending, Err(error));
        }
    }
}

/// The two pipes and the table, shared by every handle on one connection.
///
/// The pipes are locked apart so that one caller can write a request while
/// another is blocked reading for an answer: holding both for a whole round
/// trip is what made a second request to the same server wait for the first
/// reply. Whoever holds the reader reads for everybody, and the order is
/// always reader before writer.
struct Connection {
    generation: u64,
    table: std::sync::Mutex<Table>,
    writer: AsyncMutex<Box<dyn AttachedProcess>>,
    reader: AsyncMutex<FrameReader<NewlineFraming>>,
}

/// A connection to an MCP server on the other end of a pipe.
///
/// Every method takes `&self`, and [`Dispatcher::share`] hands out another
/// handle on the same connection, so several requests can be outstanding on
/// one server at once: each is written as soon as the writer is free, and
/// whichever waiting caller holds the reader routes every frame that arrives,
/// parking the ones addressed to other waiting requests for their own callers.
pub struct Dispatcher {
    connection: Arc<Connection>,
}

impl std::fmt::Debug for Dispatcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let table = self.table();
        formatter
            .debug_struct("Dispatcher")
            .field("generation", &self.connection.generation)
            .field("state", &table.state)
            .field("pending", &table.pending.len())
            .finish_non_exhaustive()
    }
}

impl Dispatcher {
    /// Starts `command` and talks to it.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::ProcessNotStarted`] when the host could not
    /// start the command or has no processes to start.
    pub async fn start(
        attach: &dyn ProcessAttach,
        command: Command,
        generation: u64,
        initial_max_frame_bytes: usize,
    ) -> Result<Self, RequestError> {
        let attached = attach
            .attach(command)
            .await
            .map_err(|_| RequestError::ProcessNotStarted)?;
        Ok(Self::over(attached, generation, initial_max_frame_bytes))
    }

    /// Talks to a child somebody else started.
    #[must_use]
    pub fn over(attached: Attached, generation: u64, initial_max_frame_bytes: usize) -> Self {
        Self {
            connection: Arc::new(Connection {
                generation,
                table: std::sync::Mutex::new(Table {
                    state: ConnectionState::Running,
                    pending: BTreeMap::new(),
                    finished: BTreeMap::new(),
                    settled_progress: BTreeMap::new(),
                    next_request_id: 0,
                    max_frame_bytes: initial_max_frame_bytes,
                    rejected_output: None,
                }),
                writer: AsyncMutex::new(attached.process),
                reader: AsyncMutex::new(FrameReader::new(attached.output, NewlineFraming::new())),
            }),
        }
    }

    /// Another handle on the same connection.
    ///
    /// A caller that takes one can wait for its answer without holding
    /// whatever owns the original, which is what lets two requests to one
    /// server be outstanding at the same time.
    #[must_use]
    pub fn share(&self) -> Self {
        Self {
            connection: Arc::clone(&self.connection),
        }
    }

    /// Whether `other` is a handle on this same connection.
    #[must_use]
    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.connection, &other.connection)
    }

    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.connection
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Which run of this server the connection belongs to.
    #[must_use]
    pub fn connection_generation(&self) -> u64 {
        self.connection.generation
    }

    /// What the host can say about the child beyond the pipes it talks over.
    ///
    /// A write in progress holds the child, and this does not wait for it:
    /// what comes back then is the empty default.
    #[must_use]
    pub fn child_diagnostics(&self) -> ChildDiagnostics {
        self.connection
            .writer
            .try_lock()
            .map(|process| process.diagnostics())
            .unwrap_or_default()
    }

    /// The most recent line on standard output that was not a JSON-RPC
    /// frame, when there was one.
    #[must_use]
    pub fn rejected_output(&self) -> Option<RejectedOutput> {
        self.table().rejected_output.clone()
    }

    /// Whether requests may still be made on it.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.table().is_running()
    }

    /// How many requests are in the table waiting to be answered.
    #[must_use]
    pub fn pending_request_count(&self) -> usize {
        self.table().pending.len()
    }

    /// The next request id this connection has to give.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::ConnectionClosed`] when the connection is not
    /// running, and [`RequestError::RequestIdExhausted`] when every id it could
    /// issue has been issued.
    pub fn reserve_request_id(&self) -> Result<u64, RequestError> {
        let mut table = self.table();
        if !table.is_running() {
            return Err(RequestError::ConnectionClosed);
        }
        let request_id = table.next_request_id;
        table.next_request_id = request_id.checked_add(1).ok_or(RequestError::RequestIdExhausted)?;
        Ok(request_id)
    }

    /// Sends a request and waits for its answer.
    ///
    /// Other requests on the same connection, from this handle or another,
    /// may be written and answered while this one waits.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when the request could not be registered or
    /// written, when it was given up on, or when the connection failed under it.
    pub async fn request(
        &self,
        seams: DispatcherSeams<'_>,
        mut options: RequestOptions<'_>,
    ) -> Result<String, RequestError> {
        let mut readiness = options.readiness.take();
        let outcome = self.request_inner(seams, options, readiness.as_deref_mut()).await;
        if let Err(error) = outcome
            && let Some(readiness) = readiness
        {
            readiness.mark_failed(error);
        }
        outcome
    }

    async fn request_inner(
        &self,
        seams: DispatcherSeams<'_>,
        options: RequestOptions<'_>,
        mut readiness: Option<&mut RequestReadiness>,
    ) -> Result<String, RequestError> {
        let RequestOptions {
            request_id,
            body,
            max_frame_bytes,
            timeout,
            control,
            purpose,
            send_cancellation,
            precommit,
            started,
            readiness: _,
            routes,
        } = options;
        let mut started = started;

        if let Some(flag) = started.as_deref_mut() {
            *flag = false;
        }
        if control.write_cancelled() {
            return Err(RequestError::Cancelled);
        }
        let deadline = Deadline::for_request(seams.clock, timeout, control.deadline);
        let commit_deadline = Deadline::earlier_of(control.commit_deadline, deadline);

        self.register_pending(request_id, max_frame_bytes, purpose)?;
        if let Some(readiness) = readiness.as_deref_mut() {
            readiness.mark_registered();
        }

        let write = self
            .write_bounded(seams, body, commit_deadline, &control, precommit)
            .await;
        if let Some(flag) = started {
            *flag = write.phase != WritePhase::Waiting;
        }
        if write.phase == WritePhase::Committed {
            if let Some(readiness) = readiness {
                readiness.mark_committed();
            }
            if let Some(pending) = self.table().pending.get_mut(&request_id) {
                pending.write_committed = true;
            }
        }
        let mut write_control = WriteControl::None;
        if let Err(error) = write.result {
            match error {
                RequestError::Cancelled => write_control = WriteControl::Cancelled,
                RequestError::TimedOut => write_control = WriteControl::TimedOut,
                _ => {
                    if write.phase == WritePhase::Waiting {
                        self.table().forget(request_id);
                        return Err(error);
                    }
                    self.fail_connection(error);
                    self.terminate().await;
                }
            }
        }

        self.await_answer(
            seams,
            request_id,
            deadline,
            &control,
            routes,
            Ending {
                write_control,
                write_phase: write.phase,
                send_cancellation,
            },
        )
        .await
    }

    /// Sends a request and leaves it outstanding.
    ///
    /// The caller drives the pipe with [`Dispatcher::pump`] and collects the answer with
    /// [`Dispatcher::take_answer`] when it arrives.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when the request could not be registered, or
    /// when its bytes never reached the pipe.
    pub async fn begin(
        &self,
        seams: DispatcherSeams<'_>,
        options: RequestOptions<'_>,
    ) -> Result<RequestReadiness, RequestError> {
        let RequestOptions {
            request_id,
            body,
            max_frame_bytes,
            timeout,
            control,
            purpose,
            precommit,
            started,
            ..
        } = options;
        let mut started = started;

        let mut readiness = RequestReadiness::new();
        if let Some(flag) = started.as_deref_mut() {
            *flag = false;
        }
        if control.write_cancelled() {
            readiness.mark_failed(RequestError::Cancelled);
            return Err(RequestError::Cancelled);
        }
        let deadline = Deadline::for_request(seams.clock, timeout, control.deadline);
        let commit_deadline = Deadline::earlier_of(control.commit_deadline, deadline);

        if let Err(error) = self.register_pending(request_id, max_frame_bytes, purpose) {
            readiness.mark_failed(error);
            return Err(error);
        }
        readiness.mark_registered();

        let write = self
            .write_bounded(seams, body, commit_deadline, &control, precommit)
            .await;
        if let Some(flag) = started {
            *flag = write.phase != WritePhase::Waiting;
        }
        if write.phase == WritePhase::Committed {
            readiness.mark_committed();
            if let Some(pending) = self.table().pending.get_mut(&request_id) {
                pending.write_committed = true;
            }
        }
        if let Err(error) = write.result {
            readiness.mark_failed(error);
            if write.phase == WritePhase::Waiting {
                self.table().pending.remove(&request_id);
            } else {
                self.fail_connection(error);
                self.terminate().await;
            }
            return Err(error);
        }
        Ok(readiness)
    }

    /// The answer to an outstanding request, once one has arrived.
    ///
    /// Answers `None` while the request is still waiting.
    pub fn take_answer(&self, request_id: u64) -> Option<Result<String, RequestError>> {
        let mut table = self.table();
        table.settled_progress.remove(&request_id);
        table.finished.remove(&request_id)
    }

    /// Gives up on an outstanding request without telling the server.
    pub fn abandon(&self, request_id: u64) {
        self.table().forget(request_id);
    }

    /// Reads one frame off the pipe and routes it.
    ///
    /// Waits for whoever else is reading to finish the frame they are on.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when the pipe ended or the frame could not be
    /// read. The connection is failed and the child ended before the failure is
    /// handed back, so every outstanding request already carries it.
    pub async fn pump(&self, seams: DispatcherSeams<'_>, routes: Routes<'_>) -> Result<(), RequestError> {
        let outcome = {
            let mut frames = self.connection.reader.lock().await;
            self.read_and_route(seams, &mut frames, routes, None).await
        };
        match outcome {
            Ok(()) => Ok(()),
            Err(error) => {
                self.fail_connection(error);
                self.terminate().await;
                Err(error)
            }
        }
    }

    /// Sends one notification, which nothing answers.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when the bytes did not reach the pipe.
    pub async fn send_notification(
        &self,
        seams: DispatcherSeams<'_>,
        body: &str,
        timeout: Duration,
    ) -> Result<(), RequestError> {
        self.send_notification_with_control(seams, body, timeout, RequestControl::default())
            .await
    }

    /// Sends one notification, giving up when the operation around it does.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when the bytes did not reach the pipe.
    pub async fn send_notification_with_control(
        &self,
        seams: DispatcherSeams<'_>,
        body: &str,
        timeout: Duration,
        control: RequestControl<'_>,
    ) -> Result<(), RequestError> {
        let deadline = Deadline::for_request(seams.clock, timeout, control.deadline);
        let outcome = self.write_bounded(seams, body, deadline, &control, None).await;
        if let Err(error) = outcome.result {
            let interrupted = outcome.phase == WritePhase::Writing;
            let unexplained = !matches!(error, RequestError::TimedOut | RequestError::Cancelled);
            if interrupted || unexplained {
                self.fail_connection(error);
                self.terminate().await;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Takes the connection down, letting the server finish what it was saying.
    pub async fn shutdown(&self, seams: DispatcherSeams<'_>) {
        self.shutdown_with_mode(seams, Shutdown::Graceful(SHUTDOWN_GRACE)).await;
    }

    /// Takes the connection down at once.
    pub async fn shutdown_forced(&self, seams: DispatcherSeams<'_>) {
        self.shutdown_with_mode(seams, Shutdown::Forced).await;
    }

    /// Process-exit path: kill the child without waiting out grace windows.
    pub async fn shutdown_immediate(&self, seams: DispatcherSeams<'_>) {
        self.shutdown_with_mode(seams, Shutdown::Immediate(IMMEDIATE_DRAIN))
            .await;
    }

    async fn shutdown_with_mode(&self, seams: DispatcherSeams<'_>, mode: Shutdown) {
        {
            let mut table = self.table();
            match table.state {
                ConnectionState::Stopped => return,
                ConnectionState::Stopping => {}
                ConnectionState::Running | ConnectionState::Failed => {
                    table.state = ConnectionState::Stopping;
                    table.fail_all(RequestError::ConnectionClosed);
                }
            }
        }
        // A caller may still be blocked reading for an answer the table has
        // just failed. Closing the input first ends a child that stops with
        // its input, which ends its output and lets that reader go; a forced
        // stop does not wait for the child to agree.
        {
            let mut process = self.connection.writer.lock().await;
            process.close_input().await;
            if matches!(mode, Shutdown::Forced) {
                process.terminate().await;
            }
        }
        let mut frames = self.connection.reader.lock().await;
        let mut process = self.connection.writer.lock().await;
        close_child(process.as_mut(), &mut frames, seams, mode).await;
        drop(process);
        drop(frames);
        self.table().state = ConnectionState::Stopped;
    }

    fn register_pending(
        &self,
        request_id: u64,
        max_frame_bytes: usize,
        purpose: RequestPurpose,
    ) -> Result<(), RequestError> {
        let mut table = self.table();
        if !table.is_running() {
            return Err(RequestError::ConnectionClosed);
        }
        if table.pending.contains_key(&request_id) {
            return Err(RequestError::DuplicateRequestId);
        }
        table.pending.insert(
            request_id,
            Pending {
                max_frame_bytes,
                purpose,
                write_committed: false,
                inbox: None,
            },
        );
        table.max_frame_bytes = table.max_frame_bytes.max(max_frame_bytes);
        Ok(())
    }

    fn fail_connection(&self, error: RequestError) {
        self.table().fail_connection(error);
    }

    async fn terminate(&self) {
        self.connection.writer.lock().await.terminate().await;
    }

    async fn send_cancellation(&self, seams: DispatcherSeams<'_>, request_id: u64, reason: &str) {
        let body = build_cancellation(request_id, reason);
        let _ = self.send_notification(seams, &body, CANCELLATION_WRITE_TIMEOUT).await;
    }
}

/// What the write said about how the wait for an answer should end.
#[derive(Clone, Copy, Debug)]
struct Ending {
    write_control: WriteControl,
    write_phase: WritePhase,
    send_cancellation: bool,
}

/// What a waiting caller was woken by.
enum Woken<'connection> {
    /// Something arrived for it.
    Arrived,
    /// The reader came free, and it is this caller's turn to read.
    Reader(AsyncMutexGuard<'connection, FrameReader<NewlineFraming>>),
    /// Its time ran out or it was given up on.
    Abandoned(RequestError),
}

impl Dispatcher {
    async fn await_answer(
        &self,
        seams: DispatcherSeams<'_>,
        request_id: u64,
        deadline: Deadline,
        control: &RequestControl<'_>,
        routes: Routes<'_>,
        ending: Ending,
    ) -> Result<String, RequestError> {
        self.claim_inbox(request_id);
        loop {
            if let Some(answer) = self.collect(request_id, routes) {
                return answer;
            }
            let cancelled = ending.write_control == WriteControl::Cancelled || control.wait_cancelled();
            let timed_out = ending.write_control == WriteControl::TimedOut
                || request_deadline_expired(seams.clock, deadline, control.deadline_gate);
            if cancelled || timed_out {
                let failure = if cancelled {
                    RequestError::Cancelled
                } else {
                    RequestError::TimedOut
                };
                let Some(pending) = self.table().pending.remove(&request_id) else {
                    return Err(failure);
                };
                if ending.write_phase == WritePhase::Writing {
                    self.fail_connection(RequestError::WriteInterrupted);
                    self.terminate().await;
                }
                if pending.write_committed && ending.send_cancellation {
                    self.send_cancellation(seams, request_id, failure.name()).await;
                }
                return Err(failure);
            }
            if !self.table().pending.contains_key(&request_id) {
                // Nothing settled it and nothing is waiting for it: somebody
                // else gave it up, and no frame can bring it back.
                return Err(RequestError::ConnectionClosed);
            }

            let woken = {
                let arrived = Box::pin(self.arrival(request_id));
                let turn = Box::pin(self.connection.reader.lock());
                let watchdog = Box::pin(watch_for_abandonment(seams, deadline, control));
                match futures_util::future::select(futures_util::future::select(arrived, turn), watchdog).await {
                    Either::Left((Either::Left(((), _)), _)) => Woken::Arrived,
                    Either::Left((Either::Right((frames, _)), _)) => Woken::Reader(frames),
                    Either::Right((failure, _)) => Woken::Abandoned(failure),
                }
            };
            let mut frames = match woken {
                Woken::Arrived => continue,
                Woken::Abandoned(failure) => {
                    self.settle_abandoned(request_id, failure);
                    continue;
                }
                Woken::Reader(frames) => frames,
            };
            if self.has_news(request_id) {
                continue;
            }
            let (step, abandoned) = {
                let read = Box::pin(self.read_and_route(seams, &mut frames, routes, Some(request_id)));
                let watchdog = Box::pin(watch_for_abandonment(seams, deadline, control));
                match futures_util::future::select(read, watchdog).await {
                    Either::Left((result, _)) => (result, None),
                    Either::Right((failure, _)) => (Ok(()), Some(failure)),
                }
            };
            drop(frames);
            if let Some(failure) = abandoned {
                self.settle_abandoned(request_id, failure);
            }
            if let Err(error) = step {
                if let Some(answer) = self.table().finished.get_mut(&request_id) {
                    *answer = Err(error);
                }
                self.fail_connection(error);
                self.terminate().await;
            }
        }
    }

    /// Says that this request's own caller is waiting on it, so frames for
    /// it are parked for that caller instead of routed by whoever reads them.
    fn claim_inbox(&self, request_id: u64) {
        if let Some(pending) = self.table().pending.get_mut(&request_id) {
            pending.inbox.get_or_insert_with(Inbox::default);
        }
    }

    /// Hands a waiting caller what was parked for it, reporting its progress
    /// through its own routes and showing its answer to its own watcher.
    fn collect(&self, request_id: u64, routes: Routes<'_>) -> Option<Result<String, RequestError>> {
        let (progress, answer) = {
            let mut table = self.table();
            let mut progress = table
                .pending
                .get_mut(&request_id)
                .and_then(|pending| pending.inbox.as_mut())
                .map(|inbox| std::mem::take(&mut inbox.progress))
                .unwrap_or_default();
            let answer = table.finished.remove(&request_id);
            if answer.is_some()
                && let Some(settled) = table.settled_progress.remove(&request_id)
            {
                progress = settled;
            }
            (progress, answer)
        };
        if let Some(router) = routes.progress {
            for update in &progress {
                router.report(request_id, update);
            }
        }
        Some(answer?.and_then(|frame| watch_answer(&frame, routes).map(|()| frame)))
    }

    /// Whether anything is waiting to be collected, or the request is gone.
    fn has_news(&self, request_id: u64) -> bool {
        let table = self.table();
        table.finished.contains_key(&request_id)
            || table
                .pending
                .get(&request_id)
                .is_none_or(|pending| pending.inbox.as_ref().is_none_or(|inbox| !inbox.progress.is_empty()))
    }

    /// Resolves once something has been parked for the request, or it has
    /// gone from the table.
    fn arrival(&self, request_id: u64) -> impl Future<Output = ()> + '_ {
        futures_util::future::poll_fn(move |context| {
            let mut table = self.table();
            if table.finished.contains_key(&request_id) {
                return Poll::Ready(());
            }
            match table
                .pending
                .get_mut(&request_id)
                .and_then(|pending| pending.inbox.as_mut())
            {
                Some(inbox) if inbox.progress.is_empty() => {
                    inbox.waker = Some(context.waker().clone());
                    Poll::Pending
                }
                _ => Poll::Ready(()),
            }
        })
    }

    /// A request that ran out of time keeps that, rather than whatever
    /// arrived while the watchdog was firing.
    fn settle_abandoned(&self, request_id: u64, failure: RequestError) {
        if let Some(answer) = self.table().finished.get_mut(&request_id) {
            *answer = Err(failure);
        }
    }

    async fn write_bounded(
        &self,
        seams: DispatcherSeams<'_>,
        body: &str,
        deadline: Deadline,
        control: &RequestControl<'_>,
        precommit: Option<&mut dyn PrecommitHandle>,
    ) -> WriteOutcome {
        if !self.is_running() {
            return WriteOutcome {
                phase: WritePhase::Waiting,
                result: Err(RequestError::ConnectionClosed),
            };
        }
        let phase = Cell::new(WritePhase::Waiting);
        let mut hold = PrecommitHold { precommit };
        if let Err(error) = hold.acquire().await {
            return WriteOutcome {
                phase: WritePhase::Waiting,
                result: Err(error),
            };
        }
        let encoded = NewlineFraming::new().encode(body);
        let write = Box::pin(async {
            let mut process = self.connection.writer.lock().await;
            // Another caller's write may have failed the connection while
            // this one waited its turn; nothing has been sent yet.
            if !self.is_running() {
                return Err(RequestError::ConnectionClosed);
            }
            write_frame(process.as_mut(), encoded, &phase)
                .await
                .map_err(pipe_refused)
        });
        let watchdog = Box::pin(watch_for_write_abandonment(seams, deadline, control));
        let outcome = match futures_util::future::select(write, watchdog).await {
            Either::Left((result, _)) => {
                if control.write_cancelled() {
                    Err(RequestError::Cancelled)
                } else if deadline.expired(seams.clock) {
                    Err(RequestError::TimedOut)
                } else {
                    result
                }
            }
            Either::Right((error, _)) => Err(error),
        };
        hold.release();
        WriteOutcome {
            phase: phase.get(),
            result: outcome,
        }
    }

    async fn read_and_route(
        &self,
        seams: DispatcherSeams<'_>,
        frames: &mut FrameReader<NewlineFraming>,
        routes: Routes<'_>,
        owner_request_id: Option<u64>,
    ) -> Result<(), RequestError> {
        let max_frame_bytes = self.table().max_frame_bytes;
        let frame = frames.next_frame(max_frame_bytes).await?;
        self.route_frame(seams, frames, frame, routes, true, owner_request_id)
            .await
    }

    async fn route_frame(
        &self,
        seams: DispatcherSeams<'_>,
        frames: &mut FrameReader<NewlineFraming>,
        frame: String,
        routes: Routes<'_>,
        allow_server_request: bool,
        owner_request_id: Option<u64>,
    ) -> Result<(), RequestError> {
        let parsed: Value = match serde_json::from_str(&frame) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.table().rejected_output = Some(RejectedOutput::new(&frame));
                return Err(RequestError::Frame(crate::stdio::FrameError::InvalidJson));
            }
        };
        let inbound = match classify_inbound(&parsed) {
            Ok(inbound) => inbound,
            Err(error) => {
                let mut table = self.table();
                let Some(request_id) = pending_reply_id(&table, &parsed) else {
                    return Err(error.into());
                };
                table.rejected_output = Some(RejectedOutput::new(&frame));
                table.finish(request_id, Err(error.into()));
                return Ok(());
            }
        };
        match inbound {
            Inbound::Response(ResponseId::Text(_)) => Ok(()),
            Inbound::Response(ResponseId::Integer(request_id)) => {
                let waited_on = self
                    .table()
                    .pending
                    .get(&request_id)
                    .is_some_and(|pending| pending.inbox.is_some());
                // A request its own caller waits on is shown to that caller's
                // watcher when the caller collects it.
                if !waited_on && routes.responses.is_some_and(|watcher| watcher.watch(&parsed).is_err()) {
                    self.table().finish(request_id, Err(RequestError::ObserverRefused));
                    return Ok(());
                }
                let too_large = {
                    let mut table = self.table();
                    let Some(pending) = table.pending.get(&request_id) else {
                        return Ok(());
                    };
                    if frame.len() > pending.max_frame_bytes {
                        table.finish(request_id, Err(RequestError::ResponseFrameTooLarge));
                        table.fail_connection(RequestError::ResponseFrameTooLarge);
                        true
                    } else {
                        table.finish(request_id, Ok(frame));
                        false
                    }
                };
                if too_large {
                    self.terminate().await;
                }
                Ok(())
            }
            Inbound::Progress(event) => {
                let ProgressToken::Integer(request_id) = event.token else {
                    return Ok(());
                };
                let route_here = {
                    let mut table = self.table();
                    let Some(pending) = table.pending.get_mut(&request_id) else {
                        return Ok(());
                    };
                    if let Some(inbox) = pending.inbox.as_mut() {
                        inbox.progress.push(event.value.clone());
                        pending.wake();
                        false
                    } else {
                        true
                    }
                };
                if route_here && let Some(progress) = routes.progress {
                    progress.report(request_id, &event.value);
                }
                Ok(())
            }
            Inbound::Notification(_) => {
                if let Some(sink) = routes.notifications {
                    sink.notify(&parsed);
                }
                Ok(())
            }
            Inbound::Cancelled(request_id) => {
                let mut table = self.table();
                let subscription = table
                    .pending
                    .get(&request_id)
                    .is_some_and(|pending| pending.purpose == RequestPurpose::Subscription);
                if subscription {
                    table.finish(request_id, Err(RequestError::RequestCancelled));
                }
                Ok(())
            }
            Inbound::Request { id, method: "ping" } => {
                self.answer_server_ping(seams, id).await;
                Ok(())
            }
            Inbound::Request { id, .. } => {
                // Stdio carries nothing that says which outstanding request a
                // question is about, so it is answered by the routes of
                // whoever is reading, as it was when only one request could
                // be outstanding.
                if !allow_server_request {
                    self.answer_server_request(seams, id, INTERNAL_ERROR, "Server request busy")
                        .await;
                    return Ok(());
                }
                let Some(router) = routes.server_requests else {
                    self.answer_server_request(seams, id, METHOD_NOT_FOUND, "Method not found")
                        .await;
                    return Ok(());
                };
                let owner_answered = |dispatcher: &Self| {
                    owner_request_id
                        .is_some_and(|owner| dispatcher.table().finished.get(&owner).is_some_and(Result::is_ok))
                };
                let answered = match crate::legacy_streamable_http::ServerRequestWait::new(router, frame.clone()) {
                    Ok(mut waiting) => {
                        let answered = loop {
                            let max_frame_bytes = self.table().max_frame_bytes;
                            let read = Box::pin(async {
                                frames.next_frame(max_frame_bytes).await.map_err(RequestError::from)
                            });
                            let next = match futures_util::future::select(waiting.answer.as_mut(), read).await {
                                Either::Left((result, _)) => break result,
                                Either::Right((result, _)) => match result {
                                    Ok(frame) => frame,
                                    Err(RequestError::ConnectionClosed) if owner_answered(self) => {
                                        break waiting.answer.as_mut().await;
                                    }
                                    Err(error) => return Err(error),
                                },
                            };
                            if !waiting.cancel_from(&next) {
                                Box::pin(self.route_frame(seams, frames, next, routes, false, owner_request_id))
                                    .await?;
                                let failed = owner_request_id.and_then(|owner| {
                                    self.table()
                                        .finished
                                        .get(&owner)
                                        .and_then(|answer| answer.as_ref().err().copied())
                                });
                                if let Some(error) = failed {
                                    return Err(error);
                                }
                            }
                        };
                        if waiting.was_cancelled() {
                            return Ok(());
                        }
                        answered
                    }
                    Err(refusal) => Err(refusal),
                };
                match answered {
                    Ok(Some(answer)) => {
                        let _ = self
                            .send_notification(seams, &answer, SERVER_REQUEST_WRITE_TIMEOUT)
                            .await;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        self.answer_server_request(seams, id, INTERNAL_ERROR, "Server request failed")
                            .await;
                    }
                }
                Ok(())
            }
        }
    }

    async fn answer_server_ping(&self, seams: DispatcherSeams<'_>, id: &Value) {
        let body = result_response(id, &Value::Object(serde_json::Map::new()));
        let _ = self.send_notification(seams, &body, SERVER_REQUEST_WRITE_TIMEOUT).await;
    }

    async fn answer_server_request(&self, seams: DispatcherSeams<'_>, id: &Value, code: i64, message: &str) {
        let body = error_response(id, code, message);
        let _ = self.send_notification(seams, &body, SERVER_REQUEST_WRITE_TIMEOUT).await;
    }
}

/// Shows a collected answer to the watcher of the caller that asked for it.
fn watch_answer(frame: &str, routes: Routes<'_>) -> Result<(), RequestError> {
    let Some(watcher) = routes.responses else {
        return Ok(());
    };
    let parsed: Value =
        serde_json::from_str(frame).map_err(|_| RequestError::Frame(crate::stdio::FrameError::InvalidJson))?;
    watcher.watch(&parsed).map_err(|_| RequestError::ObserverRefused)
}

/// The pending request a frame that is not valid JSON-RPC is a reply to.
///
/// Only an object with no method and the id of a request still waiting
/// names one; anything else is not a reply this connection can place.
fn pending_reply_id(table: &Table, parsed: &Value) -> Option<u64> {
    let object = parsed.as_object()?;
    if object.contains_key("method") {
        return None;
    }
    let id = object.get("id")?.as_u64()?;
    table.pending.contains_key(&id).then_some(id)
}

fn pipe_refused(_: ProcessError) -> RequestError {
    RequestError::StdinClosed
}

async fn watch_for_abandonment(
    seams: DispatcherSeams<'_>,
    deadline: Deadline,
    control: &RequestControl<'_>,
) -> RequestError {
    loop {
        if control.wait_cancelled() {
            return RequestError::Cancelled;
        }
        if request_deadline_expired(seams.clock, deadline, control.deadline_gate) {
            return RequestError::TimedOut;
        }
        seams.timer.sleep(REQUEST_POLL).await;
    }
}

async fn watch_for_write_abandonment(
    seams: DispatcherSeams<'_>,
    deadline: Deadline,
    control: &RequestControl<'_>,
) -> RequestError {
    loop {
        if control.write_cancelled() {
            return RequestError::Cancelled;
        }
        if deadline.expired(seams.clock) {
            return RequestError::TimedOut;
        }
        seams.timer.sleep(REQUEST_POLL).await;
    }
}

/// Releases the right to publish however the write ends.
struct PrecommitHold<'call> {
    precommit: Option<&'call mut dyn PrecommitHandle>,
}

impl PrecommitHold<'_> {
    async fn acquire(&mut self) -> Result<(), RequestError> {
        let Some(precommit) = self.precommit.as_deref_mut() else {
            return Ok(());
        };
        precommit
            .acquire_now()
            .await
            .map_err(|_| RequestError::PrecommitRefused)
    }

    fn release(&mut self) {
        if let Some(precommit) = self.precommit.as_deref_mut() {
            precommit.release_now();
        }
    }
}

impl Drop for PrecommitHold<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests;
