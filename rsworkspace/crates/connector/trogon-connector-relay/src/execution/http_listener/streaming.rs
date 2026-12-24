//! Provisional data is visible immediately. A clean end of the chunked
//! response proves that the relay also confirmed the terminal receipt.
use super::{AsyncWrite, AsyncWriteExt, IngressDeadline, IngressResponse, io, write_response};
use crate::execution::http_admission::ResponseMode;
use futures::{FutureExt, future::FusedFuture};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy)]
pub(in crate::execution) struct Deadlines {
    pub(in crate::execution) buffered: IngressDeadline,
    pub(in crate::execution) stream: IngressDeadline,
}

impl Deadlines {
    fn delivery(self, mode: ResponseMode) -> IngressDeadline {
        match mode {
            ResponseMode::Pending => self.buffered,
            ResponseMode::ModelStream => self.stream,
            // A verified stream can turn out to be finite only after the
            // ordinary deadline. Never restart either clock at classification.
            ResponseMode::Buffered(at) if at >= self.buffered.instant() => self.stream,
            ResponseMode::Buffered(_) if self.stream.instant() < self.buffered.instant() => self.stream,
            ResponseMode::Buffered(_) => self.buffered,
        }
    }
}

pub(in crate::execution) async fn forward<S: AsyncWrite + Unpin>(
    socket: S,
    receiver: mpsc::Receiver<Vec<u8>>,
    handle: impl Future<Output = IngressResponse>,
    mut mode: watch::Receiver<ResponseMode>,
    deadlines: Deadlines,
    method: &str,
    max_headers: usize,
) -> io::Result<()> {
    let mut handle = std::pin::pin!(handle.fuse());
    {
        let response_mode = mode.clone();
        let forwarding = async {
            let mut socket = socket;
            let (response, written) = tokio::join!(handle.as_mut(), pump(&mut socket, receiver, max_headers));
            let written = written?;
            if written == 0 && response.streamed_bytes.is_none() {
                let until = deadlines.delivery(*response_mode.borrow());
                return write_response(&mut socket, &response, method, until, max_headers).await;
            }
            if written == 0 || response.streamed_bytes != Some(written) {
                // Never write a failure response or a clean EOF into an open stream.
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            socket.write_all(b"0\r\n\r\n").await?;
            socket.flush().await?;
            socket.shutdown().await
        };
        tokio::pin!(forwarding);
        loop {
            let until = deadlines.delivery(*mode.borrow_and_update());
            tokio::select! {
                biased;
                Ok(()) = mode.changed() => continue,
                () = tokio::time::sleep_until(until.instant()) => break,
                result = &mut forwarding => return result,
            }
        }
    }
    // Dropping the socket and receiver stops delivery and any unfinished
    // provider transfer. A dispatched operation still owns its journal write.
    let dispatched = *mode.borrow() != ResponseMode::Pending;
    if dispatched && !handle.is_terminated() && !deadlines.stream.is_elapsed() {
        let _ = tokio::time::timeout_at(deadlines.stream.instant(), handle).await;
    }
    Err(io::ErrorKind::TimedOut.into())
}

async fn pump<S: AsyncWrite + Unpin>(
    socket: &mut S,
    mut receiver: mpsc::Receiver<Vec<u8>>,
    max_headers: usize,
) -> io::Result<u64> {
    let head = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-store\r\ntrogon-connection-response: upstream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
    let mut written = 0u64;
    while let Some(chunk) = receiver.recv().await {
        if chunk.is_empty() || head.len() > max_headers.saturating_add(super::RESPONSE_HEAD_SLACK) {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        if written == 0 {
            socket.write_all(head).await?;
        }
        socket.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await?;
        socket.write_all(&chunk).await?;
        socket.write_all(b"\r\n").await?;
        socket.flush().await?;
        written = written
            .checked_add(chunk.len() as u64)
            .ok_or(io::ErrorKind::InvalidData)?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests;
