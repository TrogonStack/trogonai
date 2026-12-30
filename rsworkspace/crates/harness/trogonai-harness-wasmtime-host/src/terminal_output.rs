//! A terminal command lives only as long as the reader of its output.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures_util::future::BoxFuture;
use tokio::sync::mpsc;
use trogonai_harness_host::{PipelineStream, ProcessError};
use wasmtime::StoreContextMut;
use wasmtime::component::{Destination, StreamProducer, StreamResult};

use crate::core::trogonstack::trogonai::host_tools::{ToolError, ToolResult};
use crate::terminal::trogonstack::trogonai::terminal_host::CommandEvent;

type Invocation = BoxFuture<'static, Result<ToolResult, ToolError>>;

// Scope the writer to polls of one admitted invocation. No background task
// may keep the pipeline alive when the guest closes its stream.
tokio::task_local! {
    static OUTPUT: LiveCapture;
}

#[derive(Clone)]
pub(crate) struct LiveCapture {
    writer: mpsc::Sender<CommandEvent>,
    remaining: usize,
    truncated: bool,
}

pub(crate) fn capture() -> Option<LiveCapture> {
    OUTPUT.try_with(Clone::clone).ok()
}

impl LiveCapture {
    pub(crate) async fn write(&mut self, stream: &PipelineStream, bytes: &[u8]) -> Result<(), ProcessError> {
        let truncated = bytes.len() > self.remaining;
        for piece in bytes[..bytes.len().min(self.remaining)].chunks(8192) {
            let event = match stream {
                PipelineStream::Stdout => CommandEvent::Stdout(piece.to_vec()),
                PipelineStream::Stderr => CommandEvent::Stderr(piece.to_vec()),
            };
            self.writer.send(event).await.map_err(|_| ProcessError::Cancelled)?;
            self.remaining -= piece.len();
        }
        if truncated && !self.truncated {
            self.writer
                .send(CommandEvent::Truncated)
                .await
                .map_err(|_| ProcessError::Cancelled)?;
            self.truncated = true;
        }
        Ok(())
    }
}

pub(crate) struct CommandOutput {
    call: Option<Invocation>,
    reader: mpsc::Receiver<CommandEvent>,
    completed: Option<Result<ToolResult, ToolError>>,
}

impl CommandOutput {
    pub(crate) fn new(limit: u64, call: Invocation) -> Self {
        let (writer, reader) = mpsc::channel(1);
        let capture = LiveCapture {
            writer,
            remaining: limit.min(64 * 1024) as usize,
            truncated: false,
        };
        Self {
            call: Some(Box::pin(OUTPUT.scope(capture, call))),
            reader,
            completed: None,
        }
    }

    fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<CommandEvent, ToolError>>> {
        if let Some(call) = self.call.as_mut()
            && let Poll::Ready(result) = call.as_mut().poll(cx)
        {
            self.call = None;
            self.completed = Some(result);
        }
        if let Ok(event) = self.reader.try_recv() {
            return Poll::Ready(Some(Ok(event)));
        }
        if self.call.is_some() {
            return Poll::Pending;
        }
        Poll::Ready(self.completed.take().map(|result| result.map(CommandEvent::Finished)))
    }
}

impl<D: 'static> StreamProducer<D> for CommandOutput {
    type Item = Result<CommandEvent, ToolError>;
    type Buffer = Option<Self::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if finish {
            self.call = None;
            self.completed = None;
            self.reader.close();
            return Poll::Ready(Ok(StreamResult::Cancelled));
        }
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        match self.poll_event(cx) {
            Poll::Ready(Some(item)) => {
                destination.set_buffer(Some(item));
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(None) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests;
