//! Holds replies to one thread between observing its revision and appending, so tests can make
//! concurrent writers decide against the same revision.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use tokio::sync::Barrier;

pub(crate) struct Hook {
    thread: String,
    parties: usize,
    arrived: AtomicUsize,
    observed: Barrier,
}

impl Hook {
    pub(crate) fn new(thread: &str, parties: usize) -> Arc<Self> {
        Arc::new(Self {
            thread: thread.to_owned(),
            parties,
            arrived: AtomicUsize::new(0),
            observed: Barrier::new(parties),
        })
    }

    /// The first `parties` writers to `thread` wait for each other; later attempts pass through.
    pub(super) async fn hold(&self, thread: &str) {
        if self.thread == thread && self.arrived.fetch_add(1, Ordering::SeqCst) < self.parties {
            self.observed.wait().await;
        }
    }
}

static HOOK: Mutex<Option<Arc<Hook>>> = Mutex::new(None);

pub(crate) fn set(hook: Option<Arc<Hook>>) {
    *HOOK.lock().unwrap() = hook;
}

pub(super) fn get() -> Option<Arc<Hook>> {
    HOOK.lock().unwrap().clone()
}
