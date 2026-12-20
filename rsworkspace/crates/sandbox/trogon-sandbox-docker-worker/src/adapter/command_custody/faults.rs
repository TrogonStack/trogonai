use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use tokio::sync::oneshot;

/// What the next write does instead of its ordinary behavior.
pub(in crate::adapter) enum Fault {
    Pass,
    Conflict,
    Fail,
    /// The write lands, but its caller only sees an error.
    LoseReply,
    /// The write reports that it was reached, and proceeds once it is resumed.
    Hold {
        reached: oneshot::Sender<()>,
        resume: oneshot::Receiver<()>,
    },
}

impl Fault {
    pub(in crate::adapter) fn hold() -> (Self, oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, wait) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        (Self::Hold { reached, resume }, wait, release)
    }
}

/// Scripted faults in front of the real store's writes.
#[derive(Default)]
pub(in crate::adapter) struct Faults(Mutex<VecDeque<Fault>>);

impl Faults {
    pub(in crate::adapter) fn script(&self, faults: impl IntoIterator<Item = Fault>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend(faults);
    }

    /// The fault of this write, after any hold has ended.
    pub(super) async fn next(&self) -> Fault {
        let fault = self.0.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
        match fault {
            Some(Fault::Hold { reached, resume }) => {
                let _ = reached.send(());
                let _ = resume.await;
                Fault::Pass
            }
            Some(fault) => fault,
            None => Fault::Pass,
        }
    }
}
