//! Holds one connector write between its reservations and its Thread append, so a test can move the
//! Thread under it and force the append into a revision conflict.

use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

pub(crate) struct Pause {
    thread: String,
    /// Signalled once the write holds its reservations and waits before its append.
    pub(crate) reached: Notify,
    /// Lets the held write continue to its append.
    pub(crate) resume: Notify,
}

static ARMED: Mutex<Vec<Arc<Pause>>> = Mutex::new(Vec::new());

/// Arms one pause for the next connector write into `thread`.
pub(crate) fn arm(thread: &str) -> Arc<Pause> {
    let pause = Arc::new(Pause {
        thread: thread.to_owned(),
        reached: Notify::new(),
        resume: Notify::new(),
    });
    ARMED.lock().unwrap().push(pause.clone());
    pause
}

/// Consumes the pause armed for `thread`, if any, and waits there until the test resumes it.
pub(crate) async fn wait(thread: &str) {
    let armed = {
        let mut armed = ARMED.lock().unwrap();
        armed
            .iter()
            .position(|pause| pause.thread == thread)
            .map(|index| armed.swap_remove(index))
    };
    if let Some(pause) = armed {
        pause.reached.notify_one();
        pause.resume.notified().await;
    }
}
