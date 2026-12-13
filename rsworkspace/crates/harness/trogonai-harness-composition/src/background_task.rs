//! A cancellable-by-join background computation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

struct Shared<T> {
    done: AtomicBool,
    result: Mutex<Option<T>>,
}

/// A value being computed on a background OS thread.
pub struct BackgroundTask<T> {
    shared: Arc<Shared<T>>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> BackgroundTask<T> {
    /// Spawns `work` on a new OS thread.
    ///
    /// When the OS refuses a new thread, `work` runs here instead and the task
    /// comes back already finished, so the caller still gets its value.
    #[must_use]
    pub fn spawn(work: impl FnOnce() -> T + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            done: AtomicBool::new(false),
            result: Mutex::new(None),
        });
        let pending = Arc::new(Mutex::new(Some(work)));
        let shared_for_thread = Arc::clone(&shared);
        let pending_for_thread = Arc::clone(&pending);
        let spawned = std::thread::Builder::new()
            .name("trogonai-background-task".to_owned())
            .spawn(move || {
                let Some(work) = lock(&pending_for_thread).take() else {
                    return;
                };
                let value = work();
                *lock(&shared_for_thread.result) = Some(value);
                shared_for_thread.done.store(true, Ordering::Release);
            });
        match spawned {
            Ok(thread) => Self {
                shared,
                thread: Some(thread),
            },
            Err(_) => {
                let work = lock(&pending).take();
                if let Some(work) = work {
                    *lock(&shared.result) = Some(work());
                }
                shared.done.store(true, Ordering::Release);
                Self { shared, thread: None }
            }
        }
    }

    /// Wraps an already-available value as a finished task.
    ///
    /// Used where background threads are unavailable (wasm) or pointless,
    /// because the value was already on hand.
    #[must_use]
    pub fn ready(value: T) -> Self {
        Self {
            shared: Arc::new(Shared {
                done: AtomicBool::new(true),
                result: Mutex::new(Some(value)),
            }),
            thread: None,
        }
    }

    /// Whether the background computation has finished.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.shared.done.load(Ordering::Acquire)
    }

    /// Takes the result if the task has finished, consuming the task.
    ///
    /// Returns the task unchanged in `Err` when it is still running.
    pub fn try_take(mut self) -> Result<T, Self> {
        if !self.is_ready() {
            return Err(self);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let value = lock(&self.shared.result).take();
        match value {
            Some(value) => Ok(value),
            None => Err(self),
        }
    }

    /// Blocks until the task finishes, then returns its result.
    ///
    /// A panic in `work` is carried on into the caller, as it would have been
    /// had `work` run here.
    pub fn join(mut self) -> T {
        let finished = self.thread.take().map_or(Ok(()), JoinHandle::join);
        let value = lock(&self.shared.result).take();
        match (value, finished) {
            (Some(value), _) => value,
            (None, Err(payload)) => std::panic::resume_unwind(payload),
            (None, Ok(())) => {
                std::panic::resume_unwind(Box::new("background task thread completed without publishing a result"))
            }
        }
    }
}

/// The guarded value, even when a thread panicked while holding the lock:
/// every write here is a single assignment, so the value is never half-made.
fn lock<V>(mutex: &Mutex<V>) -> MutexGuard<'_, V> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<T> Drop for BackgroundTask<T> {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[path = "background_task_tests.rs"]
mod tests;
