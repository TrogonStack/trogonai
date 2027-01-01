//! Asking an operation in progress to stop.

use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;

use futures_util::task::AtomicWaker;

#[derive(Debug, Default)]
struct CancelState {
    flag: Arc<AtomicBool>,
    waiters: Mutex<Vec<Arc<AtomicWaker>>>,
}

struct Registration<'a> {
    state: &'a CancelState,
    waker: Arc<AtomicWaker>,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.state
            .waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|waiter| !Arc::ptr_eq(waiter, &self.waker));
    }
}

/// A cancellation request shared by every clone and able to wake async work.
///
/// Here not being cancellable is a token nobody holds the other end of, so the code that checks
/// it does not branch on whether it exists.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<CancelState>);

impl CancelToken {
    /// A token that has not been cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A token backed by a flag something else already holds.
    ///
    /// Lets a token be handed out that reads the same cancellation a caller
    /// tracks by its own `Arc<AtomicBool>`, rather than one that starts a new,
    /// disconnected flag.
    #[must_use]
    pub fn from_flag(flag: Arc<AtomicBool>) -> Self {
        Self(Arc::new(CancelState {
            flag,
            waiters: Mutex::new(Vec::new()),
        }))
    }

    /// The flag itself, for a callee that takes one rather than a token.
    #[must_use]
    pub fn as_flag(&self) -> &Arc<AtomicBool> {
        &self.0.flag
    }

    /// Asks whatever holds the other end to stop.
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::Release);
        let waiters = std::mem::take(&mut *self.0.waiters.lock().unwrap_or_else(PoisonError::into_inner));
        for waiter in waiters {
            waiter.wake();
        }
    }

    /// Whether cancellation has been asked for.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::Acquire)
    }

    /// Waits until cancellation is requested through this token or one of its
    /// clones.
    pub async fn cancelled(&self) {
        let registration = {
            let mut waiters = self.0.waiters.lock().unwrap_or_else(PoisonError::into_inner);
            if self.is_cancelled() {
                return;
            }
            let waker = Arc::new(AtomicWaker::new());
            waiters.push(Arc::clone(&waker));
            Registration { state: &self.0, waker }
        };
        poll_fn(|context| {
            registration.waker.register(context.waker());
            if self.is_cancelled() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests;
