use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};
use trogon_sandbox_wasmkernel_protocol::{Exited, Frame, RequestId, WorkerMessage};

use crate::host::HostError;
use crate::host::run_table::RunTable;

/// A command the host runs. Dropped before its end, it is killed.
pub(crate) struct HostRun<S> {
    pub(super) id: RequestId,
    pub(super) started: oneshot::Receiver<u32>,
    pub(super) ended: oneshot::Receiver<(S, Result<Exited, HostError>)>,
    pub(super) table: Arc<RunTable>,
    pub(super) outgoing: mpsc::Sender<Frame<WorkerMessage>>,
}

impl<S> HostRun<S> {
    pub(crate) fn id(&self) -> RequestId {
        self.id
    }

    /// The command's process in the guest once it has one. `None` when it ended without: [`HostRun::ended`] says why.
    /// Called once.
    pub(crate) async fn started(&mut self) -> Option<u32> {
        (&mut self.started).await.ok()
    }

    /// What the command printed and how it ended. Called once.
    pub(crate) async fn ended(&mut self) -> Result<(S, Result<Exited, HostError>), HostError> {
        (&mut self.ended).await.map_err(|_| HostError::Gone)
    }
}

impl<S> Drop for HostRun<S> {
    fn drop(&mut self) {
        if self.table.leave(self.id)
            && let Ok(kill) = Frame::new(WorkerMessage::Kill { id: self.id }, Vec::new())
        {
            // With no room in the queue the command runs on to its time limit.
            let _ = self.outgoing.try_send(kill);
        }
    }
}
