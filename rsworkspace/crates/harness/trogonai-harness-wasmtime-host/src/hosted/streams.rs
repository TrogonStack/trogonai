//! The client's two streams, passed through unchanged and read on the way.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, empty, sink};
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};

use super::admission::{Admission, Lines};

struct Watched<S> {
    stream: S,
    lines: Lines,
    admission: Arc<Admission>,
}

/// The guest reads the connection once. A second stream would split frames
/// between two readers, so it is empty.
pub(super) struct ClientInput<R>(Mutex<Option<Watched<R>>>);

/// The guest writes the connection once; see [`ClientInput`].
pub(super) struct ClientOutput<W>(Mutex<Option<Watched<W>>>);

impl<R> ClientInput<R> {
    pub(super) fn new(stream: R, admission: Arc<Admission>) -> Self {
        Self(Mutex::new(Some(Watched {
            stream,
            lines: Lines::default(),
            admission,
        })))
    }
}

impl<W> ClientOutput<W> {
    pub(super) fn new(stream: W, admission: Arc<Admission>) -> Self {
        Self(Mutex::new(Some(Watched {
            stream,
            lines: Lines::default(),
            admission,
        })))
    }
}

impl<R> IsTerminal for ClientInput<R> {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl<W> IsTerminal for ClientOutput<W> {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl<R: AsyncRead + Send + Sync + Unpin + 'static> StdinStream for ClientInput<R> {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        match self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            Some(watched) => Box::new(watched),
            None => Box::new(empty()),
        }
    }
}

impl<W: AsyncWrite + Send + Sync + Unpin + 'static> StdoutStream for ClientOutput<W> {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        match self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            Some(watched) => Box::new(watched),
            None => Box::new(sink()),
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Watched<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let Self {
            stream,
            lines,
            admission,
        } = &mut *self;
        let before = buffer.filled().len();
        ready!(Pin::new(stream).poll_read(cx, buffer))?;
        lines.feed(&buffer.filled()[before..], |line| {
            if let Some(line) = line {
                admission.client_sent(line);
            }
        });
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Watched<W> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let Self {
            stream,
            lines,
            admission,
        } = &mut *self;
        let written = ready!(Pin::new(stream).poll_write(cx, bytes))?;
        lines.feed(&bytes[..written], |line| match line {
            Some(line) => admission.guest_sent(line),
            None => admission.guest_sent_unreadable(),
        });
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
