//! Asking an operation in progress to stop.

use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

#[derive(Debug, Default)]
struct CancelState {
    flag: Arc<AtomicBool>,
    waiters: Mutex<Vec<Waker>>,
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
        let waiters = self
            .0
            .waiters
            .lock()
            .map(|mut waiters| std::mem::take(&mut *waiters))
            .unwrap_or_default();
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
        poll_fn(|context| {
            if self.is_cancelled() {
                return Poll::Ready(());
            }
            let Ok(mut waiters) = self.0.waiters.lock() else {
                return Poll::Ready(());
            };
            if self.is_cancelled() {
                return Poll::Ready(());
            }
            if !waiters.iter().any(|waiter| waiter.will_wake(context.waker())) {
                waiters.push(context.waker().clone());
            }
            Poll::Pending
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_cancels_every_copy_of_itself() {
        let token = CancelToken::new();
        let held_elsewhere = token.clone();

        assert!(!held_elsewhere.is_cancelled());
        token.cancel();
        assert!(
            held_elsewhere.is_cancelled(),
            "the two ends have to be the same flag or nobody is listening"
        );
    }

    #[test]
    fn an_operation_nobody_can_cancel_is_a_token_nobody_kept() {
        assert!(!CancelToken::new().is_cancelled());
    }

    #[test]
    fn a_token_from_an_existing_flag_reads_that_same_flag() {
        let flag = Arc::new(AtomicBool::new(false));
        let token = CancelToken::from_flag(Arc::clone(&flag));

        flag.store(true, Ordering::Release);

        assert!(
            token.is_cancelled(),
            "the token has to be the caller's flag, not a copy of it"
        );
    }

    #[test]
    fn cancellation_wakes_every_waiting_copy() {
        let token = CancelToken::new();
        let first = token.clone();
        let second = token.clone();
        let first_waiter = std::thread::spawn(move || futures_executor::block_on(first.cancelled()));
        let second_waiter = std::thread::spawn(move || futures_executor::block_on(second.cancelled()));

        token.cancel();

        first_waiter.join().expect("first waiter");
        second_waiter.join().expect("second waiter");
    }
}
