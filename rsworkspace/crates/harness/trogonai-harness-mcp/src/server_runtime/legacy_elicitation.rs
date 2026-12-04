//! What one legacy elicitation is being carried on, kept for as long as it runs.
//!
//! On the legacy wires a question put to a person interrupts a call that is
//! already in flight, and the answer only counts if it comes back to the same
//! call. What identifies that call is a set of counters: the runtime, the
//! connection, the client, the catalog and the credentials. All five are read
//! once when the question is raised and compared again when the answer arrives,
//! because every one of them can move while somebody is reading a browser.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::call_result::InputOrigin;
use crate::contract::NotificationSink;
use crate::elicitation::{Capabilities, Operation, Wire};
use crate::legacy_streamable_http::{Client, Control as HttpControl, LegacyError};
use crate::operation_control::DeadlineGate;
use crate::runtime::InputResponder;
use crate::server_runtime::feature_request::LegacyDirectTerminal;
use crate::server_runtime::handshake::legacy_wire_for_server;
use crate::server_runtime::legacy_url_registry::RegisterError;
use crate::server_runtime::requests::responder_capabilities;
use crate::server_runtime::server::McpServer;
use crate::stdio::{Deadline, RequestError};
use crate::stdio_dispatcher::{Dispatcher, DispatcherSeams, RequestControl};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::NotificationSource;

/// Which kind of connection a legacy elicitation is being carried over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyTransportKind {
    /// A child process spoken to over its pipes.
    Stdio,
    /// A remote server spoken to over the legacy streaming HTTP transport.
    Http,
}

/// What the context needs from the runtime that owns its server.
///
/// They are one trait because a runtime that can answer any of them can answer all four, and
/// nothing that could answer only some of them could own a connection in the first place.
pub trait LegacyElicitationHost {
    /// Refreshes the guarded source after connection recovery, before a callback can suspend.
    fn observe_source(&self, server: &McpServer, client_generation: u64) {
        let _ = (server, client_generation);
    }

    /// Registers against the same runtime registry that routes the completion.
    fn register_completion_waiter<'wait>(
        &self,
        waiters: &mut crate::server_runtime::legacy_url_registry::Waiters<'wait>,
        waiter: crate::legacy_url_completion::Waiter<'wait>,
        server: &McpServer,
    ) -> Result<crate::server_runtime::legacy_url_registry::WaiterToken, RegisterError> {
        let _ = (waiters, waiter, server);
        Err(RegisterError::Cancelled)
    }
    /// What kinds of question the runtime is able to put to a person.
    fn legacy_elicitation_capabilities(&self) -> Capabilities;

    /// The generation legacy URL work is currently being done under.
    ///
    /// Read again rather than remembered, because a runtime that has been
    /// retired and stood back up is not the one the question was asked from.
    fn url_runtime_generation(&self) -> u64;

    /// The flag that is set when the whole runtime is being given up.
    fn retirement_flag(&self) -> &AtomicBool;

    /// Opens the stretch during which an early answer is held for this call.
    ///
    /// # Errors
    ///
    /// Returns why no window could be opened.
    fn begin_completion_window(
        &self,
        source: &NotificationSource<'_>,
        runtime_generation: u64,
    ) -> Result<u64, RegisterError>;

    /// Closes a stretch opened by [`Self::begin_completion_window`].
    fn end_completion_window(&self, source: &NotificationSource<'_>, runtime_generation: u64, window: u64);

    /// Writes down identifiers an answer arriving later is allowed to name.
    ///
    /// # Errors
    ///
    /// Returns why nothing was written down.
    fn register_completion_candidates(
        &self,
        source: &NotificationSource<'_>,
        runtime_generation: u64,
        window: Option<u64>,
        ids: &[&str],
    ) -> Result<(), RegisterError>;

    /// Hands a completion notification to whoever has been waiting for it.
    fn route_completion_notification(&self, source: &NotificationSource<'_>, notification: &Value);

    /// Routes a notification through the waiters registered by this call.
    fn route_completion_to_waiters(
        &self,
        source: &NotificationSource<'_>,
        notification: &Value,
        waiters: &mut crate::server_runtime::legacy_url_registry::Waiters<'_>,
    ) {
        let _ = waiters;
        self.route_completion_notification(source, notification);
    }
}

/// The call a legacy elicitation is being raised from the middle of.
#[derive(Clone, Copy)]
pub struct LegacyElicitation<'call> {
    /// The server that is being spoken to.
    pub server: &'call McpServer,
    /// The revision the connection settled on.
    pub wire: Wire,
    /// Who puts questions to whoever is driving trogonai.
    pub responder: Option<&'call dyn InputResponder>,
    /// Which call the questions are being asked from.
    pub operation: Operation<'call>,
    /// The moment the call runs out of time, as an elapsed reading in ms.
    pub deadline_ms: i64,
    /// The caller's give-up flag.
    pub cancel_flag: Option<&'call AtomicBool>,
}

