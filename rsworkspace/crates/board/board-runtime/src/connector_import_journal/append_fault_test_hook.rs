use std::sync::Mutex;

static HOOK: Mutex<Option<String>> = Mutex::new(None);

/// Arms one failure for the next import into `thread`, after its reservations and before its append.
pub(super) fn set(thread: Option<String>) {
    *HOOK.lock().unwrap() = thread;
}

/// Consumes the armed failure when it targets `thread`.
pub(super) fn take(thread: &str) -> bool {
    let mut armed = HOOK.lock().unwrap();
    if armed.as_deref() == Some(thread) {
        *armed = None;
        return true;
    }
    false
}
