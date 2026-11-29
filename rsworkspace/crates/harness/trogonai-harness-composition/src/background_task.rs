//! A cancellable-by-join background computation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    #[must_use]
    pub fn spawn(work: impl FnOnce() -> T + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            done: AtomicBool::new(false),
            result: Mutex::new(None),
        });
        let shared_for_thread = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("trogonai-background-task".to_owned())
            .spawn(move || {
                let value = work();
                *shared_for_thread
                    .result
                    .lock()
                    .expect("background task result poisoned") = Some(value);
                shared_for_thread.done.store(true, Ordering::Release);
            })
            .expect("spawning a background task thread");
        Self {
            shared,
            thread: Some(thread),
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
        let value = self
            .shared
            .result
            .lock()
            .expect("background task result poisoned")
            .take();
        match value {
            Some(value) => Ok(value),
            None => Err(self),
        }
    }

    /// Blocks until the task finishes, then returns its result.
    pub fn join(mut self) -> T {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.shared
            .result
            .lock()
            .expect("background task result poisoned")
            .take()
            .expect("background task thread completed without publishing a result")
    }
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
