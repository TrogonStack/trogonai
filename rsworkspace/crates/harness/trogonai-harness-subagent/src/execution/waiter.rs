//! Waiting for one child's run to end.

use std::future::poll_fn;
use std::pin::pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Poll, Waker};
use std::time::Duration;

use trogonai_harness_host::Timer;
use trogonai_harness_types::SessionId;

/// What waiting for a child came back for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChildWaitResult {
    /// The child's run ended.
    Signaled,
    /// The wait ran out first, which says nothing about the run.
    TimedOut,
}

/// Whether the run has ended, and who to tell when it does.
#[derive(Debug, Default)]
struct Signal {
    /// Whether the run has ended.
    raised: bool,
    /// Every task waiting on the run, since clones of one waiter can wait at once.
    waiting: Vec<Waker>,
}

/// A caller waiting for one child's run to end.
///
/// Sticky: a signal that lands before anyone waits is still there to be found,
/// so a caller that registers, asks for the run and then waits cannot miss the
/// answer in between. It stays raised afterwards, which is what makes a second
/// wait on a child that has already finished return at once rather than wait
/// out its whole timeout.
#[derive(Debug, Clone)]
pub struct ChildWaiter {
    /// Whose run this is waiting for.
    child_id: SessionId,
    /// The state every clone of this waiter shares.
    signal: Arc<Mutex<Signal>>,
}

impl ChildWaiter {
    /// A waiter for one child's run, which has not been signalled.
    #[must_use]
    pub fn for_child(child_id: SessionId) -> Self {
        Self {
            child_id,
            signal: Arc::new(Mutex::new(Signal::default())),
        }
    }

    /// Whose run this waits for, which is what an owner filters on.
    #[must_use]
    pub const fn child_id(&self) -> &SessionId {
        &self.child_id
    }

    /// Says the run has ended, waking whoever is waiting on it.
    pub fn signal(&self) {
        Self::raise(&self.signal);
    }

    /// Says the run behind this shared state has ended.
    ///
    /// Taken by state rather than by waiter so that an owner holding only a
    /// weak handle can say it without reconstructing the waiter around it.
    fn raise(signal: &Mutex<Signal>) {
        let waiting = {
            let mut signal = lock_signal(signal);
            signal.raised = true;
            std::mem::take(&mut signal.waiting)
        };
        for waker in waiting {
            waker.wake();
        }
    }

    /// Whether the run has been said to have ended.
    #[must_use]
    pub fn is_signaled(&self) -> bool {
        self.locked().raised
    }

    /// Waits up to `within` for the run to end.
    ///
    /// Answers [`ChildWaitResult::TimedOut`] when the wait runs out, so the
    /// caller keeps deciding whether it still wants to wait at all.
    pub async fn wait(&self, timer: &dyn Timer, within: Duration) -> ChildWaitResult {
        let mut sleeping = pin!(timer.sleep(within));
        poll_fn(|context| {
            if self.raised_or_watched(context.waker()) {
                return Poll::Ready(ChildWaitResult::Signaled);
            }
            match sleeping.as_mut().poll(context) {
                Poll::Ready(()) => Poll::Ready(ChildWaitResult::TimedOut),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }

    /// Whether the run has ended, and if it has not, who to wake when it does.
    fn raised_or_watched(&self, waker: &Waker) -> bool {
        let mut signal = self.locked();
        if signal.raised {
            return true;
        }
        if !signal.waiting.iter().any(|watching| watching.will_wake(waker)) {
            signal.waiting.push(waker.clone());
        }
        false
    }

    /// The shared state, which only a panic while holding it could lose.
    fn locked(&self) -> std::sync::MutexGuard<'_, Signal> {
        lock_signal(&self.signal)
    }
}

/// A child's signal, which only a panic while holding it could lose.
#[expect(
    clippy::expect_used,
    reason = "a poisoned signal means another thread already panicked mid-update"
)]
fn lock_signal(signal: &Mutex<Signal>) -> std::sync::MutexGuard<'_, Signal> {
    signal.lock().expect("nothing panics holding a child's signal")
}

/// The waiters an owner has been asked to tell when a run ends.
///
/// Each is held weakly. A waiter lives on its caller's side of the
/// registration, so dropping it is how a caller stops waiting, and a
/// registration whose waiter is gone is let go of the next time the list is
/// walked, whether that walk is a signal, a registration, or a removal. A
/// caller that registers in a loop and never unregisters therefore holds the
/// list to the waiters it is actually still holding.
#[derive(Debug, Default)]
pub struct ChildWaiters {
    /// Who to tell, while they are still there to tell.
    registered: Vec<Registration>,
}

/// One waiter, held weakly, and whose run it waits for.
#[derive(Debug)]
struct Registration {
    /// Whose run this waiter waits for.
    child_id: SessionId,
    /// The waiter's shared state, for as long as the waiter is held.
    signal: Weak<Mutex<Signal>>,
}

impl ChildWaiters {
    /// An owner's waiters, before any have asked to be told.
    #[must_use]
    pub const fn new() -> Self {
        Self { registered: Vec::new() }
    }

    /// How many waiters are registered, counting any whose waiter has since
    /// been dropped and not yet walked past.
    #[must_use]
    pub fn len(&self) -> usize {
        self.registered.len()
    }

    /// Whether nobody is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.registered.is_empty()
    }

    /// Takes a waiter, which is asking to be told when its child's run ends.
    pub fn register(&mut self, waiter: &ChildWaiter) {
        self.forget_dropped();
        if self.position_of(waiter).is_some() {
            return;
        }
        self.registered.push(Registration {
            child_id: waiter.child_id.clone(),
            signal: Arc::downgrade(&waiter.signal),
        });
    }

    /// Lets go of one waiter before it is dropped.
    ///
    /// Answers whether it was registered.
    pub fn remove(&mut self, waiter: &ChildWaiter) -> bool {
        self.forget_dropped();
        match self.position_of(waiter) {
            Some(index) => {
                self.registered.swap_remove(index);
                true
            }
            None => false,
        }
    }

    /// Tells one child's waiters, or every waiter, that the run has ended.
    ///
    /// Reading the list is also when waiters nobody holds any more are let go
    /// of, so a caller that never unregistered leaves nothing behind.
    pub fn signal(&mut self, child_id: Option<&SessionId>) {
        self.registered.retain(|registration| {
            let Some(signal) = registration.signal.upgrade() else {
                return false;
            };
            if child_id.is_none_or(|expected| &registration.child_id == expected) {
                ChildWaiter::raise(&signal);
            }
            true
        });
    }

    /// Lets go of every registration whose waiter nobody holds any more.
    ///
    /// Walking the list is cheap next to what the walkers already do, and doing
    /// it on the way in is what keeps a caller that registers on every pass of a
    /// retry loop from paying for the passes that came before.
    fn forget_dropped(&mut self) {
        self.registered
            .retain(|registration| registration.signal.strong_count() > 0);
    }

    /// Where this waiter sits, if it is registered.
    ///
    /// Only meaningful once the dropped registrations are gone: a waiter that
    /// nobody holds leaves an address behind that a later waiter may be given.
    fn position_of(&self, waiter: &ChildWaiter) -> Option<usize> {
        self.registered
            .iter()
            .position(|registration| std::ptr::eq(registration.signal.as_ptr(), Arc::as_ptr(&waiter.signal)))
    }
}

#[cfg(test)]
mod tests;
