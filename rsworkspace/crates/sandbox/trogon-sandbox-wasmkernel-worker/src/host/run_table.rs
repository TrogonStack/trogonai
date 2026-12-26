use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use trogon_sandbox_wasmkernel_protocol::{HostMessage, RequestId};

use crate::host::HostError;
use crate::host::run_replies::TakeReplies;

/// The runs a host has not finished.
#[derive(Default)]
pub(crate) struct RunTable(Mutex<Runs>);

#[derive(Default)]
struct Runs {
    replies: HashMap<RequestId, Box<dyn TakeReplies>>,
    last_id: u64,
    closed: bool,
}

impl RunTable {
    /// Takes a new id for a run, or `None` once the host is gone.
    pub(crate) fn enter(&self, replies: Box<dyn TakeReplies>) -> Option<RequestId> {
        let mut runs = self.runs();
        if runs.closed {
            return None;
        }
        runs.last_id += 1;
        let id = RequestId::new(runs.last_id);
        runs.replies.insert(id, replies);
        Some(id)
    }

    /// Hands a reply to its run. One for a run nobody waits for any more is dropped.
    pub(crate) fn take(&self, id: RequestId, message: HostMessage, payload: &[u8]) {
        let last = !matches!(message, HostMessage::Started { .. } | HostMessage::Output { .. });
        let mut runs = self.runs();
        if let Some(replies) = runs.replies.get_mut(&id) {
            replies.take(message, payload);
        }
        if last {
            runs.replies.remove(&id);
        }
    }

    /// Forgets a run. True when the host had not finished it.
    pub(crate) fn leave(&self, id: RequestId) -> bool {
        self.runs().replies.remove(&id).is_some()
    }

    /// Ends every run, because the host is gone.
    pub(crate) fn close(&self) {
        let mut runs = self.runs();
        runs.closed = true;
        for (_, mut replies) in runs.replies.drain() {
            replies.fail(HostError::Gone);
        }
    }

    fn runs(&self) -> MutexGuard<'_, Runs> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
