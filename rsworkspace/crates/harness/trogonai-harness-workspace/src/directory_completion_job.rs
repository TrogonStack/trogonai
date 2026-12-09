//! Background directory listing for the inline file picker.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use trogonai_harness_host::{CancelToken, FileSystem};

use crate::completion::{CompletionError, PathCompleter};
use crate::file_index::{CandidateKind, MatchSpan};
use crate::root::WorkspaceRoot;

mod constants;
pub use constants::DIRECTORY_COMPLETION_CAPACITY;

/// What the picker should say about a directory lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DirectoryCompletionStatus {
    /// Results are still being fetched.
    #[default]
    Loading,
    /// Rows are ready to show.
    Ready,
    /// The lookup succeeded with no matches.
    Empty,
    /// The lookup could not be completed.
    Unavailable,
}

/// One ranked answer staged for the file picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryCompletionRow {
    /// The path as it would be written back into the line.
    pub path: String,
    /// Whether it names a file or a directory.
    pub kind: CandidateKind,
    /// The stretches of the path the query matched.
    pub matched_spans: Vec<MatchSpan>,
}

/// Borrowed row inputs for [`DirectoryCompletionRows::copy`].
#[derive(Debug, Clone, Copy)]
pub struct DirectoryCompletionRowRef<'a> {
    /// The path being ranked.
    pub path: &'a str,
    /// Whether it names a file or a directory.
    pub kind: CandidateKind,
    /// The stretches of the path the query matched.
    pub matched_spans: &'a [MatchSpan],
}

/// Owned directory completion rows independent of worker scratch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryCompletionRows {
    results: Vec<DirectoryCompletionRow>,
}

impl DirectoryCompletionRows {
    /// Copies `source` into independently owned storage.
    ///
    /// # Errors
    ///
    /// Returns [`DirectoryCompletionRowsError::NoSpaceLeft`] when `source`
    /// exceeds [`DIRECTORY_COMPLETION_CAPACITY`].
    pub fn copy(source: &[DirectoryCompletionRowRef<'_>]) -> Result<Self, DirectoryCompletionRowsError> {
        if source.len() > DIRECTORY_COMPLETION_CAPACITY {
            return Err(DirectoryCompletionRowsError::NoSpaceLeft);
        }
        Ok(Self {
            results: source
                .iter()
                .map(|item| DirectoryCompletionRow {
                    path: item.path.to_owned(),
                    kind: item.kind,
                    matched_spans: item.matched_spans.to_vec(),
                })
                .collect(),
        })
    }

    /// The copied rows.
    #[must_use]
    pub fn results(&self) -> &[DirectoryCompletionRow] {
        &self.results
    }
}

/// Why [`DirectoryCompletionRows::copy`] refused a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryCompletionRowsError {
    /// The batch exceeds bounded storage.
    #[error("directory completion rows exceed bounded storage")]
    NoSpaceLeft,
}

/// State the directory completion scheduler may read and update.
///
/// `FileCompletionState` in `trogonai-harness-input` will implement this trait from a higher
/// composition crate once directory-request wiring is exposed there. Keeping the
/// trait here avoids a dependency cycle with `trogonai-harness-input`.
pub trait DirectoryCompletionBinding {
    /// Whether an `@` path query is active and not served from the index.
    fn directory_completion_eligible(&self) -> bool;

    /// The in-flight directory request id, if any.
    fn directory_request(&self) -> Option<u64>;

    /// Records which directory request owns the binding.
    fn set_directory_request(&mut self, id: Option<u64>);

    /// Marks the lookup dirty after abandoning directory work.
    fn mark_lookup_dirty(&mut self);

    /// Identity facts copied when a request was scheduled.
    fn binding_identity(&self) -> DirectoryCompletionIdentity;

    /// Stages directory lookup output without presenting it.
    fn stage_directory_lookup(&mut self, status: DirectoryCompletionStatus, rows: Option<DirectoryCompletionRows>);

    /// The workspace scope epoch carried into staged revisions.
    fn scope_epoch(&self) -> u64;
}

