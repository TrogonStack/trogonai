#![allow(clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Waker};

use futures_executor::block_on;
use futures_util::task::noop_waker;

use super::*;
use crate::handoff::{ClaimRequest, RecoveryLimit, WorkerId};
use crate::journal::JournalId;
use crate::memory::{FixedClock, MemoryJournalStore};

/// A deadline that never arrives, so only the operation can end the wait.
struct StillTimer;

#[async_trait::async_trait]
impl Timer for StillTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }
}

#[derive(Default)]
struct Operation {
    polls: AtomicUsize,
    finished: Mutex<bool>,
    waker: Mutex<Option<Waker>>,
}

impl Operation {
    fn poll(&self, context: &Context<'_>) -> Poll<&'static str> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        *self.waker.lock().unwrap() = Some(context.waker().clone());
        if *self.finished.lock().unwrap() {
            Poll::Ready("finished")
        } else {
            Poll::Pending
        }
    }

    fn finish(&self) {
        *self.finished.lock().unwrap() = true;
        self.waker.lock().unwrap().take().unwrap().wake();
    }
}

#[test]
fn only_the_operations_own_wake_spends_authority_checks() {
    let store = MemoryJournalStore::default();
    let claim = block_on(store.claim(ClaimRequest {
        journal_id: JournalId::new("session").unwrap(),
        worker: WorkerId::new("worker").unwrap(),
        predecessor: None,
        deadline: UnixMillis::new(1_000),
        recovery_limit: RecoveryLimit::new(2).unwrap(),
    }))
    .unwrap();
    let wait = ClaimWait {
        clock: Arc::new(FixedClock::new()),
        timer: Arc::new(StillTimer),
        cancel: CancelToken::new(),
    };
    let operation = Operation::default();
    let mut retained = std::pin::pin!(retain_current(
        &store,
        &claim,
        &wait,
        std::future::poll_fn(|context| operation.poll(context)),
    ));
    let waker = noop_waker();
    let mut context = Context::from_waker(&waker);

    for _ in 0..10 {
        assert!(retained.as_mut().poll(&mut context).is_pending());
    }
    // The operation is polled only between two checks, so it counts them.
    assert_eq!(operation.polls.load(Ordering::SeqCst), 1);

    operation.finish();
    assert!(matches!(
        retained.as_mut().poll(&mut context),
        Poll::Ready(Ok("finished"))
    ));
    assert_eq!(operation.polls.load(Ordering::SeqCst), 2);
}