impl std::fmt::Debug for LegacyElicitation<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyElicitation")
            .field("wire", &self.wire)
            .field("operation", &self.operation)
            .field("deadline_ms", &self.deadline_ms)
            .finish_non_exhaustive()
    }
}

/// Where one legacy elicitation frame is being written.
pub enum LegacyFrameTarget<'call> {
    /// Out to a child process.
    Stdio {
        /// The dispatcher that owns the pipe.
        dispatcher: &'call mut Dispatcher,
        /// What it writes and waits through.
        seams: DispatcherSeams<'call>,
    },
    /// Out to a remote server.
    Http {
        /// The client that owns the session.
        client: &'call Client,
        /// What it posts and waits through.
        seams: PostSeams<'call>,
    },
}

impl std::fmt::Debug for LegacyFrameTarget<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("LegacyFrameTarget").finish_non_exhaustive()
    }
}

/// Why a legacy elicitation frame did not reach the server.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameSendError {
    /// The bytes did not reach a child process.
    #[error(transparent)]
    Stdio(#[from] RequestError),
    /// The bytes did not reach a remote server.
    #[error(transparent)]
    Http(#[from] LegacyError),
}

/// One legacy elicitation, and everything it has to be matched back against.
pub struct LegacyElicitationContext<'call> {
    server: &'call McpServer,
    kind: LegacyTransportKind,
    wire: Wire,
    responder: Option<&'call dyn InputResponder>,
    capabilities: Capabilities,
    operation: Operation<'call>,
    deadline_gate: DeadlineGate,
    cancel_flag: Option<&'call AtomicBool>,
    host: Option<&'call dyn LegacyElicitationHost>,
    runtime_generation: u64,
    connection_generation: u64,
    client_generation: u64,
    catalog_generation: u64,
    auth_generation: u64,
    requests_seen: Cell<usize>,
    completion_window: Cell<Option<u64>>,
}

impl std::fmt::Debug for LegacyElicitationContext<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyElicitationContext")
            .field("kind", &self.kind)
            .field("wire", &self.wire)
            .field("capabilities", &self.capabilities)
            .field("operation", &self.operation)
            .field("runtime_generation", &self.runtime_generation)
            .field("connection_generation", &self.connection_generation)
            .field("client_generation", &self.client_generation)
            .field("catalog_generation", &self.catalog_generation)
            .field("auth_generation", &self.auth_generation)
            .finish_non_exhaustive()
    }
}

impl<'call> LegacyElicitationContext<'call> {
    /// A context for a question raised over a child process's pipes.
    #[must_use]
    pub fn for_stdio(
        call: LegacyElicitation<'call>,
        dispatcher: &Dispatcher,
        host: Option<&'call dyn LegacyElicitationHost>,
    ) -> Self {
        Self::new(
            call,
            LegacyTransportKind::Stdio,
            dispatcher.connection_generation(),
            host,
        )
    }

    /// A context for a question raised over a remote server's connection.
    ///
    /// A remote connection has no client of its own to count, so the
    /// connection stands for both.
    #[must_use]
    pub fn for_http(call: LegacyElicitation<'call>, host: Option<&'call dyn LegacyElicitationHost>) -> Self {
        let client_generation = call.server.connection_generation;
        Self::new(call, LegacyTransportKind::Http, client_generation, host)
    }

