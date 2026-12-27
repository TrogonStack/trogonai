use std::task::{Context, Poll};

use trogon_sandbox_contract::{OutputStream, OutputTruncation};
use trogon_sandbox_wasmkernel_protocol::{HostMessage, OutputLimit, RequestId};

use crate::worker_link::WorkerLink;

/// Passes one output stream of a run on to the worker up to its limit. Past it the stream is still read, so the
/// command does not stall on a full pipe.
pub(crate) struct OutputForwarder {
    id: RequestId,
    stream: OutputStream,
    reader: Option<wasmkernel_sandbox::OutputStream>,
    left: u64,
    truncated: OutputTruncation,
}

impl OutputForwarder {
    pub(crate) fn new(
        id: RequestId,
        stream: OutputStream,
        reader: Option<wasmkernel_sandbox::OutputStream>,
        limit: OutputLimit,
    ) -> Self {
        Self {
            id,
            stream,
            reader,
            left: limit.bytes(),
            truncated: OutputTruncation::Complete,
        }
    }

    /// Reads and sends at most one chunk. `Pending` when there is none now, `Ready` once the stream has ended or when
    /// there may be more.
    pub(crate) fn poll(&mut self, cx: &mut Context<'_>, chunk: &mut [u8], link: &WorkerLink) -> Poll<()> {
        let Some(reader) = &mut self.reader else {
            return Poll::Pending;
        };
        match reader.poll_read(cx, chunk) {
            // The end of the command says why a stream failed.
            Poll::Ready(Ok(0) | Err(_)) => self.reader = None,
            Poll::Ready(Ok(n)) => self.send(chunk.get(..n).unwrap_or_default(), link),
            Poll::Pending => return Poll::Pending,
        }
        Poll::Ready(())
    }

    fn send(&mut self, bytes: &[u8], link: &WorkerLink) {
        let keep = usize::try_from(self.left).unwrap_or(usize::MAX).min(bytes.len());
        if keep < bytes.len() {
            self.truncated = OutputTruncation::Truncated;
        }
        if keep > 0 {
            self.left -= keep as u64;
            let output = HostMessage::Output {
                id: self.id,
                stream: self.stream,
            };
            link.send_with(output, bytes.get(..keep).unwrap_or_default().to_vec());
        }
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.reader.is_none()
    }

    pub(crate) fn truncated(&self) -> OutputTruncation {
        self.truncated
    }
}
