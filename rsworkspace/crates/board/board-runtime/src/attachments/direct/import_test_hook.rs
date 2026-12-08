//! Holds one legacy import between reading the retired ticket and appending it, so a test can
//! change the ticket while the import is in flight.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use tokio::sync::Barrier;

pub(crate) struct Hook {
    key: String,
    taken: AtomicBool,
    reached: Barrier,
    resume: Barrier,
}

impl Hook {
    pub(crate) fn new(key: &str) -> Arc<Self> {
        Arc::new(Self {
            key: key.to_owned(),
            taken: AtomicBool::new(false),
            reached: Barrier::new(2),
            resume: Barrier::new(2),
        })
    }

    /// The first import of `key` waits until the test resumes it; later imports pass through.
    pub(super) async fn hold(&self, key: &str) {
        if self.key == key && !self.taken.swap(true, Ordering::SeqCst) {
            self.reached.wait().await;
            self.resume.wait().await;
        }
    }

    /// Waits until the held import has read the legacy ticket.
    pub(crate) async fn reached(&self) {
        self.reached.wait().await;
    }

    /// Lets the held import append what it read.
    pub(crate) async fn resume(&self) {
        self.resume.wait().await;
    }
}

static HOOK: Mutex<Option<Arc<Hook>>> = Mutex::new(None);

pub(crate) fn set(hook: Option<Arc<Hook>>) {
    *HOOK.lock().unwrap() = hook;
}

pub(super) fn get() -> Option<Arc<Hook>> {
    HOOK.lock().unwrap().clone()
}