/// Value-only identity of one directory completion request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryCompletionIdentity {
    /// Which query episode owns the request.
    pub episode: u64,
    /// Which workspace scope produced the query.
    pub scope_epoch: u64,
    /// Cursor offset inside the `@` token.
    pub at_offset: usize,
    /// First byte of the `@` token.
    pub token_start: usize,
    /// First byte after the replace range.
    pub replace_end: usize,
    /// Whether the query was quoted.
    pub quoted: bool,
    /// Raw query bytes as typed.
    pub raw: Vec<u8>,
    /// Lookup query bytes after decoding.
    pub query: Vec<u8>,
}

impl DirectoryCompletionIdentity {
    fn matches(&self, binding: &dyn DirectoryCompletionBinding, request_id: u64) -> bool {
        binding.directory_completion_eligible()
            && binding.directory_request() == Some(request_id)
            && self == &binding.binding_identity()
    }
}

/// Why spawning a directory worker failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryCompletionSpawnError {
    /// The platform refused to start a worker thread.
    #[error("directory completion worker could not be spawned")]
    ThreadQuotaExceeded,
}

/// Why a directory lookup stopped before staging rows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryCompletionFailureError {
    /// The parent directory could not be listed.
    #[error("the directory being completed cannot be listed")]
    PathUnavailable,
    /// A complete inventory exceeds the directory acquisition budget.
    #[error("the directory exceeds the path completion acquisition limit")]
    AcquisitionLimit,
    /// The worker was abandoned before it finished.
    #[error("path completion was cancelled")]
    Cancelled,
    /// Owned row storage could not be allocated.
    #[error("directory completion rows exceed bounded storage")]
    OutOfMemory,
    /// The worker thread could not be started.
    #[error("directory completion worker could not be spawned")]
    SpawnFailed,
}

impl From<CompletionError> for DirectoryCompletionFailureError {
    fn from(error: CompletionError) -> Self {
        match error {
            CompletionError::PathUnavailable => Self::PathUnavailable,
            CompletionError::AcquisitionLimit => Self::AcquisitionLimit,
            CompletionError::Cancelled => Self::Cancelled,
        }
    }
}

impl From<DirectoryCompletionRowsError> for DirectoryCompletionFailureError {
    fn from(_: DirectoryCompletionRowsError) -> Self {
        Self::OutOfMemory
    }
}

#[derive(Debug, Clone)]
struct DirectoryCompletionRequest {
    id: u64,
    identity: DirectoryCompletionIdentity,
    root: String,
    home: Option<String>,
}

impl DirectoryCompletionRequest {
    fn copy(id: u64, binding: &dyn DirectoryCompletionBinding, root: &str, home: Option<&str>) -> Self {
        Self {
            id,
            identity: binding.binding_identity(),
            root: root.to_owned(),
            home: home.map(str::to_owned),
        }
    }
}

#[derive(Debug)]
struct TaskState {
    request: DirectoryCompletionRequest,
    done: AtomicBool,
    cancel: CancelToken,
    abandoned: bool,
    rows: Option<DirectoryCompletionRows>,
    failure: Option<DirectoryCompletionFailureError>,
}

/// Locks a task's shared state, recovering it from a panicked holder the same
/// way [`crate::runtime::SharedWorkspace::lock`] does.
fn lock_task(state: &Mutex<TaskState>) -> MutexGuard<'_, TaskState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

struct RunningTask {
    state: Arc<Mutex<TaskState>>,
    thread: Option<JoinHandle<()>>,
}

impl RunningTask {
    fn stop(&mut self) {
        let mut inner = lock_task(&self.state);
        if !inner.abandoned {
            inner.abandoned = true;
            inner.cancel.cancel();
        }
    }

