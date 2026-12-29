//! ACP frames over the WASI standard streams, shared by every guest that
//! serves a connection. Each guest includes this file with `#[path]` so that
//! it runs against that guest's own `wit-bindgen` bindings.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink};
use wit_bindgen::rt::async_support::{StreamReader, StreamWriter};

pub(crate) type OutputQueue = Arc<PendingOutput>;

#[derive(Default)]
pub(crate) struct PendingOutput {
    frames: Mutex<VecDeque<String>>,
    ready: futures_util::task::AtomicWaker,
}

#[derive(Clone)]
pub(crate) struct QueuedOutput(pub(crate) OutputQueue);

impl FrameSink for QueuedOutput {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.0
            .frames
            .lock()
            .map_err(|_| "stdout queue poisoned".to_owned())?
            .push_back(frame.to_owned());
        self.0.ready.wake();
        Ok(())
    }
}

pub(crate) struct WasiStdio {
    stdin: StreamReader<u8>,
    stdout: StreamWriter<u8>,
    output: OutputQueue,
}

impl WasiStdio {
    pub(crate) fn new(stdin: StreamReader<u8>, stdout: StreamWriter<u8>, output: OutputQueue) -> Self {
        Self { stdin, stdout, output }
    }

    pub(crate) fn by_ref(&mut self) -> WasiStdioRef<'_> {
        WasiStdioRef(self)
    }

    pub(crate) async fn flush(&mut self) {
        Self::flush_output(&mut self.stdout, &self.output).await;
    }

    async fn flush_output(stdout: &mut StreamWriter<u8>, output: &PendingOutput) {
        loop {
            let frame = output.frames.lock().ok().and_then(|mut queue| queue.pop_front());
            let Some(frame) = frame else {
                break;
            };
            if !stdout.write_all(frame.into_bytes()).await.is_empty() {
                break;
            }
        }
    }
}

pub(crate) struct WasiStdioRef<'a>(&'a mut WasiStdio);

#[async_trait(?Send)]
impl AsyncByteSource for WasiStdioRef<'_> {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        self.0.flush().await;
        if destination.is_empty() {
            return 0;
        }
        let WasiStdio { stdin, stdout, output } = &mut *self.0;
        let reading = stdin.read(Vec::with_capacity(destination.len()));
        futures_util::pin_mut!(reading);
        loop {
            let available = futures_util::future::poll_fn(|cx| {
                output.ready.register(cx.waker());
                match output.frames.lock() {
                    Ok(frames) if frames.is_empty() => std::task::Poll::Pending,
                    _ => std::task::Poll::Ready(()),
                }
            });
            futures_util::pin_mut!(available);
            match futures_util::future::select(reading.as_mut(), available).await {
                futures_util::future::Either::Left(((_status, bytes), _)) => {
                    let count = bytes.len().min(destination.len());
                    destination[..count].copy_from_slice(&bytes[..count]);
                    return count;
                }
                futures_util::future::Either::Right(((), _)) => {
                    WasiStdio::flush_output(stdout, output).await;
                }
            }
        }
    }
}
