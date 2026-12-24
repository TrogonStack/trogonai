//! Transactional ownership of the MCP runtime used by an application.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use trogonai_harness_mcp::health::StartupDecision;

/// The accepted result of preparing a candidate runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedCandidate {
    /// The candidate's generation, when a runtime was loaded.
    pub generation: Option<u64>,
    /// Whether startup is ready or degraded.
    pub health: StartupDecision,
    /// Why a blocked candidate must not replace the current runtime.
    pub required_failure: Option<String>,
}

impl PreparedCandidate {
    /// An accepted candidate and the health it published.
    #[must_use]
    pub const fn accepted(generation: Option<u64>, health: StartupDecision) -> Self {
        Self {
            generation,
            health,
            required_failure: None,
        }
    }

    /// A candidate rejected because a required server is unavailable.
    #[must_use]
    pub fn blocked(message: impl Into<String>) -> Self {
        Self {
            generation: None,
            health: StartupDecision::Blocked,
            required_failure: Some(message.into()),
        }
    }
}

/// What a completed reload did to the published runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The candidate, including no configured runtime, was published.
    Published {
        /// The new runtime's generation, or `None` when configuration is empty.
        generation: Option<u64>,
        /// The accepted candidate's startup health.
        health: StartupDecision,
    },
    /// The old runtime was retained because a required candidate failed.
    RetainedRequiredFailure(String),
}

/// The one result returned by a completed background reload.
#[derive(Debug)]
pub enum ReloadCompletion<E> {
    /// Loading and evaluation completed normally.
    Outcome(ReloadOutcome),
    /// Loading or evaluation failed.
    Failed(E),
}

struct RuntimeEntry<R> {
    runtime: Mutex<Option<R>>,
    active: AtomicUsize,
    retiring: AtomicBool,
    returned: Condvar,
}

impl<R> RuntimeEntry<R> {
    fn new(runtime: R) -> Self {
        Self {
            runtime: Mutex::new(Some(runtime)),
            active: AtomicUsize::new(0),
            retiring: AtomicBool::new(false),
            returned: Condvar::new(),
        }
    }

    fn acquire(self: &Arc<Self>) -> Option<Lease<R>> {
        if self.retiring.load(Ordering::Acquire) {
            return None;
        }
        self.active.fetch_add(1, Ordering::AcqRel);
        if self.retiring.load(Ordering::Acquire) {
            self.release();
            return None;
        }
        Some(Lease {
            entry: Arc::clone(self),
        })
    }

    fn release(&self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.returned.notify_all();
        }
    }

    #[expect(clippy::expect_used, reason = "a published runtime is retired exactly once")]
    fn retire_and_take(&self) -> R {
        self.retiring.store(true, Ordering::Release);
        let mut runtime = lock(&self.runtime);
        while self.active.load(Ordering::Acquire) != 0 {
            runtime = self
                .returned
                .wait(runtime)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        runtime.take().expect("a published runtime is retired exactly once")
    }
}

/// The right to use the currently published runtime.
///
/// Dropping the lease returns it. Replacement waits for every outstanding
/// lease before disposing the retired runtime.
pub struct Lease<R> {
    entry: Arc<RuntimeEntry<R>>,
}

impl<R> Lease<R> {
    /// Runs a read against the leased runtime.
    #[expect(
        clippy::expect_used,
        reason = "retiring waits for every lease to return, so a live lease always sees its runtime"
    )]
    pub fn read<T>(&self, read: impl FnOnce(&R) -> T) -> T {
        let runtime = lock(&self.entry.runtime);
        read(runtime.as_ref().expect("a lease keeps its runtime from being retired"))
    }

    /// Runs an exclusive operation against the leased runtime.
    #[expect(
        clippy::expect_used,
        reason = "retiring waits for every lease to return, so a live lease always sees its runtime"
    )]
    pub fn write<T>(&self, write: impl FnOnce(&mut R) -> T) -> T {
        let mut runtime = lock(&self.entry.runtime);
        write(runtime.as_mut().expect("a lease keeps its runtime from being retired"))
    }
}

impl<R> Drop for Lease<R> {
    fn drop(&mut self) {
        self.entry.release();
    }
}