    /// A context over a connection of a known kind and client generation.
    ///
    /// What the runtime will actually ask for is the narrower of what the runtime says
    /// it can put to a person and what the responder in hand can put to them,
    /// so a runtime that offers both and a responder that can only show a form
    /// together offer only a form.
    #[must_use]
    pub fn new(
        call: LegacyElicitation<'call>,
        kind: LegacyTransportKind,
        client_generation: u64,
        host: Option<&'call dyn LegacyElicitationHost>,
    ) -> Self {
        if let Some(host) = host {
            host.observe_source(call.server, client_generation);
        }
        Self {
            server: call.server,
            kind,
            wire: call.wire,
            responder: call.responder,
            capabilities: host
                .map_or_else(Capabilities::default, |runtime| {
                    runtime.legacy_elicitation_capabilities()
                })
                .intersect(responder_capabilities(call.responder)),
            operation: call.operation,
            deadline_gate: DeadlineGate::init(call.deadline_ms),
            cancel_flag: call.cancel_flag,
            host,
            runtime_generation: host.map_or(0, LegacyElicitationHost::url_runtime_generation),
            connection_generation: call.server.connection_generation,
            client_generation,
            catalog_generation: call.server.catalog_generation,
            auth_generation: call.server.auth_generation,
            requests_seen: Cell::new(0),
            completion_window: Cell::new(None),
        }
    }

    /// The modes this context can actually put to a person.
    #[must_use]
    pub const fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    /// The revision this question is being put under.
    #[must_use]
    pub const fn wire(&self) -> Wire {
        self.wire
    }

