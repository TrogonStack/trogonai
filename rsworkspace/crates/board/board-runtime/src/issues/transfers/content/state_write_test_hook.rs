use std::sync::{Arc, Mutex};

use tokio::sync::{Barrier, Semaphore, mpsc};

pub(super) struct Hook {
    pub(super) issue: String,
    pub(super) observed: Barrier,
    pub(super) release: Semaphore,
    pub(super) arrived: mpsc::UnboundedSender<()>,
}

static HOOK: Mutex<Option<Arc<Hook>>> = Mutex::new(None);

pub(super) fn set(hook: Option<Arc<Hook>>) {
    *HOOK.lock().unwrap() = hook;
}

pub(super) fn get() -> Option<Arc<Hook>> {
    HOOK.lock().unwrap().clone()
}
