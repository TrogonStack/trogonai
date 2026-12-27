use tokio::sync::oneshot;
use trogon_sandbox_wasmkernel_protocol::{Exited, HostMessage};

use crate::host::{HostError, OutputSink};

/// Takes the replies to one run as the host sends them.
pub(crate) trait TakeReplies: Send {
    fn take(&mut self, message: HostMessage, payload: &[u8]);
    /// Nothing more comes, because `error` ended the host or the wait for it.
    fn fail(&mut self, error: HostError);
}

/// Keeps a run's output and tells whoever waits when it started and how it ended.
pub(crate) struct RunReplies<S> {
    pub(super) output: Option<S>,
    pub(super) started: Option<oneshot::Sender<u32>>,
    pub(super) ended: Option<oneshot::Sender<(S, Result<Exited, HostError>)>>,
}

impl<S: OutputSink> RunReplies<S> {
    fn end(&mut self, end: Result<Exited, HostError>) {
        self.started.take();
        if let Some((output, ended)) = self.output.take().zip(self.ended.take()) {
            // Whoever started the run may have given up on it.
            let _ = ended.send((output, end));
        }
    }
}

impl<S: OutputSink> TakeReplies for RunReplies<S> {
    fn take(&mut self, message: HostMessage, payload: &[u8]) {
        match message {
            HostMessage::Started { pid, .. } => {
                if let Some(started) = self.started.take() {
                    let _ = started.send(pid);
                }
            }
            HostMessage::Output { stream, .. } => {
                if let Some(output) = &mut self.output {
                    output.push(stream, payload);
                }
            }
            HostMessage::Exited(exited) => self.end(Ok(exited)),
            HostMessage::Error { code, message, .. } => self.end(Err(HostError::Failed { code, message })),
            _ => self.end(Err(HostError::OutOfTurn)),
        }
    }

    fn fail(&mut self, error: HostError) {
        self.end(Err(error));
    }
}