impl<R> fmt::Debug for Lease<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Lease")
            .field("active", &self.entry.active.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

struct PendingReload<E> {
    id: u64,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    result: Arc<Mutex<Option<ReloadCompletion<E>>>>,
    thread: Option<JoinHandle<()>>,
}

struct Inner<R, E> {
    runtime: Option<Arc<RuntimeEntry<R>>>,
    pending: Option<PendingReload<E>>,
}

impl<R, E> Default for Inner<R, E> {
    fn default() -> Self {
        Self {
            runtime: None,
            pending: None,
        }
    }
}

struct Shared<R, E> {
    inner: Mutex<Inner<R, E>>,
    next_reload_id: AtomicU64,
    dispose: Arc<dyn Fn(R) + Send + Sync>,
}

/// The application's published MCP runtime and any reload preparing its
/// replacement.
pub struct State<R, E> {
    shared: Arc<Shared<R, E>>,
}

impl<R, E> State<R, E> {
    /// An empty state that disposes retired runtimes with `dispose`.
    #[must_use]
    pub fn new(dispose: impl Fn(R) + Send + Sync + 'static) -> Self {
        Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner::default()),
                next_reload_id: AtomicU64::new(1),
                dispose: Arc::new(dispose),
            }),
        }
    }

    /// Installs the runtime loaded during application startup.
    ///
    /// # Panics
    ///
    /// Panics if startup tries to install a second initial runtime.
    pub fn install_initial(&self, runtime: Option<R>) {
        let mut inner = lock(&self.shared.inner);
        assert!(inner.runtime.is_none(), "initial runtime already installed");
        inner.runtime = runtime.map(|runtime| Arc::new(RuntimeEntry::new(runtime)));
    }

    /// Takes a lease on the current runtime, when one exists and is not
    /// retiring.
    #[must_use]
    pub fn acquire(&self) -> Option<Lease<R>> {
        let runtime = lock(&self.shared.inner).runtime.clone()?;
        runtime.acquire()
    }

    /// Loads, prepares, and transactionally publishes one candidate.
    ///
    /// A load or preparation error leaves the current runtime untouched. A
    /// blocked candidate is disposed and reports why the current runtime was
    /// retained. An empty candidate is an accepted publication that removes
    /// the current runtime.
    pub fn reload<L, P>(&self, loader: L, prepare: P) -> Result<ReloadOutcome, E>
    where
        L: FnOnce(&AtomicBool) -> Result<Option<R>, E>,
        P: FnOnce(&mut R, &AtomicBool) -> Result<PreparedCandidate, E>,
    {
        let cancel = AtomicBool::new(false);
        reload_and_publish(&self.shared, None, &cancel, loader, prepare)
    }
}

impl<R, E> State<R, E>
where
    R: Send + 'static,
    E: Send + 'static,
{
    /// Starts a reload and returns without waiting for it.
    ///
    /// A reload already in progress is cancelled and joined before the new
    /// one is installed. Loaders and preparation code must observe the supplied
    /// cancellation flag while doing blocking work.
    pub fn begin_reload<L, P>(&self, loader: L, prepare: P)
    where
        L: FnOnce(&AtomicBool) -> Result<Option<R>, E> + Send + 'static,
        P: FnOnce(&mut R, &AtomicBool) -> Result<PreparedCandidate, E> + Send + 'static,
    {
        self.cancel_pending_reload();

        let id = self.shared.next_reload_id.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        {
            let mut inner = lock(&self.shared.inner);
            inner.pending = Some(PendingReload {
                id,
                cancel: Arc::clone(&cancel),
                done: Arc::clone(&done),
                result: Arc::clone(&result),
                thread: None,
            });
        }

        let shared = Arc::clone(&self.shared);
        let thread = thread::spawn(move || {
            let completion = reload_and_publish(&shared, Some(id), &cancel, loader, prepare).map_or_else(
                |error| Some(ReloadCompletion::Failed(error)),
                |outcome| Some(ReloadCompletion::Outcome(outcome)),
            );
            if !cancel.load(Ordering::Acquire) {
                *lock(&result) = completion;
            }
            done.store(true, Ordering::Release);
        });

        let mut inner = lock(&self.shared.inner);
        if let Some(pending) = inner.pending.as_mut().filter(|pending| pending.id == id) {
            pending.thread = Some(thread);
        } else {
            drop(inner);
            join_reload_worker(thread);
        }
    }

    /// Takes the completed background result exactly once.
    ///
    /// A reload that is still running, or one cancelled by a replacement,
    /// answers `None`.
    pub fn take_reload_completion(&self) -> Option<ReloadCompletion<E>> {
        let mut pending = {
            let mut inner = lock(&self.shared.inner);
            inner.pending.take_if(|current| current.done.load(Ordering::Acquire))?
        };
        join(&mut pending);
        lock(&pending.result).take()
    }

    fn cancel_pending_reload(&self) {
        let pending = {
            let mut inner = lock(&self.shared.inner);
            let pending = inner.pending.take();
            if let Some(pending) = pending.as_ref() {
                pending.cancel.store(true, Ordering::Release);
            }
            pending
        };
        if let Some(mut pending) = pending {
            join(&mut pending);
        }
    }
}

