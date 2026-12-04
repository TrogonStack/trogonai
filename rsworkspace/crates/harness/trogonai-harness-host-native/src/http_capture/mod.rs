//! Optional HTTP observation and offline replay at the native host boundary.
//!
//! Credential headers are hashed as each request is recorded, but raw
//! recordings still contain private data. Export them through [`scrub_recording`]
//! before reviewing them for use as fixtures. Capture failures remain separate
//! from HTTP results; callers inspect [`HttpRecorder::flush`] when finished.

mod constants;
mod records;
mod replay;
mod schema;
mod scrub;
#[cfg(test)]
mod tests;

use std::fs::OpenOptions;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use trogonai_harness_host::http::ResponseCompletion;
use trogonai_harness_host::{HttpError, HttpRequest, HttpResponse, HttpTransport, ResponseBody};

use constants::SCHEMA_VERSION;
pub use replay::ReplayHttpTransport;
use schema::{Event, Payload, Record, Redaction};
pub use scrub::{ScrubPolicy, scrub_recording};

enum Command {
    Event {
        request_index: u64,
        observed: u64,
        elapsed: u64,
        event: Event,
    },
    Flush(mpsc::SyncSender<()>),
}

struct State {
    sender: mpsc::SyncSender<Command>,
    failure: Arc<Mutex<Option<String>>>,
    request_index: AtomicU64,
    started: Instant,
}

/// A bounded, asynchronous JSONL sink shared by requests and response streams.
#[derive(Clone)]
pub struct HttpRecorder(Arc<State>);

impl HttpRecorder {
    /// Creates a new private file, refusing to replace an existing recording.
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        Self::with_writer(options.open(path)?)
    }

    /// Starts a recorder for a caller-owned sink. The caller controls privacy
    /// and durability when supplying something other than [`Self::create`].
    pub fn with_writer(writer: impl Write + Send + 'static) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(256);
        let failure = Arc::new(Mutex::new(None));
        let worker_failure = failure.clone();
        std::thread::Builder::new()
            .name("trogonai-http-capture".into())
            .spawn(move || {
                record_worker(writer, receiver, &worker_failure);
            })?;
        Ok(Self(Arc::new(State {
            sender,
            failure,
            request_index: AtomicU64::new(0),
            started: Instant::now(),
        })))
    }

    /// Waits for preceding observations to reach the sink, reporting any lost
    /// records or I/O failure. Drop all response bodies first for a complete file.
    pub fn flush(&self) -> io::Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.0.sender.send(Command::Flush(sender)).map_err(io::Error::other)?;
        receiver.recv().map_err(io::Error::other)?;
        match self.failure() {
            Some(error) => Err(io::Error::other(error)),
            None => Ok(()),
        }
    }

    /// The first capture failure, independent of the live HTTP outcome.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        self.0.failure.lock().unwrap_or_else(|error| error.into_inner()).clone()
    }

    fn observe(&self, request_index: u64, event: Event) {
        if self.failure().is_some() {
            return;
        }
        let command = Command::Event {
            request_index,
            observed: nanos(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()),
            elapsed: nanos(self.0.started.elapsed()),
            event,
        };
        if self.0.sender.try_send(command).is_err() {
            save_failure(&self.0.failure, "HTTP capture queue is full or disconnected".into());
        }
    }
}

fn nanos(duration: Duration) -> u64 {
    duration.as_nanos().try_into().unwrap_or(u64::MAX)
}

fn save_failure(failure: &Mutex<Option<String>>, message: String) {
    failure
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get_or_insert(message);
}

fn record_worker(mut writer: impl Write, receiver: mpsc::Receiver<Command>, failure: &Mutex<Option<String>>) {
    let mut sequence = 0;
    let mut failed = false;
    for command in receiver {
        let result = match command {
            Command::Event {
                request_index,
                observed,
                elapsed,
                event,
            } if !failed => {
                sequence += 1;
                let record = Record {
                    schema_version: SCHEMA_VERSION,
                    sequence,
                    observed_unix_ns: observed,
                    elapsed_ns: elapsed,
                    direction: if matches!(event, Event::Request { .. }) {
                        "outbound"
                    } else {
                        "inbound"
                    }
                    .into(),
                    transport: "http".into(),
                    request_index,
                    payload_bytes: event.payload_bytes().unwrap_or_default(),
                    redaction: Redaction::Credentials,
                    event,
                };
                serde_json::to_vec(&record)
                    .map_err(io::Error::other)
                    .and_then(|mut encoded| {
                        encoded.push(b'\n');
                        writer.write_all(&encoded).and_then(|()| writer.flush())
                    })
            }
            Command::Flush(done) => {
                if let Err(error) = writer.flush() {
                    save_failure(failure, error.to_string());
                    failed = true;
                }
                let _ = done.send(());
                Ok(())
            }
            Command::Event { .. } => Ok(()),
        };
        if let Err(error) = result {
            failed = true;
            save_failure(failure, error.to_string());
        }
    }
}

/// Observes only the requests and body items its caller actually consumes.
pub struct RecordingHttpTransport {
    inner: Arc<dyn HttpTransport>,
    recorder: HttpRecorder,
}

impl RecordingHttpTransport {
    /// Installs recording around an existing HTTP capability.
    #[must_use]
    pub fn new(inner: Arc<dyn HttpTransport>, recorder: HttpRecorder) -> Self {
        Self { inner, recorder }
    }
}

struct Pending {
    recorder: HttpRecorder,
    request_index: u64,
    complete: bool,
}

impl Pending {
    fn observe(&self, event: Event) {
        self.recorder.observe(self.request_index, event);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.complete {
            self.observe(Event::Cancelled);
        }
    }
}

#[async_trait]
impl HttpTransport for RecordingHttpTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.send_with_completion(request, ResponseCompletion::default()).await
    }

    async fn send_with_completion(
        &self,
        request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        let mut pending = Pending {
            recorder: self.recorder.clone(),
            request_index: self.recorder.0.request_index.fetch_add(1, Ordering::Relaxed) + 1,
            complete: false,
        };
        pending.observe(Event::request(&request));
        match self.inner.send_with_completion(request, completion).await {
            Ok(response) => {
                pending.observe(Event::Response {
                    status: response.status,
                    headers: response.headers.clone(),
                });
                Ok(HttpResponse {
                    status: response.status,
                    headers: response.headers,
                    body: Box::pin(RecordingBody {
                        inner: response.body,
                        pending,
                    }),
                })
            }
            Err(error) => {
                pending.observe(Event::RequestError {
                    error: error.clone().into(),
                });
                pending.complete = true;
                Err(error)
            }
        }
    }
}

struct RecordingBody {
    inner: ResponseBody,
    pending: Pending,
}

impl Stream for RecordingBody {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let result = self.inner.as_mut().poll_next(cx);
        match &result {
            Poll::Ready(Some(Ok(bytes))) => self.pending.observe(Event::Chunk {
                payload: Payload::new(bytes),
            }),
            Poll::Ready(Some(Err(error))) => self.pending.observe(Event::BodyError {
                error: error.clone().into(),
            }),
            Poll::Ready(None) if !self.pending.complete => {
                self.pending.observe(Event::End);
                self.pending.complete = true;
            }
            _ => {}
        }
        result
    }
}

#[cfg(test)]
mod repair_tests;
