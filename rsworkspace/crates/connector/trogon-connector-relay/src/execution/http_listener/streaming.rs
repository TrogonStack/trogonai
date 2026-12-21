//! Provisional data is visible immediately. A clean end of the chunked
//! response proves that the relay also confirmed the terminal receipt.
use super::{AsyncWrite, AsyncWriteExt, IngressDeadline, IngressResponse, io};
use crate::execution::http_admission::ResponseMode;
use tokio::sync::{mpsc, watch};

pub(super) async fn forward<S: AsyncWrite + Unpin>(
    socket: &mut S,
    receiver: mpsc::Receiver<Vec<u8>>,
    handle: impl Future<Output = IngressResponse>,
    mut mode: watch::Receiver<ResponseMode>,
    deadline: IngressDeadline,
    stream_deadline: IngressDeadline,
    max_headers: usize,
) -> io::Result<Option<IngressResponse>> {
    let forwarding = async {
        let (response, written) = tokio::join!(handle, pump(socket, receiver, max_headers));
        let written = written?;
        if written == 0 && response.streamed_bytes.is_none() {
            // Pre-dispatch denials and finite requests keep their ordinary response.
            return Ok(Some(response));
        }
        if written == 0 || response.streamed_bytes != Some(written) {
            // Never write a failure response or a clean EOF into an open stream.
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        socket.write_all(b"0\r\n\r\n").await?;
        socket.flush().await?;
        socket.shutdown().await?;
        Ok(None)
    };
    tokio::pin!(forwarding);
    loop {
        let until = match *mode.borrow_and_update() {
            ResponseMode::Buffered => deadline,
            ResponseMode::ModelStream => stream_deadline,
        };
        tokio::select! {
            biased;
            Ok(()) = mode.changed() => continue,
            () = tokio::time::sleep_until(until.instant()) => return Err(io::ErrorKind::TimedOut.into()),
            result = &mut forwarding => return result,
        }
    }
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