impl<R, E> Drop for State<R, E> {
    fn drop(&mut self) {
        let (runtime, pending) = {
            let mut inner = lock(&self.shared.inner);
            if let Some(pending) = inner.pending.as_ref() {
                pending.cancel.store(true, Ordering::Release);
            }
            (inner.runtime.take(), inner.pending.take())
        };
        if let Some(mut pending) = pending {
            join(&mut pending);
        }
        if let Some(runtime) = runtime {
            dispose_entry(&self.shared.dispose, runtime);
        }
    }
}

fn reload_and_publish<R, E, L, P>(
    shared: &Arc<Shared<R, E>>,
    pending_id: Option<u64>,
    cancel: &AtomicBool,
    loader: L,
    prepare: P,
) -> Result<ReloadOutcome, E>
where
    L: FnOnce(&AtomicBool) -> Result<Option<R>, E>,
    P: FnOnce(&mut R, &AtomicBool) -> Result<PreparedCandidate, E>,
{
    let candidate = loader(cancel)?;
    if cancel.load(Ordering::Acquire) {
        if let Some(runtime) = candidate {
            (shared.dispose)(runtime);
        }
        return Ok(ReloadOutcome::RetainedRequiredFailure(String::new()));
    }

    let (candidate, prepared) = match candidate {
        Some(mut runtime) => match prepare(&mut runtime, cancel) {
            Ok(prepared) => (Some(runtime), prepared),
            Err(error) => {
                (shared.dispose)(runtime);
                return Err(error);
            }
        },
        None => (None, PreparedCandidate::accepted(None, StartupDecision::Ready)),
    };
    if let Some(failure) = prepared.required_failure {
        if let Some(runtime) = candidate {
            (shared.dispose)(runtime);
        }
        return Ok(ReloadOutcome::RetainedRequiredFailure(failure));
    }

    if cancel.load(Ordering::Acquire) {
        if let Some(runtime) = candidate {
            (shared.dispose)(runtime);
        }
        return Ok(ReloadOutcome::RetainedRequiredFailure(String::new()));
    }

    let next = candidate.map(|runtime| Arc::new(RuntimeEntry::new(runtime)));
    let previous = {
        let mut inner = lock(&shared.inner);
        let still_current = pending_id.is_none()
            || inner
                .pending
                .as_ref()
                .is_some_and(|pending| Some(pending.id) == pending_id);
        if cancel.load(Ordering::Acquire) || !still_current {
            drop(inner);
            if let Some(runtime) = next {
                dispose_entry(&shared.dispose, runtime);
            }
            return Ok(ReloadOutcome::RetainedRequiredFailure(String::new()));
        }
        std::mem::replace(&mut inner.runtime, next)
    };
    if let Some(runtime) = previous {
        dispose_entry(&shared.dispose, runtime);
    }
    Ok(ReloadOutcome::Published {
        generation: prepared.generation,
        health: prepared.health,
    })
}

fn dispose_entry<R>(dispose: &Arc<dyn Fn(R) + Send + Sync>, entry: Arc<RuntimeEntry<R>>) {
    dispose(entry.retire_and_take());
}

fn join<E>(pending: &mut PendingReload<E>) {
    if let Some(thread) = pending.thread.take() {
        join_reload_worker(thread);
    }
}

/// Waits for a reload worker, and carries on its panic if it had one.
fn join_reload_worker(thread: JoinHandle<()>) {
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests;
