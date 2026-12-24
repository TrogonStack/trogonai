//! Scripted input and captured output for built terminal acceptance.
use futures_util::task::AtomicWaker;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use trogonai_harness_wasmtime_host::NativeTerminalCapability;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::TerminalSize;
use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::terminal_host::{
    Background, Cursor, InputReadiness, Rgb, TerminalError,
};
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};
/// A paint is waited for, not timed: the bound only catches a hang.
const WAIT: Duration = crate::support::HANG_GUARD;

/// Admits complete JIT-heavy journeys without spending their interaction deadline waiting for capacity.
pub async fn terminal_journey_permit() -> tokio::sync::SemaphorePermit<'static> {
    static JOURNEYS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    JOURNEYS
        .acquire()
        .await
        .expect("terminal journey admission remains open")
}
/// What a person types, delivered to the guest as its terminal stdin.
#[derive(Clone, Default)]
pub struct Keys {
    state: Arc<KeysState>,
}

#[derive(Default)]
struct KeysState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    waker: AtomicWaker,
}

impl Keys {
    pub fn press(&self, bytes: &[u8]) {
        self.state
            .bytes
            .lock()
            .expect("key queue")
            .extend(bytes.iter().copied());
        self.state.waker.wake();
    }

    fn pending(&self) -> bool {
        !self.state.bytes.lock().expect("key queue").is_empty()
    }
}

impl IsTerminal for Keys {
    fn is_terminal(&self) -> bool {
        true
    }
}

impl StdinStream for Keys {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(KeysReader {
            state: Arc::clone(&self.state),
        })
    }
}

struct KeysReader {
    state: Arc<KeysState>,
}

impl AsyncRead for KeysReader {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read = |buffer: &mut ReadBuf<'_>| {
            let mut bytes = self.state.bytes.lock().expect("key queue");
            let count = bytes.len().min(buffer.remaining());
            if count > 0 {
                let chunk = bytes.drain(..count).collect::<Vec<_>>();
                buffer.put_slice(&chunk);
            }
            count
        };
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.state.waker.register(context.waker());
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

/// Everything the guest painted, as its terminal stdout and stderr.
#[derive(Clone, Default)]
pub struct Screen {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl Screen {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes.lock().expect("screen")).into_owned()
    }

    pub async fn wait_for(&self, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        tokio::time::timeout(WAIT, async {
            while !ready(&self.text()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("the terminal never painted what was waited for"))
    }
}

impl IsTerminal for Screen {
    fn is_terminal(&self) -> bool {
        true
    }
}

impl StdoutStream for Screen {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(ScreenWriter {
            bytes: Arc::clone(&self.bytes),
        })
    }
}

struct ScreenWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl AsyncWrite for ScreenWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        self.bytes.lock().expect("screen").extend_from_slice(data);
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A terminal that is always 24x80, dark, and readable exactly when a key
/// is waiting.
pub struct ScriptedTerminal {
    pub keys: Keys,
}

impl NativeTerminalCapability for ScriptedTerminal {
    fn size(&self) -> Result<TerminalSize, TerminalError> {
        Ok(TerminalSize { columns: 80, rows: 24 })
    }

    fn poll_input(&self, _timeout_ms: Option<u32>) -> Result<InputReadiness, TerminalError> {
        Ok(if self.keys.pending() {
            InputReadiness::Readable
        } else {
            InputReadiness::TimedOut
        })
    }

    fn set_title(&self, _: String) -> Result<(), TerminalError> {
        Ok(())
    }

    fn set_raw_mode(&self, _: bool) -> Result<(), TerminalError> {
        Ok(())
    }

    fn cursor_position(&self) -> Result<Cursor, TerminalError> {
        Ok(Cursor { row: 1, column: 1 })
    }

    fn query_background(&self) -> Result<Background, TerminalError> {
        Ok(Background {
            light: false,
            color: Rgb {
                red: 0,
                green: 0,
                blue: 0,
            },
        })
    }
}