    fn join(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    fn is_done(&self) -> bool {
        lock_task(&self.state).done.load(Ordering::Acquire)
    }

    fn matches(&self, binding: &dyn DirectoryCompletionBinding) -> bool {
        let inner = lock_task(&self.state);
        inner.request.identity.matches(binding, inner.request.id)
    }

    #[cfg(test)]
    fn request_id(&self) -> u64 {
        lock_task(&self.state).request.id
    }

    fn harvest(&mut self, binding: &mut dyn DirectoryCompletionBinding) {
        let mut inner = lock_task(&self.state);
        if inner.abandoned || !inner.request.identity.matches(binding, inner.request.id) {
            return;
        }
        if let Some(failure) = inner.failure.take() {
            DirectoryCompletionJob::fail(binding, inner.request.id, failure);
            return;
        }
        if let Some(rows) = inner.rows.take() {
            let refs: Vec<DirectoryCompletionRowRef<'_>> = rows
                .results()
                .iter()
                .map(|item| DirectoryCompletionRowRef {
                    path: item.path.as_str(),
                    kind: item.kind,
                    matched_spans: &item.matched_spans,
                })
                .collect();
            match DirectoryCompletionRows::copy(&refs) {
                Ok(owned) => {
                    let status = if owned.results().is_empty() {
                        DirectoryCompletionStatus::Empty
                    } else {
                        DirectoryCompletionStatus::Ready
                    };
                    binding.set_directory_request(None);
                    binding.stage_directory_lookup(status, Some(owned));
                }
                Err(error) => {
                    DirectoryCompletionJob::fail(
                        binding,
                        inner.request.id,
                        DirectoryCompletionFailureError::from(error),
                    );
                }
            }
        }
    }
}

type DirectoryCompletionSpawner =
    fn(DirectoryCompletionRequest, Arc<dyn FileSystem>) -> Result<RunningTask, DirectoryCompletionSpawnError>;

fn lookup_directory(
    request: &DirectoryCompletionRequest,
    files: &Arc<dyn FileSystem>,
    cancel: &CancelToken,
) -> Result<DirectoryCompletionRows, DirectoryCompletionFailureError> {
    let root = WorkspaceRoot::new(&request.root).map_err(|_| DirectoryCompletionFailureError::PathUnavailable)?;
    let mut completer = PathCompleter::new(Arc::clone(files));
    if let Some(home) = &request.home {
        completer = completer.with_home(home);
    }
    let query =
        std::str::from_utf8(&request.identity.query).map_err(|_| DirectoryCompletionFailureError::PathUnavailable)?;
    let found = futures_executor::block_on(completer.complete_cancellable(
        &root,
        query,
        DIRECTORY_COMPLETION_CAPACITY,
        cancel,
    ))?;
    if cancel.is_cancelled() {
        return Err(DirectoryCompletionFailureError::Cancelled);
    }
    let refs: Vec<DirectoryCompletionRowRef<'_>> = found
        .iter()
        .map(|item| DirectoryCompletionRowRef {
            path: item.path.as_str(),
            kind: item.kind,
            matched_spans: &item.matched_spans,
        })
        .collect();
    DirectoryCompletionRows::copy(&refs).map_err(DirectoryCompletionFailureError::from)
}

fn default_spawner(
    request: DirectoryCompletionRequest,
    files: Arc<dyn FileSystem>,
) -> Result<RunningTask, DirectoryCompletionSpawnError> {
    let state = Arc::new(Mutex::new(TaskState {
        request,
        done: AtomicBool::new(false),
        cancel: CancelToken::new(),
        abandoned: false,
        rows: None,
        failure: None,
    }));
    let worker_state = Arc::clone(&state);
    let worker_files = Arc::clone(&files);
    let thread = thread::Builder::new()
        .name("directory-completion".into())
        .spawn(move || {
            let (cancel, request) = {
                let inner = lock_task(&worker_state);
                (inner.cancel.clone(), inner.request.clone())
            };
            let outcome = lookup_directory(&request, &worker_files, &cancel);
            let mut inner = lock_task(&worker_state);
            match outcome {
                Ok(rows) => {
                    if inner.cancel.is_cancelled() {
                        inner.failure = Some(DirectoryCompletionFailureError::Cancelled);
                    } else {
                        inner.rows = Some(rows);
                    }
                }
                Err(failure) => inner.failure = Some(failure),
            }
            inner.done.store(true, Ordering::Release);
        })
        .map_err(|_| DirectoryCompletionSpawnError::ThreadQuotaExceeded)?;
    Ok(RunningTask {
        state,
        thread: Some(thread),
    })
}

/// Main-owned bounded scheduler for path-shaped file picker queries.
///
/// Workers never borrow editor, workspace, or index data beyond the copied
/// request. Call [`Self::stop`] before dropping when a worker may still be live.
pub struct DirectoryCompletionJob {
    files: Arc<dyn FileSystem>,
    task: Option<RunningTask>,
    pending: Option<DirectoryCompletionRequest>,
    next_request: u64,
    spawner: DirectoryCompletionSpawner,
}

impl DirectoryCompletionJob {
    /// Creates a job that spawns platform worker threads.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self {
            files,
            task: None,
            pending: None,
            next_request: 1,
            spawner: default_spawner,
        }
    }

    /// Abandons in-flight and pending directory work without joining.
    pub fn stop(&mut self, _binding: &mut dyn DirectoryCompletionBinding) {
        if let Some(task) = self.task.as_mut() {
            task.stop();
        }
        self.drop_pending();
    }

    /// Abandons work on ingress, owner, and scope changes without joining.
    pub fn reconcile(&mut self, binding: &mut dyn DirectoryCompletionBinding, eligible: bool) {
        if let Some(task) = self.task.as_mut()
            && (!eligible || !task.matches(binding))
        {
            task.stop();
        }
        if let Some(request) = self.pending.as_ref()
            && (!eligible || !request.identity.matches(binding, request.id))
        {
            self.drop_pending();
        }
        if !eligible && binding.directory_request().is_some() {
            binding.set_directory_request(None);
            binding.mark_lookup_dirty();
        }
    }

    /// Schedules directory listing for the current non-indexed picker binding.
    pub fn schedule(&mut self, binding: &mut dyn DirectoryCompletionBinding, root: &str, home: Option<&str>) {
        let id = self.next_request;
        self.next_request = self.next_request.wrapping_add(1);
        binding.set_directory_request(Some(id));
        self.reconcile(binding, true);
        binding.stage_directory_lookup(DirectoryCompletionStatus::Loading, None);
        let request = DirectoryCompletionRequest::copy(id, binding, root, home);
        if self.task.is_some() {
            self.pending = Some(request);
        } else if let Err(DirectoryCompletionSpawnError::ThreadQuotaExceeded) = self.start(request) {
            Self::fail(binding, id, DirectoryCompletionFailureError::SpawnFailed);
        }
    }

    /// Reaps a published worker, stages bounded output, and starts any pending request.
    ///
    /// Returns whether a finished worker was joined.
    pub fn harvest(&mut self, binding: &mut dyn DirectoryCompletionBinding, eligible: bool) -> bool {
        self.reconcile(binding, eligible);
        let Some(mut finished) = self.task.take() else {
            return false;
        };
        if !finished.is_done() {
            self.task = Some(finished);
            return false;
        }
        finished.harvest(binding);
        finished.join();
        if let Some(request) = self.pending.take() {
            let id = request.id;
            if let Err(DirectoryCompletionSpawnError::ThreadQuotaExceeded) = self.start(request) {
                Self::fail(binding, id, DirectoryCompletionFailureError::SpawnFailed);
            }
        }
        true
    }

    /// Returns the next request id the scheduler would assign.
    #[must_use]
    pub fn next_request_id(&self) -> u64 {
        self.next_request
    }

    fn drop_pending(&mut self) {
        self.pending = None;
    }

    fn start(&mut self, request: DirectoryCompletionRequest) -> Result<(), DirectoryCompletionSpawnError> {
        assert!(self.task.is_none());
        self.task = Some((self.spawner)(request, Arc::clone(&self.files))?);
        Ok(())
    }

    fn fail(binding: &mut dyn DirectoryCompletionBinding, id: u64, failure: DirectoryCompletionFailureError) {
        let _ = failure;
        if binding.directory_request() != Some(id) {
            return;
        }
        binding.set_directory_request(None);
        binding.stage_directory_lookup(DirectoryCompletionStatus::Unavailable, None);
    }
}

impl Drop for DirectoryCompletionJob {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.join();
        }
    }
}

#[cfg(test)]
mod tests;
