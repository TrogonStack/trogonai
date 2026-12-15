//! Holds a [`crate::Store::claim`] each time it is about to share its key or reserve it again, so a
//! test can move the reservation between those steps.

use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

pub(crate) struct Pause {
    identity: String,
    /// Signalled each time the claim reaches a step and waits there.
    pub(crate) reached: Notify,
    /// Lets the held claim take its step.
    pub(crate) resume: Notify,
}

static ARMED: Mutex<Vec<Arc<Pause>>> = Mutex::new(Vec::new());

/// Holds every step of claims on `identity` until the returned guard is dropped.
pub(crate) fn arm(identity: &str) -> Armed {
    let pause = Arc::new(Pause {
        identity: identity.to_owned(),
        reached: Notify::new(),
        resume: Notify::new(),
    });
    ARMED.lock().unwrap().push(pause.clone());
    Armed(pause)
}

pub(crate) struct Armed(Arc<Pause>);

impl std::ops::Deref for Armed {
    type Target = Pause;

    fn deref(&self) -> &Pause {
        &self.0
    }
}

impl Drop for Armed {
    fn drop(&mut self) {
        ARMED.lock().unwrap().retain(|pause| !Arc::ptr_eq(pause, &self.0));
    }
}

/// Waits at the pause armed for `identity`, if any, until the test resumes it.
pub(crate) async fn wait(identity: &str) {
    let armed = ARMED
        .lock()
        .unwrap()
        .iter()
        .find(|pause| pause.identity == identity)
        .cloned();
    if let Some(pause) = armed {
        pause.reached.notify_one();
        pause.resume.notified().await;
    }
}
