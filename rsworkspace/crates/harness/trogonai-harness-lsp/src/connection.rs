//! One conversation with one language server over its pipes.
//!
//! The core owns no runtime, so nothing reads the server's output in the
//! background. A connection reads only while a caller waits on it: for an
//! answer, for a fresh set of diagnostics, or to drain what has piled up. What
//! the server says unprompted (published diagnostics, log lines, questions of
//! its own) is routed as it is read, whichever wait happened to read it.
//!
//! Writes happen in exactly one place and are never abandoned by a wait that
//! gives up: a server question read during a wait is queued and answered
//! before the next read. A frame half-written because a deadline fired between
//! two writes would corrupt the pipe for good, so the only write that can be
//! cut short is one whose own deadline expired, and that fails the connection.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use futures_util::FutureExt;
use futures_util::future::Either;
use serde_json::Value;
use trogonai_harness_host::process::Command;
use trogonai_harness_host::{Attached, AttachedProcess, CancelToken, ChildDiagnostics, ProcessAttach};
use trogonai_harness_jsonrpc::{
    ConnectionState, ContentLengthFraming, Deadline, FrameReadError, FrameReader, Framing, METHOD_NOT_FOUND, Message,
    ResponseId, Seams, Shutdown, WritePhase, classify, close_child, error_response, result_response, write_frame,
};

use crate::protocol::{
    Published, WireDiagnostic, cancel_request, configuration_answer, notification_frame, parse_published, request_frame,
};

mod constants;
use constants::{NULL_ANSWERED, POLL, SHORT_WRITE, SHUTDOWN_GRACE};

/// Why a request or a wait on the connection did not get what it wanted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LspError {
    /// The server process could not be started.
    #[error("the language server could not be started")]
    ProcessNotStarted,
    /// The connection is gone.
    #[error("the connection to the language server is closed")]
    ConnectionClosed,
    /// The pipe failed or carried something that is not a frame.
    #[error("the language server's output could not be read: {0}")]
    Frame(FrameReadError),
    /// The wait ran out of time.
    #[error("the language server did not answer in time")]
    TimedOut,
    /// The wait was cancelled.
    #[error("the request to the language server was cancelled")]
    Cancelled,
    /// The server answered with an error.
    #[error("the language server answered {code}: {message}")]
    Rpc {
        /// The JSON-RPC error code.
        code: i64,
        /// What the server said.
        message: String,
    },
}

/// The last diagnostics the server published for one document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    /// The document version they describe, when the server said.
    pub version: Option<i64>,
    /// What it said.
    pub diagnostics: Vec<WireDiagnostic>,
    /// The connection's arrival count when this was read, so a wait can tell a
    /// publication that arrived after something it did from one before.
    pub arrival: u64,
}

