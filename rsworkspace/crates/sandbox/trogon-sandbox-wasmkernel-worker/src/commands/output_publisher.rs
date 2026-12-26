use async_nats::jetstream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use trogon_sandbox_contract::{CommandOutputChunk, ExecutionId, LeaseId, OutputStream};
use trogon_sandbox_protocol::{publish_command_exit, subjects};

use crate::constants::{PUBLISH_LIMIT, QUEUED_CHUNKS};

/// Publishes a command's output to its lease's evidence stream while it runs, and its exit after the last chunk.
///
/// A task of its own waits for the stream. A command that prints more than the queue holds before the stream takes it
/// is no longer streamed, so a reader sees where its output stops and no gap. Its reply still has the output.
pub(crate) struct OutputPublisher {
    execution_id: ExecutionId,
    chunks: Option<mpsc::Sender<CommandOutputChunk>>,
    published: JoinHandle<()>,
    ended: oneshot::Sender<Option<i32>>,
    next_stdout: u64,
    next_stderr: u64,
}

impl OutputPublisher {
    pub(crate) fn new(jetstream: jetstream::Context, lease: LeaseId, execution_id: ExecutionId) -> Self {
        let (chunks, queued) = mpsc::channel(QUEUED_CHUNKS);
        let (ended, exit_code) = oneshot::channel();
        let id = execution_id.clone();
        let published = tokio::spawn(async move {
            publish_all(&jetstream, &lease, &id, queued).await;
            // The queue also closes when the output comes too fast, and then the command still runs.
            let exit_code = exit_code.await.unwrap_or_default();
            if let Err(error) = publish_command_exit(&jetstream, &lease, &id, exit_code).await {
                tracing::warn!(%error, lease_id = %lease, execution_id = %id, "a command's exit was not published");
            }
        });
        Self {
            execution_id,
            chunks: Some(chunks),
            published,
            ended,
            next_stdout: 0,
            next_stderr: 0,
        }
    }

    pub(crate) fn offer(&mut self, stream: OutputStream, data: Vec<u8>) {
        let Some(chunks) = self.chunks.as_ref().filter(|_| !data.is_empty()) else {
            return;
        };
        let next = match stream {
            OutputStream::Stdout => &mut self.next_stdout,
            OutputStream::Stderr => &mut self.next_stderr,
        };
        let chunk = CommandOutputChunk {
            execution_id: self.execution_id.clone(),
            stream,
            seq: *next,
            data,
        };
        *next += 1;
        if chunks.try_send(chunk).is_err() {
            tracing::warn!(execution_id = %self.execution_id, "command output is no longer streamed as fast as it comes");
            self.chunks = None;
        }
    }

    /// Publishes the exit after what is queued. A slow stream does not hold up the command's reply for long.
    pub(crate) async fn finish(self, exit_code: Option<i32>) {
        drop(self.chunks);
        let _ = self.ended.send(exit_code);
        let _ = tokio::time::timeout(PUBLISH_LIMIT, self.published).await;
    }
}

/// Publishes chunks until the queue closes or one cannot be published.
async fn publish_all(
    jetstream: &jetstream::Context,
    lease: &LeaseId,
    id: &ExecutionId,
    mut queued: mpsc::Receiver<CommandOutputChunk>,
) {
    let subject = format!(
        "sandbox.evidence.{}.{}",
        lease.as_str(),
        subjects::evidence_command_suffix(id)
    );
    while let Some(chunk) = queued.recv().await {
        if let Err(error) = publish(jetstream, &subject, &chunk).await {
            tracing::warn!(%error, lease_id = %lease, execution_id = %id, "command output is no longer streamed");
            return;
        }
    }
}

async fn publish(jetstream: &jetstream::Context, subject: &str, chunk: &CommandOutputChunk) -> anyhow::Result<()> {
    let body = serde_json::to_vec(chunk)?;
    jetstream.publish(subject.to_owned(), body.into()).await?.await?;
    Ok(())
}