    /// Who answers a question put on this context, when anybody does.
    #[must_use]
    pub const fn responder(&self) -> Option<&'call dyn InputResponder> {
        self.responder
    }

    /// How many server requests have arrived on this context.
    #[must_use]
    pub fn requests_seen(&self) -> usize {
        self.requests_seen.get()
    }

    /// Counts one more server request and answers how many came before it.
    pub fn count_request(&self) -> usize {
        let seen = self.requests_seen.get();
        self.requests_seen.set(seen.saturating_add(1));
        seen
    }

    /// Whether the transport is handed this context to route server requests to.
    #[must_use]
    pub const fn takes_server_requests(&self) -> bool {
        self.wire.is_legacy() && self.capabilities.any()
    }

    /// Whether the transport is handed this context to show responses to.
    ///
    /// Only `2025-11-25` answers a URL question through an error carrying the
    /// URLs, so only that revision has anything in a response worth reading.
    #[must_use]
    pub const fn watches_responses(&self) -> bool {
        matches!(self.wire, Wire::LegacyMcp202511) && self.host.is_some() && self.capabilities.url
    }

    /// Whether the transport is handed this context to route completions to.
    ///
    /// Only a remote server tells the runtime a URL interaction has finished by
    /// notification; a child process has no separate stream to say it on.
    #[must_use]
    pub const fn takes_completion_notifications(&self) -> bool {
        matches!(self.kind, LegacyTransportKind::Http) && self.watches_responses()
    }

    /// Which connection a notification would have to have arrived on to count.
    #[must_use]
    pub fn source(&self) -> NotificationSource<'call> {
        NotificationSource {
            server_name: &self.server.config.name,
            connection_generation: self.connection_generation,
            client_generation: self.client_generation,
            auth_generation: self.auth_generation,
        }
    }

    /// Opens the stretch during which an early answer is held for this call.
    ///
    /// # Errors
    ///
    /// Returns why no window could be opened.
    pub fn begin_completion_window(&self) -> Result<(), RegisterError> {
        if !self.takes_completion_notifications() {
            return Ok(());
        }
        let Some(host) = self.host else {
            return Ok(());
        };
        let window = host.begin_completion_window(&self.source(), self.runtime_generation)?;
        self.completion_window.set(Some(window));
        Ok(())
    }

    /// Closes the stretch, if one was opened. Closing twice does nothing.
    pub fn end_completion_window(&self) {
        let Some(window) = self.completion_window.take() else {
            return;
        };
        let Some(host) = self.host else {
            return;
        };
        host.end_completion_window(&self.source(), self.runtime_generation, window);
    }

    /// Writes down the identifiers answers to this call are allowed to name.
    ///
    /// A call with no runtime behind it has nowhere to write them, and nothing
    /// waiting to read them either, so there is nothing to record.
    ///
    /// # Errors
    ///
    /// Returns why nothing was written down.
    pub fn register_completion_candidates(&self, ids: &[&str]) -> Result<(), RegisterError> {
        let Some(host) = self.host else {
            return Ok(());
        };
        host.register_completion_candidates(
            &self.source(),
            self.runtime_generation,
            self.completion_window.get(),
            ids,
        )
    }

    /// Hands on a notification saying a URL interaction on this call finished.
    pub fn route_completion_notification(&self, notification: &Value) {
        let Some(host) = self.host else {
            return;
        };
        host.route_completion_notification(&self.source(), notification);
    }

    /// The window currently open for this call, when there is one.
    #[must_use]
    pub fn completion_window(&self) -> Option<u64> {
        self.completion_window.get()
    }

    /// Writes one frame out, giving up when the call it belongs to does.
    ///
    /// # Errors
    ///
    /// Returns why the bytes did not reach the server.
    pub async fn send_frame(&self, target: LegacyFrameTarget<'_>, frame: &str) -> Result<(), FrameSendError> {
        let deadline_ms = self.deadline_ms();
        match target {
            LegacyFrameTarget::Stdio { dispatcher, seams } => dispatcher
                .send_notification_with_control(
                    seams,
                    frame,
                    Duration::from_millis(u64::from(self.server.config.operation_timeout_ms)),
                    RequestControl {
                        deadline: Some(Deadline::at_millis(deadline_ms)),
                        cancel_flag: self.cancel_flag,
                        lifecycle_cancel_flag: self.lifecycle_cancel_flag(),
                        ..RequestControl::default()
                    },
                )
                .await
                .map_err(FrameSendError::Stdio),
            LegacyFrameTarget::Http { client, seams } => {
                let mut control = HttpControl::until(deadline_ms);
                control.cancellation.caller = self.cancel_flag;
                control.cancellation.runtime = self.lifecycle_cancel_flag();
                client
                    .send_notification(seams, frame, control)
                    .await
                    .map_err(FrameSendError::Http)
            }
        }
    }

    /// Whether the question this context was raised for is still about anything.
    ///
    /// Every counter has to agree. A server name repeats across reconnects, so
    /// coming back to a call planned on a connection that has since been
    /// replaced would be coming back to a different call.
    #[must_use]
    pub fn binding_current(&self) -> bool {
        if let Some(host) = self.host
            && (host.retirement_flag().load(Ordering::Acquire)
                || host.url_runtime_generation() != self.runtime_generation)
        {
            return false;
        }
        self.server.connection_generation == self.connection_generation
            && self.server.catalog_generation == self.catalog_generation
            && self.server.auth_generation == self.auth_generation
            && legacy_wire_for_server(self.server) == Some(self.wire)
    }

    /// Everything an answer has to match to be an answer to this question.
    #[must_use]
    pub fn input_origin(&self) -> InputOrigin<'call> {
        InputOrigin {
            wire: self.wire,
            server_name: &self.server.config.name,
            operation: self.operation,
            runtime_generation: self.runtime_generation,
            connection_generation: self.connection_generation,
            client_generation: self.client_generation,
            catalog_generation: self.catalog_generation,
            request_generation: 1,
            auth_generation: self.auth_generation,
            deadline_ms: self.deadline_gate.current_deadline_ms(),
            lifecycle_cancel_flag: self.lifecycle_cancel_flag(),
        }
    }

    /// Holds the call's deadline still while a person is being asked something.
    ///
    /// The time a person takes is theirs, so the server's budget stops running
    /// down and the person's own, longer one applies instead.
    pub fn begin_input_wait(&self, elicitation_deadline_ms: i64) {
        self.deadline_gate.pause_until(elicitation_deadline_ms);
    }

    /// Starts the call's deadline running again once the answer is in.
    pub fn end_input_wait(&self, now_ms: i64) {
        self.deadline_gate
            .resume_at(now_ms, self.server.config.operation_timeout_ms);
    }

    /// The gate the transport moves the call's deadline through.
    #[must_use]
    pub const fn deadline_gate(&self) -> &DeadlineGate {
        &self.deadline_gate
    }

    /// The moment this call runs out of time, as it stands right now.
    #[must_use]
    pub fn deadline_ms(&self) -> i64 {
        self.deadline_gate.current_deadline_ms()
    }

    /// Whoever has to be told how a run of questions ended, once one started.
    ///
    /// Nothing is owed until a question has actually been put: a call that was never
    /// interrupted has no run to finish.
    #[must_use]
    pub fn direct_terminal(&self) -> Option<LegacyDirectTerminal<'call>> {
        if self.requests_seen.get() == 0 {
            return None;
        }
        let responder = self.responder?;
        Some(LegacyDirectTerminal {
            responder,
            origin: self.input_origin(),
        })
    }

    /// The counters a run of questions on this context was put under.
    ///
    /// Nothing is owed until a question has actually been put, so a context
    /// that was never interrupted answers nothing.
    ///
    /// A caller here may have had to take the connection off the server to ask at all, and
    /// cannot borrow the server's name back until it has given the connection back, so what it
    /// takes away is everything but the name.
    #[must_use]
    pub fn run_counters(&self) -> Option<LegacyRunCounters> {
        if self.requests_seen.get() == 0 {
            return None;
        }
        Some(LegacyRunCounters {
            wire: self.wire,
            runtime_generation: self.runtime_generation,
            connection_generation: self.connection_generation,
            client_generation: self.client_generation,
            catalog_generation: self.catalog_generation,
            auth_generation: self.auth_generation,
            deadline_ms: self.deadline_gate.current_deadline_ms(),
        })
    }

    fn lifecycle_cancel_flag(&self) -> Option<&'call AtomicBool> {
        self.host.map(LegacyElicitationHost::retirement_flag)
    }
}