/// One connection to one language server.
pub struct Connection {
    process: Box<dyn AttachedProcess>,
    frames: FrameReader<ContentLengthFraming>,
    state: ConnectionState,
    next_id: u64,
    pending: BTreeSet<u64>,
    finished: BTreeMap<u64, Result<Value, LspError>>,
    max_frame_bytes: usize,
    settings: Option<Value>,
    published: BTreeMap<String, Publication>,
    arrivals: u64,
    owed: Vec<String>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("state", &self.state)
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Starts `command` and talks to it.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::ProcessNotStarted`] when the host would not or could
    /// not start it.
    pub async fn start(
        attach: &dyn ProcessAttach,
        command: Command,
        settings: Option<Value>,
        max_frame_bytes: usize,
    ) -> Result<Self, LspError> {
        let attached = attach.attach(command).await.map_err(|_| LspError::ProcessNotStarted)?;
        Ok(Self::over(attached, settings, max_frame_bytes))
    }

    /// Talks to a child somebody else started.
    #[must_use]
    pub fn over(attached: Attached, settings: Option<Value>, max_frame_bytes: usize) -> Self {
        Self {
            process: attached.process,
            frames: FrameReader::new(attached.output, ContentLengthFraming::new()),
            state: ConnectionState::Running,
            next_id: 0,
            pending: BTreeSet::new(),
            finished: BTreeMap::new(),
            max_frame_bytes,
            settings,
            published: BTreeMap::new(),
            arrivals: 0,
            owed: Vec::new(),
        }
    }

    /// Whether requests may still be made on it.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self.state, ConnectionState::Running)
    }

    /// What the host can say about the child, such as the end of its standard error.
    #[must_use]
    pub fn child_diagnostics(&self) -> ChildDiagnostics {
        self.process.diagnostics()
    }

    /// How many publications have been read so far.
    #[must_use]
    pub const fn arrivals(&self) -> u64 {
        self.arrivals
    }

    /// The last diagnostics published for `uri`.
    #[must_use]
    pub fn publication(&self, uri: &str) -> Option<&Publication> {
        self.published.get(uri)
    }

    /// Sends a request without waiting for its answer, which
    /// [`Connection::take_answer`] collects once a wait has read it.
    ///
    /// # Errors
    ///
    /// Returns [`LspError`] when the connection is closed or the frame could not
    /// be written.
    pub async fn begin(
        &mut self,
        seams: Seams<'_>,
        method: &str,
        params: &Value,
        cancel: &CancelToken,
    ) -> Result<u64, LspError> {
        if !self.is_running() {
            return Err(LspError::ConnectionClosed);
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.pending.insert(id);
        let deadline = Deadline::after(seams.clock, SHORT_WRITE);
        if let Err(error) = self
            .write(seams, &request_frame(id, method, params), deadline, cancel)
            .await
        {
            self.pending.remove(&id);
            return Err(error);
        }
        Ok(id)
    }

    /// The answer to a request started with [`Connection::begin`], once read.
    pub fn take_answer(&mut self, id: u64) -> Option<Result<Value, LspError>> {
        self.finished.remove(&id)
    }

    /// Whether the answer to `id` has been read.
    #[must_use]
    pub fn has_answer(&self, id: u64) -> bool {
        self.finished.contains_key(&id)
    }

    /// Gives up on a request, telling the server so.
    pub async fn abandon(&mut self, seams: Seams<'_>, id: u64) {
        let was_pending = self.pending.remove(&id);
        self.finished.remove(&id);
        if was_pending && self.is_running() {
            let _ = self.notify(seams, "$/cancelRequest", &cancel_request(id)).await;
        }
    }

    /// Sends a request and waits for its answer until `deadline`.
    ///
    /// # Errors
    ///
    /// Returns [`LspError`] when the request could not be sent, the server
    /// answered with an error, the connection failed, or the wait ran out or was
    /// cancelled; a request given up on is cancelled at the server.
    pub async fn request(
        &mut self,
        seams: Seams<'_>,
        method: &str,
        params: &Value,
        deadline: Deadline,
        cancel: &CancelToken,
    ) -> Result<Value, LspError> {
        let id = self.begin(seams, method, params, cancel).await?;
        let waited = self
            .pump_until(seams, deadline, cancel, |connection| connection.has_answer(id))
            .await;
        if let Err(error) = waited {
            if self.has_answer(id) {
                return self.take_answer(id).unwrap_or(Err(error));
            }
            self.abandon(seams, id).await;
            return Err(error);
        }
        self.take_answer(id).unwrap_or(Err(LspError::ConnectionClosed))
    }

    /// Sends a notification.
    ///
    /// # Errors
    ///
    /// Returns [`LspError`] when the connection is closed or the frame could not
    /// be written in time.
    pub async fn notify(&mut self, seams: Seams<'_>, method: &str, params: &Value) -> Result<(), LspError> {
        if !self.is_running() {
            return Err(LspError::ConnectionClosed);
        }
        let deadline = Deadline::after(seams.clock, SHORT_WRITE);
        self.write(
            seams,
            &notification_frame(method, params),
            deadline,
            &CancelToken::new(),
        )
        .await
    }

    /// Reads and routes frames until `done` holds, `deadline` passes, or
    /// `cancel` fires.
    ///
    /// # Errors
    ///
    /// Returns [`LspError::TimedOut`] or [`LspError::Cancelled`] when the wait
    /// ended first, and the connection's failure when it failed underneath.
    pub async fn pump_until(
        &mut self,
        seams: Seams<'_>,
        deadline: Deadline,
        cancel: &CancelToken,
        mut done: impl FnMut(&Self) -> bool,
    ) -> Result<(), LspError> {
        loop {
            self.flush_owed(seams).await?;
            if done(self) {
                return Ok(());
            }
            if !self.is_running() {
                return Err(LspError::ConnectionClosed);
            }
            if cancel.is_cancelled() {
                return Err(LspError::Cancelled);
            }
            if deadline.expired(seams.clock) {
                return Err(LspError::TimedOut);
            }
            let failed = {
                let read = Box::pin(self.read_one());
                let watch = Box::pin(watch(seams, deadline, cancel));
                match futures_util::future::select(read, watch).await {
                    Either::Left((Err(error), _)) => Some(error),
                    Either::Left((Ok(()), _)) | Either::Right(_) => None,
                }
            };
            if let Some(error) = failed {
                self.fail(LspError::Frame(error)).await;
                return Err(LspError::Frame(error));
            }
        }
    }

    /// Reads and routes every frame already waiting, without waiting for more.
    ///
    /// Called whenever the connection is touched, because the host buffers only
    /// so much of a server's output before the server blocks on its own pipe.
    ///
    /// # Errors
    ///
    /// Returns the connection's failure when reading failed.
    pub async fn drain_ready(&mut self, seams: Seams<'_>) -> Result<(), LspError> {
        while self.is_running() {
            match self.read_one().now_or_never() {
                None => break,
                Some(Ok(())) => {}
                Some(Err(error)) => {
                    self.fail(LspError::Frame(error)).await;
                    return Err(LspError::Frame(error));
                }
            }
        }
        self.flush_owed(seams).await
    }

    /// Asks the server to shut down, tells it to exit, and takes the child down.
    pub async fn shutdown(&mut self, seams: Seams<'_>) {
        if self.is_running() {
            let deadline = Deadline::after(seams.clock, SHUTDOWN_GRACE);
            let cancel = CancelToken::new();
            let _ = self.request(seams, "shutdown", &Value::Null, deadline, &cancel).await;
            let _ = self.notify(seams, "exit", &Value::Null).await;
        }
        if !matches!(self.state, ConnectionState::Stopped) {
            self.state = ConnectionState::Stopping;
            self.fail_all(&LspError::ConnectionClosed);
            close_child(
                self.process.as_mut(),
                &mut self.frames,
                seams,
                Shutdown::Graceful(SHUTDOWN_GRACE),
            )
            .await;
            self.state = ConnectionState::Stopped;
        }
    }

    /// Reads one frame and routes it. The only await is the read, so giving up
    /// on this partway loses nothing: the reader keeps what it had.
    async fn read_one(&mut self) -> Result<(), FrameReadError> {
        let frame = self.frames.next_frame(self.max_frame_bytes).await?;
        self.route(&frame);
        Ok(())
    }

    /// Files one frame where it belongs, queueing any answer the server is owed.
    fn route(&mut self, frame: &str) {
        let Ok(parsed) = serde_json::from_str::<Value>(frame) else {
            return;
        };
        let Ok(message) = classify(&parsed) else {
            return;
        };
        match message {
            Message::Response(ResponseId::Integer(id)) => {
                if !self.pending.remove(&id) {
                    return;
                }
                let answer = match parsed.get("error") {
                    Some(error) => Err(LspError::Rpc {
                        code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                        message: error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    }),
                    None => Ok(parsed.get("result").cloned().unwrap_or(Value::Null)),
                };
                self.finished.insert(id, answer);
            }
            Message::Response(ResponseId::Text(_)) => {}
            Message::Notification {
                method: "textDocument/publishDiagnostics",
                params,
            } => {
                if let Some(Published {
                    uri,
                    version,
                    diagnostics,
                }) = parse_published(params)
                {
                    self.arrivals = self.arrivals.saturating_add(1);
                    self.published.insert(
                        uri,
                        Publication {
                            version,
                            diagnostics,
                            arrival: self.arrivals,
                        },
                    );
                }
            }
            Message::Notification { .. } => {}
            Message::Request { id, method } => {
                let answer = if method == "workspace/configuration" {
                    result_response(id, &configuration_answer(parsed.get("params"), self.settings.as_ref()))
                } else if NULL_ANSWERED.contains(&method) {
                    result_response(id, &Value::Null)
                } else {
                    error_response(id, METHOD_NOT_FOUND, "Method not found")
                };
                self.owed.push(answer);
            }
        }
    }

    async fn flush_owed(&mut self, seams: Seams<'_>) -> Result<(), LspError> {
        let cancel = CancelToken::new();
        for answer in std::mem::take(&mut self.owed) {
            let deadline = Deadline::after(seams.clock, SHORT_WRITE);
            self.write(seams, &answer, deadline, &cancel).await?;
        }
        Ok(())
    }

    async fn write(
        &mut self,
        seams: Seams<'_>,
        body: &str,
        deadline: Deadline,
        cancel: &CancelToken,
    ) -> Result<(), LspError> {
        if !self.is_running() {
            return Err(LspError::ConnectionClosed);
        }
        let phase = Cell::new(WritePhase::Waiting);
        let encoded = self.frames.framing().encode(body);
        let outcome = {
            let write = Box::pin(write_frame(self.process.as_mut(), encoded, &phase));
            let watch = Box::pin(watch(seams, deadline, cancel));
            match futures_util::future::select(write, watch).await {
                Either::Left((Ok(()), _)) => Ok(()),
                Either::Left((Err(_), _)) => Err(LspError::ConnectionClosed),
                Either::Right((error, _)) => Err(error),
            }
        };
        if outcome.is_err() && phase.get() != WritePhase::Waiting {
            // Half a frame is in the pipe; nothing after it can be read right.
            self.fail(LspError::ConnectionClosed).await;
        }
        outcome
    }

    async fn fail(&mut self, error: LspError) {
        if matches!(self.state, ConnectionState::Stopping | ConnectionState::Stopped) {
            return;
        }
        self.state = ConnectionState::Failed;
        self.fail_all(&error);
        self.process.terminate().await;
    }

    fn fail_all(&mut self, error: &LspError) {
        for id in std::mem::take(&mut self.pending) {
            self.finished.insert(id, Err(error.clone()));
        }
    }
}

async fn watch(seams: Seams<'_>, deadline: Deadline, cancel: &CancelToken) -> LspError {
    loop {
        if cancel.is_cancelled() {
            return LspError::Cancelled;
        }
        if deadline.expired(seams.clock) {
            return LspError::TimedOut;
        }
        seams.timer.sleep(POLL).await;
    }
}

#[cfg(test)]
pub(crate) mod tests;
