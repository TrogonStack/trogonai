use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use trogon_sandbox_wasmkernel_protocol::{
    Frame, FrameError, FramePrefix, HostMessage, RequestId, RunRequest, WorkerMessage,
};

use crate::constants::QUEUED_REQUESTS;
use crate::host::run_replies::RunReplies;
use crate::host::run_table::RunTable;
use crate::host::{HostError, HostRun, OutputSink};

/// Sends commands to one host from any task and hands each its own replies.
#[derive(Clone)]
pub(crate) struct HostLink {
    outgoing: mpsc::Sender<Frame<WorkerMessage>>,
    table: Arc<RunTable>,
}

impl HostLink {
    /// Serves both streams until `stop`, which it cancels itself once the host sends no more replies.
    ///
    /// The host stops in the middle of a write when nobody reads, and then reports no command's end. So one task reads
    /// and does nothing it would have to wait for. Another writes, so a caller that goes away in the middle of a
    /// request leaves no half frame behind.
    pub(crate) fn serve(
        stdin: impl AsyncWrite + Send + Unpin + 'static,
        stdout: impl AsyncRead + Send + Unpin + 'static,
        stop: CancellationToken,
    ) -> Self {
        let (outgoing, queued) = mpsc::channel(QUEUED_REQUESTS);
        let table = Arc::new(RunTable::default());
        tokio::spawn(write_all(stdin, queued, stop.clone()));
        tokio::spawn({
            let table = table.clone();
            async move {
                read_all(stdout, &table).await;
                table.close();
                stop.cancel();
            }
        });
        Self { outgoing, table }
    }

    /// Runs a command whose output goes to `output`. `request` gets the id its run has.
    pub(crate) async fn run<S: OutputSink>(
        &self,
        request: impl FnOnce(RequestId) -> RunRequest,
        stdin: Vec<u8>,
        output: S,
    ) -> Result<HostRun<S>, HostError> {
        let (started, when_started) = oneshot::channel();
        let (ended, when_ended) = oneshot::channel();
        let replies = RunReplies {
            output: Some(output),
            started: Some(started),
            ended: Some(ended),
        };
        let id = self.table.enter(Box::new(replies)).ok_or(HostError::Gone)?;
        let run = HostRun {
            id,
            started: when_started,
            ended: when_ended,
            table: self.table.clone(),
            outgoing: self.outgoing.clone(),
        };
        self.send(WorkerMessage::Run(request(id)), stdin).await?;
        Ok(run)
    }

    /// Kills a command. A run that has ended ignores it.
    pub(crate) async fn kill(&self, id: RequestId) -> Result<(), HostError> {
        self.send(WorkerMessage::Kill { id }, Vec::new()).await
    }

    async fn send(&self, message: WorkerMessage, payload: Vec<u8>) -> Result<(), HostError> {
        let frame = Frame::new(message, payload)?;
        self.outgoing.send(frame).await.map_err(|_| HostError::Gone)
    }
}

/// Returning drops stdin, which ends the host.
async fn write_all(
    mut stdin: impl AsyncWrite + Unpin,
    mut queued: mpsc::Receiver<Frame<WorkerMessage>>,
    stop: CancellationToken,
) {
    let write = async {
        while let Some(frame) = queued.recv().await {
            if let Err(error) = write_frame(&mut stdin, &frame).await {
                tracing::debug!(%error, "a wasmkernel host no longer reads");
                return;
            }
        }
    };
    tokio::select! {
        () = write => {}
        () = stop.cancelled() => {}
    }
}

async fn read_all(mut stdout: impl AsyncRead + Unpin, table: &RunTable) {
    loop {
        match read_frame(&mut stdout).await {
            Ok(Some(frame)) => match replied_to(frame.message()) {
                Some(id) => {
                    let (message, payload) = frame.into_parts();
                    table.take(id, message, &payload);
                }
                None => tracing::warn!(message = ?frame.message(), "a wasmkernel host failed"),
            },
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "a wasmkernel host sent something that is no reply");
                return;
            }
        }
    }
}

fn replied_to(message: &HostMessage) -> Option<RequestId> {
    match message {
        HostMessage::Started { id, .. }
        | HostMessage::Output { id, .. }
        | HostMessage::File { id }
        | HostMessage::Written { id }
        | HostMessage::Saved { id, .. } => Some(*id),
        HostMessage::Exited(exited) => Some(exited.id),
        HostMessage::Error { id, .. } => *id,
        HostMessage::Hello { .. } | HostMessage::Ready { .. } => None,
    }
}

pub(super) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &Frame<WorkerMessage>,
) -> Result<(), FrameError> {
    writer.write_all(&frame.encode()?).await?;
    Ok(writer.flush().await?)
}

/// The host's next frame, or `None` when it closed the stream between two frames.
pub(super) async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<Frame<HostMessage>>, FrameError> {
    let mut prefix = [0; FramePrefix::BYTES];
    let mut have = 0;
    while let Some(rest) = prefix.get_mut(have..).filter(|rest| !rest.is_empty()) {
        match reader.read(rest).await? {
            0 if have == 0 => return Ok(None),
            0 => return Err(FrameError::CutShort),
            n => have += n,
        }
    }
    let prefix = FramePrefix::parse(prefix)?;
    let mut body = vec![0; prefix.body_bytes()];
    reader.read_exact(&mut body).await?;
    Frame::decode(prefix, body).map(Some)
}
