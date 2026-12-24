use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

pub(crate) fn request_stop() {
    STOP.store(true, Ordering::Relaxed);
}

pub(crate) fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}