/// What one run of legacy questions was asked under, but for the server's name.
///
/// An answer only belongs to the call that asked if every one of these still
/// agrees, so they are read when the run starts and carried to wherever the
/// run is finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LegacyRunCounters {
    /// The revision the questions were put under.
    pub wire: Wire,
    /// The runtime that owned the connection.
    pub runtime_generation: u64,
    /// The connection they were asked over.
    pub connection_generation: u64,
    /// The client that asked.
    pub client_generation: u64,
    /// The catalog they were asked against.
    pub catalog_generation: u64,
    /// The credentials in force when they were asked.
    pub auth_generation: u64,
    /// When the questions stop being answerable.
    pub deadline_ms: i64,
}

impl LegacyRunCounters {
    /// Where the run came from, once the server's name can be borrowed again.
    ///
    /// A run of direct questions is one round by definition: the legacy wire
    /// asks through an error, and the error ends the request that carried it.
    #[must_use]
    pub const fn origin<'run>(
        self,
        server_name: &'run str,
        operation: Operation<'run>,
        lifecycle_cancel_flag: Option<&'run AtomicBool>,
    ) -> InputOrigin<'run> {
        InputOrigin {
            wire: self.wire,
            server_name,
            operation,
            runtime_generation: self.runtime_generation,
            connection_generation: self.connection_generation,
            client_generation: self.client_generation,
            catalog_generation: self.catalog_generation,
            request_generation: 1,
            auth_generation: self.auth_generation,
            deadline_ms: self.deadline_ms,
            lifecycle_cancel_flag,
        }
    }
}

/// Hands every notification that arrives during one call to its context.
#[derive(Clone, Copy, Debug)]
pub struct LegacyCompletions<'call> {
    /// The call the notifications might be finishing.
    context: &'call LegacyElicitationContext<'call>,
}

impl<'call> LegacyCompletions<'call> {
    /// Routes into the call `context` speaks for.
    #[must_use]
    pub const fn new(context: &'call LegacyElicitationContext<'call>) -> Self {
        Self { context }
    }
}

impl NotificationSink for LegacyCompletions<'_> {
    fn notify(&self, notification: &Value) {
        self.context.route_completion_notification(notification);
    }
}

#[cfg(test)]
mod tests;
